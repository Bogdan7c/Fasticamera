"""Докачиваемое скачивание файлов записи с телефона: поток ``adb exec-out``, суммы CRC32C, ход и скорость.

Почему не ``adb pull``: он не умеет продолжать файл с места обрыва. Здесь каждый файл читается с телефона командой
``tail -c +<смещение+1>`` через ``adb exec-out`` (двоичный поток без перекодировки) и дописывается в ``<имя>.part``.
Инвариант: размер ``.part`` на диске всегда равен числу байтов, принятых из потока подряд с начала файла, поэтому
после обрыва (Ctrl+C, отвал adb, перегрев выключил Wi-Fi-отладку) смещение берётся прямо из размера файла, а стык
не теряет и не дублирует ни байта. Итоговое имя файл получает только после проверки размера и суммы.
Откуда берутся байты (adb, прямой TCP, приложение по сети), загрузчик не знает: источник выдаёт ``FileTransport``.
Большой файл способ, который умеет отрезки (``RangedFileTransport``), качает по частям: карта принятого — в
``raw_series_pull_pieces``, а правило «итоговое имя только после проверки» одно на оба пути и живёт здесь.
Сумму CRC32C считает внедряемая функция (``raw_series_pull_crc``: быстрый бинарь или запасной Python).
"""

from __future__ import annotations

import os
import select
import subprocess
import tempfile
import threading
import time
from collections.abc import Generator
from contextlib import contextmanager
from dataclasses import dataclass
from enum import Enum
from functools import partial
from pathlib import Path

from device_thermal_log import AdbResult
from raw_series_pull_common import (
    AdbStreamer,
    ByteSink,
    Clock,
    FileTransport,
    PullError,
    RangedFileTransport,
    RemoteFileStreamer,
    Reporter,
    format_bytes,
    format_duration,
    format_rate,
    streams_word,
)
from raw_series_pull_config import (
    CANCEL_POLL_SECONDS,
    PARTIAL_SUFFIX,
    PROGRESS_INTERVAL_SECONDS,
    STREAM_CHUNK_BYTES,
    STREAM_STALL_TIMEOUT_SECONDS,
)
from raw_series_pull_crc import Crc32cCalculator, crc32c_of_file
from raw_series_pull_manifest import FileSeal
from raw_series_pull_pieces import PendingPiece, PiecedFile, collapse_to_prefix

# Код «adb не ответил»: как у ``run_adb_subprocess`` в ``device_thermal_log`` при зависании.
EXIT_STALLED = 124
EXIT_ADB_NOT_STARTED = 127

class TransferProgress:
    """Ход забора одной записи: сколько принято, скорость, оставшееся время; строка не чаще раза в интервал.

    Скорость считается только по байтам, принятым в этом запуске: уже лежавшее на диске (докачка) скорость
    не завышает. Часы и вывод приходят снаружи, чтобы тесты не ждали секунды.

    Потокобезопасна: файлы записи качаются параллельно, и все потоки пишут в один счётчик; ход и скорость —
    суммарные по записи.
    """

    def __init__(
        self,
        label: str,
        total_bytes: int,
        report: Reporter,
        clock: Clock,
        interval_seconds: float = PROGRESS_INTERVAL_SECONDS,
    ) -> None:
        self._label = label
        self._total_bytes = total_bytes
        self._report = report
        self._clock = clock
        self._interval_seconds = interval_seconds
        self._started_at = clock()
        self._last_report_at = self._started_at
        self._already_on_disk_bytes = 0
        self._received_bytes = 0
        self._lock = threading.Lock()  # защищает счётчики и «время последней строки» от гонки потоков

    def credit_existing(self, byte_count: int) -> None:
        """Эти байты уже лежат на диске с прошлого запуска: в «сколько готово» входят, в скорость — нет."""
        with self._lock:
            self._already_on_disk_bytes += byte_count

    def add_received(self, byte_count: int) -> None:
        with self._lock:
            self._received_bytes += byte_count
            now = self._clock()
            if now - self._last_report_at >= self._interval_seconds:
                self._last_report_at = now
                self._report(self._status_line_locked(now))

    @property
    def received_bytes(self) -> int:
        with self._lock:
            return self._received_bytes

    def _average_rate(self, now: float) -> float:
        return self._received_bytes / max(now - self._started_at, 1e-6)

    def status_line(self, now: float) -> str:
        with self._lock:
            return self._status_line_locked(now)

    def _status_line_locked(self, now: float) -> str:
        """Строка хода; вызывающий уже держит замок."""
        done = self._already_on_disk_bytes + self._received_bytes
        percent = 100 * done / self._total_bytes if self._total_bytes else 100.0
        rate = self._average_rate(now)
        remaining = max(self._total_bytes - done, 0)
        eta = f", осталось ~{format_duration(remaining / rate)}" if rate > 0 else ""
        return (
            f"{self._label}: {format_bytes(done)} из {format_bytes(self._total_bytes)} ({percent:.0f}%), "
            f"{format_rate(rate)}{eta}"
        )

    def summary_line(self) -> str:
        """Итог по записи: сколько принято за запуск и средняя скорость (так меряются Wi-Fi и кабель)."""
        with self._lock:
            elapsed = max(self._clock() - self._started_at, 1e-6)
            return (
                f"{self._label}: принято {format_bytes(self._received_bytes)} за {format_duration(elapsed)}, "
                f"средняя скорость {format_rate(self._received_bytes / elapsed)}"
            )


class FetchKind(Enum):
    """Что пришлось сделать с файлом: различие нужно таблице итога и тестам, а не только «получилось»."""

    ALREADY_COMPLETE = "уже целый"
    DOWNLOADED = "скачан"
    RESUMED = "докачан с места остановки"


@dataclass(frozen=True)
class FetchResult:
    name: str
    kind: FetchKind
    resumed_from_bytes: int = 0


def build_tail_command(serial: str, remote_path: str, offset_bytes: int) -> list[str]:
    """Команда adb: байты файла с позиции ``offset_bytes`` (с нуля) до конца.

    ``tail -c +N`` считает позицию с единицы, отсюда ``+1``: при смещении 0 читается весь файл, при смещении
    ``k`` — первый непринятый байт, без повтора ``k``-го и без пропуска.
    """
    return ["adb", "-s", serial, "exec-out", "tail", "-c", f"+{offset_bytes + 1}", remote_path]


class ResumableFileDownloader:
    """Скачивает файлы одной записи в каталог ``local_directory``; владеет правилами ``.part``, смещения и сверки.

    Откуда берутся байты (adb или прямой TCP), загрузчик не знает: источник выдаёт ``transport``. ``fetch`` можно
    звать из нескольких потоков для РАЗНЫХ файлов: у каждого файла свои ``.part`` и свой источник.
    """

    def __init__(
        self,
        transport: FileTransport,
        local_directory: Path,
        progress: TransferProgress,
        crc32c: Crc32cCalculator = crc32c_of_file,
    ) -> None:
        self._transport = transport
        self._local_directory = local_directory
        self._progress = progress
        self._crc32c = crc32c

    def fetch(self, remote_path: str, name: str, remote_size: int, seal: FileSeal | None) -> FetchResult:
        """Приводит файл на ПК к виду телефона: пропускает целый, докачивает частичный, иначе качает с нуля.

        ``seal`` — печать из манифеста (если файл в ней есть): после скачивания сверяется CRC32C.
        """
        if self._already_whole(name, remote_size, seal):
            return FetchResult(name, FetchKind.ALREADY_COMPLETE)
        final_path = self._local_directory / name
        part_path = self._local_directory / (name + PARTIAL_SUFFIX)
        collapse_to_prefix(self._local_directory, name, remote_size)  # прошлый запуск мог качать этот файл по частям
        resumed_from = self._usable_partial_size(part_path, remote_size)
        self._progress.credit_existing(resumed_from)
        if resumed_from < remote_size:
            self._stream_into(part_path, remote_path, name, resumed_from, remote_size)
        self._verify_partial(part_path, name, remote_size, seal)
        os.replace(part_path, final_path)
        return FetchResult(name, FetchKind.RESUMED if resumed_from else FetchKind.DOWNLOADED, resumed_from)

    def open_pieces(self, name: str, remote_size: int, seal: FileSeal | None, piece_bytes: int) -> PiecedFile | None:
        """Готовит загрузку большого файла по частям; ``None`` — файл уже лежит целый, качать нечего."""
        if self._already_whole(name, remote_size, seal):
            return None
        pieced = PiecedFile.open(self._local_directory, name, remote_size, piece_bytes)
        self._progress.credit_existing(pieced.received_bytes)
        return pieced

    def fetch_piece(
        self, transport: RangedFileTransport, remote_path: str, pieced: PiecedFile, piece: PendingPiece
    ) -> None:
        """Принимает одну часть. Разные части одного файла можно качать из разных потоков одновременно."""
        received = 0

        def write_and_count(chunk: bytes) -> None:
            nonlocal received
            write_chunk(chunk)
            received += len(chunk)
            self._progress.add_received(len(chunk))

        with pieced.writer(piece) as write_chunk, transport.lease_range_streamer() as stream_range:
            result = stream_range(remote_path, piece.offset, piece.length, write_and_count)
        if received < piece.length:
            raise self._connection_lost(pieced.name, pieced.received_bytes, pieced.size, result)

    def finish_pieces(self, pieced: PiecedFile, resumed_from: int, seal: FileSeal | None) -> FetchResult:
        """Все части приняты: та же проверка и то же переименование, что у файла, принятого подряд."""
        self._verify_partial(pieced.data_path, pieced.name, pieced.size, seal)
        os.replace(pieced.data_path, self._local_directory / pieced.name)
        pieced.forget_map()
        return FetchResult(pieced.name, FetchKind.RESUMED if resumed_from else FetchKind.DOWNLOADED, resumed_from)

    def _already_whole(self, name: str, remote_size: int, seal: FileSeal | None) -> bool:
        """Файл уже лежит под итоговым именем и сходится. Не сходится — стирается: качаем заново, как будто его нет."""
        final_path = self._local_directory / name
        if not final_path.exists():
            return False
        if self._is_intact(final_path, remote_size, seal):
            self._progress.credit_existing(remote_size)
            return True
        final_path.unlink()
        return False

    def _usable_partial_size(self, part_path: Path, remote_size: int) -> int:
        """Сколько байтов уже принято. Недокачка длиннее файла на телефоне — мусор: стираем, начинаем с нуля."""
        if not part_path.exists():
            part_path.touch()  # пустой файл нужен и для пустого файла телефона
            return 0
        have = part_path.stat().st_size
        if have > remote_size:
            part_path.write_bytes(b"")
            return 0
        return have

    def _stream_into(self, part_path: Path, remote_path: str, name: str, offset_bytes: int, remote_size: int) -> None:
        with part_path.open("ab") as part_file, self._transport.lease_streamer() as stream_file:

            def write_chunk(chunk: bytes) -> None:
                part_file.write(chunk)
                self._progress.add_received(len(chunk))

            result = stream_file(remote_path, offset_bytes, write_chunk)
        received_total = part_path.stat().st_size
        if received_total < remote_size:
            raise self._connection_lost(name, received_total, remote_size, result)

    @staticmethod
    def _connection_lost(name: str, received_total: int, remote_size: int, result: AdbResult) -> PullError:
        reason = result.stderr.strip() or f"код {result.returncode}"
        return PullError(
            f"{name}: связь оборвалась на {received_total} из {remote_size} Б ({reason}); "
            "скачанное сохранено, повторите ту же команду — докачает с этого места"
        )

    def _verify_partial(self, part_path: Path, name: str, remote_size: int, seal: FileSeal | None) -> None:
        """Размер и (если есть печать) сумма: расхождение — файл стирается, чтобы не докачивать порчу."""
        actual = part_path.stat().st_size
        if actual != remote_size:
            part_path.unlink()
            raise PullError(f"{name}: принято {actual} Б, а на телефоне {remote_size} Б; файл стёрт, повторите команду")
        if seal is not None and not self._matches_seal(part_path, seal):
            part_path.unlink()
            raise PullError(f"{name}: сумма CRC32C не сошлась с манифестом; файл стёрт, повторите команду")

    def _is_intact(self, path: Path, remote_size: int, seal: FileSeal | None) -> bool:
        return path.stat().st_size == remote_size and (seal is None or self._matches_seal(path, seal))

    def _matches_seal(self, path: Path, seal: FileSeal) -> bool:
        return path.stat().st_size == seal.byte_count and self._crc32c(path) == seal.crc32c


# Код «передачу отменили снаружи» (Ctrl+C в главном потоке): как «убит сигналом INT».
EXIT_CANCELLED = 130


class AdbTransport:
    """Прежний способ доставки: ``adb exec-out tail -c +N`` на каждый файл. Параллельные передачи независимы."""

    def __init__(self, serial: str, stream_adb: AdbStreamer | None = None, streams: int = 1) -> None:
        self._serial = serial
        self._cancelled = threading.Event()
        # Настоящий стример учитывает отмену; подставной (тесты) получает команду как раньше.
        self._stream_adb = stream_adb or partial(stream_adb_subprocess, cancel=self._cancelled)
        self._streams = streams

    @property
    def label(self) -> str:
        return f"adb, {self._streams} {streams_word(self._streams)}"

    @contextmanager
    def lease_streamer(self) -> Generator[RemoteFileStreamer, None, None]:
        def stream_file(remote_path: str, offset_bytes: int, sink: ByteSink) -> AdbResult:
            return self._stream_adb(build_tail_command(self._serial, remote_path, offset_bytes), sink)

        yield stream_file

    def cancel(self) -> None:
        self._cancelled.set()


def stream_adb_subprocess(
    command: list[str],
    sink: ByteSink,
    stall_timeout_seconds: float = STREAM_STALL_TIMEOUT_SECONDS,
    cancel: threading.Event | None = None,
) -> AdbResult:
    """Настоящий стример: stdout команды отдаётся в ``sink`` кусками по мере прихода.

    Молчание дольше ``stall_timeout_seconds`` — обрыв (код 124): иначе отвалившаяся Wi-Fi-отладка вешает сценарий
    навсегда. Процесс убивается при любом выходе, включая Ctrl+C; принятое ``sink`` уже получил. Если задан
    ``cancel`` и его выставили — выходим с кодом 130 за доли секунды (параллельные потоки при Ctrl+C).
    """
    try:
        with tempfile.TemporaryFile() as stderr_file:
            with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=stderr_file) as process:
                try:
                    pump_end = _pump_until_end_or_stall(process, sink, stall_timeout_seconds, cancel)
                finally:
                    if process.poll() is None:
                        process.kill()  # выход из ``with`` дождётся завершения и закроет поток
            stderr_file.seek(0)
            stderr_text = stderr_file.read().decode(errors="replace")
    except OSError as error:
        return AdbResult(EXIT_ADB_NOT_STARTED, "", f"не удалось запустить adb: {error}")
    if pump_end is _PumpEnd.STALLED:
        return AdbResult(EXIT_STALLED, "", f"adb не отдавал данные {stall_timeout_seconds:g} с")
    if pump_end is _PumpEnd.CANCELLED:
        return AdbResult(EXIT_CANCELLED, "", "передача отменена")
    return AdbResult(process.returncode, "", stderr_text)


class _PumpEnd(Enum):
    FINISHED = "поток кончился"
    STALLED = "поток замолчал"
    CANCELLED = "отменили снаружи"


def _pump_until_end_or_stall(
    process: subprocess.Popen, sink: ByteSink, stall_timeout_seconds: float, cancel: threading.Event | None
) -> _PumpEnd:
    """Читает stdout до конца потока, до молчания дольше срока или до отмены."""
    descriptor = process.stdout.fileno()
    # Без ``cancel`` ждём весь срок одним ``select`` (как раньше); с ним просыпаемся проверить отмену.
    wait_slice = stall_timeout_seconds if cancel is None else min(stall_timeout_seconds, CANCEL_POLL_SECONDS)
    last_data_at = time.monotonic()
    while True:
        if cancel is not None and cancel.is_set():
            return _PumpEnd.CANCELLED
        readable, _, _ = select.select([descriptor], [], [], wait_slice)
        if not readable:
            if time.monotonic() - last_data_at >= stall_timeout_seconds:
                return _PumpEnd.STALLED
            continue
        chunk = os.read(descriptor, STREAM_CHUNK_BYTES)
        if not chunk:
            return _PumpEnd.FINISHED
        last_data_at = time.monotonic()
        sink(chunk)
