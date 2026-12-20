"""Способ доставки «приложение»: файлы сцен по HTTP с докачкой (``Range``), молчанием съёмки и переподключением.

Как это устроено на одном файле (``AppFileStreamer``):
  1. ``GET <путь>`` с ``Range: bytes=N-`` (до конца файла) или ``bytes=N-M`` (одна часть большого файла), где N — с
     какого байта продолжать; ответ ``206`` с
     ``Content-Range``, начало которого сверяется с запрошенным; конец тела — строго по ``Content-Length``
     (закрытие соединения раньше — обрыв, а не «файл кончился»);
  2. тело читается ``recv_into`` большими кусками в один буфер; соединение остаётся открытым для следующего файла
     этого же потока (пул соединений живёт в транспорте: пул потоков загрузки создаётся заново на каждую запись);
  3. молчание дольше срока: спрашиваем ``/v1/info`` ОТДЕЛЬНЫМ соединением. ``waiting_for_recording`` — на телефоне
     идёт съёмка, раздача файлов ждёт её конца (решение владельца: съёмка главнее): ждём дальше без обрыва и один
     раз пишем об этом человеку. Не отвечает или ``ready`` при молчании — обрыв;
  4. обрыв (сброс, закрытие, молчание, ``503``): переподключаемся и продолжаем с принятого места, пока не пройдёт
     окно без единого нового байта; потом честная ошибка («скачанное сохранено, повторите» — её текст у загрузчика).

Ошибки сервера (404, 409, 416, 500…) не лечатся повтором: они возвращаются сразу с понятным текстом.
"""

from __future__ import annotations

import queue
import threading
from collections.abc import Generator
from contextlib import contextmanager
from dataclasses import dataclass
from enum import Enum

from device_thermal_log import AdbResult
from raw_series_pull_app_control import AppReplyError, ServerInfo, describe_error_reply, try_fetch_info
from raw_series_pull_app_http import AppConnection, ConnectionLost, Endpoint, ProtocolViolation, ReplyHead
from raw_series_pull_app_settings import AppTiming
from raw_series_pull_common import (
    ByteSink,
    Clock,
    PullError,
    RemoteFileStreamer,
    RemoteRangeStreamer,
    Reporter,
    streams_word,
)
from raw_series_pull_config import APP_PIECE_BYTES, APP_RECEIVE_CHUNK_BYTES
from raw_series_pull_download import EXIT_CANCELLED, EXIT_STALLED

# Код «приложение отказало окончательно» (не обрыв связи): ошибка сервера, нарушение протокола.
EXIT_APP_REFUSED = 126
STATUS_PARTIAL_CONTENT = 206
STATUS_OK = 200
STATUS_SERVICE_UNAVAILABLE = 503

WAITING_FOR_RECORDING_MESSAGE = (
    "на телефоне идёт съёмка RAW-сцены: раздача файлов ждёт её конца и продолжится сама (съёмка главнее)"
)


def connection_lost_message(window_seconds: float) -> str:
    """Что сказать человеку, пока забор ждёт пропавший телефон: без строки ход просто замирает на полминуты."""
    return (
        f"связь с телефоном пропала: жду его до {window_seconds:g} с и продолжу с того же места "
        "(Wi-Fi включён, приложение на экране, Share Scenes включён?)"
    )


class _AttemptEnd(Enum):
    """Чем кончилась одна попытка передачи файла."""

    COMPLETE = "файл принят целиком"
    BROKEN = "связь оборвалась, можно продолжить"
    REFUSED = "приложение отказало, повтор не поможет"
    CANCELLED = "отменили снаружи"


@dataclass
class _Attempt:
    end: _AttemptEnd
    problem: str = ""


class OutageMemory:
    """Общая память транспорта «телефон пропал»: после первого исчерпанного окна остальные файлы не ждут своё окно.

    Без неё 50 оставшихся файлов по очереди ждали бы по 30 с каждый (четверть часа бесполезных попыток). Пока флаг
    поднят, новый файл делает ОДНУ попытку: удалась — телефон вернулся, флаг снят; нет — сразу честная ошибка.
    """

    def __init__(self) -> None:
        self._declared = threading.Event()

    @property
    def is_declared(self) -> bool:
        return self._declared.is_set()

    def declare(self) -> None:
        self._declared.set()

    def clear(self) -> None:
        self._declared.clear()


class SharedInfoPoll:
    """Один опрос ``/v1/info`` на все потоки: одновременно молчащие потоки получают один и тот же свежий ответ.

    Без общего опроса каждый из N потоков открывал бы своё соединение для ``/v1/info``, и пик соединений был бы
    2N+1 (при пределе сервера N+2 это 503, который читается как «не отвечает» и рвёт перенос во время съёмки).
    Замок держится на время запроса, поэтому опоздавший ждёт и берёт ответ, полученный прямо перед ним.
    """

    def __init__(self, endpoint: Endpoint, timing: AppTiming, clock: Clock) -> None:
        self._endpoint = endpoint
        self._timing = timing
        self._clock = clock
        self._lock = threading.Lock()
        self._answered_at: float | None = None
        self._answer: ServerInfo | None = None

    def ask(self) -> ServerInfo | None:
        """``/v1/info`` отдельным соединением (не тем, что тянет файл); ``None`` — не отвечает."""
        with self._lock:
            now = self._clock()
            fresh = self._answered_at is not None and now - self._answered_at < self._timing.info_cache_seconds
            if not fresh:
                self._answer = try_fetch_info(
                    self._endpoint, self._timing.identify_timeout_seconds, self._timing.poll_seconds, self._clock
                )
                self._answered_at = self._clock()
            return self._answer


class WaitingNotice:
    """Одна строка человеку на период ожидания (съёмки или пропавшей связи), сколько бы потоков ни ждало сразу.

    Период кончается, когда ждать перестали все; новая съёмка или новый обрыв позже снова дадут одну строку.
    """

    def __init__(self, report: Reporter, message: str) -> None:
        self._report = report
        self._message = message
        self._lock = threading.Lock()
        self._waiting_streams: set[int] = set()
        self._announced = False

    def waiting(self, stream_id: int) -> None:
        with self._lock:
            self._waiting_streams.add(stream_id)
            if not self._announced:
                self._announced = True
                self._report(self._message)

    def resumed(self, stream_id: int) -> None:
        with self._lock:
            self._waiting_streams.discard(stream_id)
            if not self._waiting_streams:
                self._announced = False


class _StreamWait:
    """Сторона одного потока у общей строки: ждёт ли он сейчас. Начало и конец можно звать повторно."""

    def __init__(self, notice: WaitingNotice, stream_id: int) -> None:
        self._notice = notice
        self._stream_id = stream_id
        self._is_waiting = False

    def begin(self) -> None:
        self._is_waiting = True
        self._notice.waiting(self._stream_id)

    def end(self) -> None:
        if self._is_waiting:
            self._is_waiting = False
            self._notice.resumed(self._stream_id)


class _Silence:
    """Когда в последний раз приходили данные (или начали ждать) — для правила молчания."""

    def __init__(self, clock: Clock) -> None:
        self._clock = clock
        self.last_data_at = clock()

    def data_arrived(self) -> None:
        self.last_data_at = self._clock()


class AppFileStreamer:
    """Источник байтов одного потока: вызов — как у ``RemoteFileStreamer``, ``stream_range`` — как у ``RemoteRangeStreamer``."""

    def __init__(
        self,
        stream_id: int,
        connection: AppConnection,
        timing: AppTiming,
        clock: Clock,
        cancelled: threading.Event,
        recording_notice: WaitingNotice,
        outage_notice: WaitingNotice,
        outage: OutageMemory,
        info_poll: SharedInfoPoll,
    ) -> None:
        self._info_poll = info_poll
        self._outage = outage
        self.refusal: AppReplyError | None = None  # ответ-ошибка сервера последней передачи (код нужен вызывающему)
        self._connection = connection
        self._timing = timing
        self._clock = clock
        self._cancelled = cancelled
        self._recording_wait = _StreamWait(recording_notice, stream_id)
        self._outage_wait = _StreamWait(outage_notice, stream_id)
        self._buffer = memoryview(bytearray(APP_RECEIVE_CHUNK_BYTES))
        self._received = 0  # принято в текущем вызове; следующий запрос просит с offset + received

    def __call__(self, remote_path: str, offset_bytes: int, sink: ByteSink) -> AdbResult:
        """Файл с позиции ``offset_bytes`` и до конца."""
        return self._stream(remote_path, offset_bytes, None, sink)

    def stream_range(self, remote_path: str, offset_bytes: int, length: int, sink: ByteSink) -> AdbResult:
        """Ровно ``length`` байтов с позиции ``offset_bytes``; после обрыва просит только непринятый остаток отрезка."""
        return self._stream(remote_path, offset_bytes, offset_bytes + length, sink)

    def _stream(self, remote_path: str, offset_bytes: int, end_bytes: int | None, sink: ByteSink) -> AdbResult:
        """``end_bytes`` — позиция сразу за последним нужным байтом; ``None`` — до конца файла."""
        self._received = 0
        self.refusal = None
        try:
            return self._stream_until_done_or_window_closes(remote_path, offset_bytes, end_bytes, sink)
        finally:
            self._recording_wait.end()
            self._outage_wait.end()

    def _stream_until_done_or_window_closes(
        self, remote_path: str, offset_bytes: int, end_bytes: int | None, sink: ByteSink
    ) -> AdbResult:
        outage_started_at: float | None = None
        while True:
            before = self._received
            attempt = self._attempt(remote_path, offset_bytes, end_bytes, sink)
            if attempt.end is _AttemptEnd.COMPLETE:
                return AdbResult(0, "", "")
            if attempt.end is _AttemptEnd.CANCELLED:
                return AdbResult(EXIT_CANCELLED, "", "передача отменена")
            if attempt.end is _AttemptEnd.REFUSED:
                return AdbResult(EXIT_APP_REFUSED, "", attempt.problem)
            reconnect_failed = outage_started_at is not None and self._received == before
            if not reconnect_failed:
                outage_started_at = self._clock()  # окно считается от последнего принятого байта
            window = 0.0 if self._outage.is_declared else self._timing.reconnect_window_seconds
            if self._clock() - outage_started_at >= window:
                self._outage.declare()
                return AdbResult(EXIT_STALLED, "", f"{attempt.problem}; приложение не вернулось за {window:g} с")
            if reconnect_failed:
                self._outage_wait.begin()  # мгновенный обрыв, который лечится первой же попыткой, строки не стоит
            if self._cancelled.wait(self._timing.reconnect_pause_seconds):
                return AdbResult(EXIT_CANCELLED, "", "передача отменена")

    def _attempt(self, remote_path: str, offset_bytes: int, end_bytes: int | None, sink: ByteSink) -> _Attempt:
        """Одна попытка с позиции ``offset + received``."""
        start = offset_bytes + self._received
        try:
            last_byte = "" if end_bytes is None else str(end_bytes - 1)  # в HTTP конец отрезка — включительно
            self._connection.send_request("GET", remote_path, {"Range": f"bytes={start}-{last_byte}"})
            head = self._wait_for_head()
            if head is None:
                return _Attempt(_AttemptEnd.CANCELLED)
            early = self._judge_head(head, start, None if end_bytes is None else end_bytes - start)
            return early if early is not None else self._read_body(head, sink)
        except ConnectionLost as error:
            self._connection.close()
            self._recording_wait.end()
            return _Attempt(_AttemptEnd.BROKEN, f"связь с приложением оборвалась: {error}")
        except ProtocolViolation as error:
            self._connection.close()
            return _Attempt(_AttemptEnd.REFUSED, f"приложение ответило не по протоколу ({error})")

    def _wait_for_head(self) -> ReplyHead | None:
        """Ждёт заголовки ответа; на молчании применяет то же правило, что и для тела. ``None`` — отмена."""
        silence = _Silence(self._clock)
        while True:
            if self._cancelled.is_set():
                self._connection.close()
                return None
            head = self._connection.try_read_head()
            if head is not None:
                return head
            self._on_quiet_poll(silence)

    def _judge_head(self, head: ReplyHead, start: int, expected_length: int | None) -> _Attempt | None:
        """Годится ли ответ для чтения тела; ``None`` — годится, иначе итог попытки.

        ``expected_length`` — длина отрезка, если просили отрезок: иная длина ответа значит «конец отрезка не понят».
        """
        if head.status == STATUS_SERVICE_UNAVAILABLE:
            self._connection.close()
            return _Attempt(_AttemptEnd.BROKEN, "приложение занято (слишком много соединений)")
        if head.status >= 400 or head.status not in (STATUS_OK, STATUS_PARTIAL_CONTENT):
            body = self._connection.read_small_body(head, self._timing.control_timeout_seconds, self._clock)
            self.refusal = describe_error_reply(head.status, body)
            return _Attempt(_AttemptEnd.REFUSED, str(self.refusal))
        content_range = head.content_range
        if head.status == STATUS_PARTIAL_CONTENT and (content_range is None or content_range[0] != start):
            self._connection.close()
            return _Attempt(_AttemptEnd.REFUSED, f"приложение вернуло не то место файла (просили {start}, ответ {content_range})")
        if head.status == STATUS_OK and start != 0:
            self._connection.close()
            return _Attempt(_AttemptEnd.REFUSED, "приложение проигнорировало Range и отдаёт файл с начала")
        if head.content_length is None:
            self._connection.close()
            return _Attempt(_AttemptEnd.REFUSED, "в ответе приложения нет Content-Length")
        if expected_length is not None and head.content_length != expected_length:
            self._connection.close()
            return _Attempt(_AttemptEnd.REFUSED, f"просили {expected_length} Б, приложение отдаёт {head.content_length} Б")
        return None

    def _read_body(self, head: ReplyHead, sink: ByteSink) -> _Attempt:
        """Читает тело ровно ``Content-Length`` байтов; закрытие раньше — обрыв."""
        remaining = head.content_length or 0
        silence = _Silence(self._clock)
        while remaining > 0:
            if self._cancelled.is_set():
                self._connection.close()
                return _Attempt(_AttemptEnd.CANCELLED)
            try:
                count = self._connection.receive_body_into(self._buffer[: min(len(self._buffer), remaining)])
            except TimeoutError:
                self._on_quiet_poll(silence)
                continue
            if count == 0:
                self._connection.close()
                return _Attempt(_AttemptEnd.BROKEN, "приложение закрыло соединение, не отдав файл до конца")
            silence.data_arrived()
            self._recording_wait.end()
            self._outage_wait.end()
            self._outage.clear()  # данные идут: телефон на связи
            sink(bytes(self._buffer[:count]))
            self._received += count
            remaining -= count
        if head.keeps_alive:
            self._connection.finish_reply()
        else:
            self._connection.close()
        return _Attempt(_AttemptEnd.COMPLETE)

    def _on_quiet_poll(self, silence: _Silence) -> None:
        """Срок опроса прошёл без данных. Молчание дольше порога — спросить приложение, идёт ли съёмка.

        Съёмка — ждём дальше (счётчик молчания обнуляется, строка человеку одна). Иначе — обрыв: ``ConnectionLost``.
        """
        if self._clock() - silence.last_data_at < self._timing.stream_silence_seconds:
            return
        info = self._info_poll.ask()
        if info is not None and info.waiting_for_recording:
            self._outage_wait.end()  # телефон отвечает: ждём уже съёмку, а не связь
            self._recording_wait.begin()
            silence.data_arrived()
            return
        reason = "не отвечает на /v1/info" if info is None else "ответило ready, а файл молчит"
        raise ConnectionLost(f"файл молчит {self._timing.stream_silence_seconds:g} с, приложение {reason}")


class AppTransport:
    """``FileTransport`` «приложение»: пул из ``streams`` соединений, по одному на одновременную передачу."""

    def __init__(
        self,
        endpoint: Endpoint,
        streams: int,
        timing: AppTiming,
        clock: Clock,
        report: Reporter,
        piece_bytes: int = APP_PIECE_BYTES,
    ) -> None:
        self._piece_bytes = piece_bytes
        self._streams = streams
        self._timing = timing
        self._clock = clock
        self._cancelled = threading.Event()
        self._recording_notice = WaitingNotice(report, WAITING_FOR_RECORDING_MESSAGE)
        self._outage_notice = WaitingNotice(report, connection_lost_message(timing.reconnect_window_seconds))
        self._outage = OutageMemory()
        self._info_poll = SharedInfoPoll(endpoint, timing, clock)
        self._free_slots: queue.Queue[tuple[int, AppConnection]] = queue.Queue()
        # Подключение потока файла короткое (как при опознании): пропавший телефон не держит поток 10 с на каждую попытку.
        self._connections = [AppConnection(endpoint, timing.identify_timeout_seconds, timing.poll_seconds) for _ in range(streams)]
        for stream_id, connection in enumerate(self._connections):
            self._free_slots.put((stream_id, connection))

    @property
    def label(self) -> str:
        return f"приложение, {self._streams} {streams_word(self._streams)}"

    @property
    def piece_bytes(self) -> int:
        return self._piece_bytes

    @contextmanager
    def lease_range_streamer(self) -> Generator[RemoteRangeStreamer, None, None]:
        """Контракт ``RangedFileTransport``: источник отрезков большого файла."""
        with self.lease_file_streamer() as streamer:
            yield streamer.stream_range

    @contextmanager
    def lease_streamer(self) -> Generator[RemoteFileStreamer, None, None]:
        """Контракт ``FileTransport``: источник байтов на время одной передачи."""
        with self.lease_file_streamer() as streamer:
            yield streamer

    @contextmanager
    def lease_file_streamer(self) -> Generator[AppFileStreamer, None, None]:
        """Берёт свободное соединение (ждёт, если заняты все) и возвращает его, когда передача кончилась."""
        stream_id, connection = self._free_slots.get()
        try:
            yield AppFileStreamer(
                stream_id,
                connection,
                self._timing,
                self._clock,
                self._cancelled,
                self._recording_notice,
                self._outage_notice,
                self._outage,
                self._info_poll,
            )
        finally:
            # Незавершённый ответ в соединении оставить нельзя: следующий файл прочитал бы его хвост как свой ответ.
            if connection.has_unread_reply:
                connection.close()
            self._free_slots.put((stream_id, connection))

    def read_whole_file(self, remote_path: str) -> bytes:
        """Файл целиком в память (манифест ``series.json``) тем же путём, что и крупные: с ожиданием съёмки и докачкой.

        Ошибку сервера поднимает как ``AppReplyError`` (по коду вызывающий отличает «пишется сейчас»), прочий сбой — ``PullError``.
        """
        collected = bytearray()
        with self.lease_file_streamer() as stream_file:
            result = stream_file(remote_path, 0, collected.extend)
            if result.returncode != 0:
                if stream_file.refusal is not None:
                    raise stream_file.refusal
                raise PullError(f"не удалось прочитать {remote_path}: {result.stderr.strip() or f'код {result.returncode}'}")
        return bytes(collected)

    def cancel(self) -> None:
        self._cancelled.set()

    def close(self) -> None:
        for connection in self._connections:
            connection.close()
