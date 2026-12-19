"""Смена и конец потока камеры посреди сцены: события ``scene_stream_changed`` и ``scene_stream_ended`` журнала сцены.

Переворот, смена объектива и пересборка сессии кончают поток камеры и начинают новый; сцена на этом НЕ кончается. Рекордер
называет стык двумя событиями:

    scene_stream_changed   поток сменился: ``stream`` (main | secondary), ``cause`` (``camera_switched`` — камера другая |
                           ``stream_restarted`` — та же, поток пересобран), ``camera`` нового потока, последний записанный
                           кадр прежнего (``last_seq``, ``last_sensor_ns``) и первый нового (``seq``, ``sensor_ns``),
                           ``discarded`` — сколько кадров очереди выброшено сменой
    scene_stream_ended     поток второй камеры кончился и за срок не вернулся (``last_seq``/``last_sensor_ns`` может не быть)

Номера кадров сквозные через смену. Выброшенные кадры называет ``scene_frames_discarded`` (стоит прямо перед
``scene_stream_changed``). Номера между ``last_seq`` и ``seq``, которых там нет, — кадры, НЕ ДОЖДАВШИЕСЯ ответа камеры:
поток кончился раньше, записи ``camera_frame`` по ним нет, телефон их тоже не обработал. Метка ``sensor_ns`` нового потока при
обмене с тёплой камерой бывает чуть РАНЬШЕ ``last_sensor_ns`` (камеры шли одновременно): пауза тогда отрицательная — это не
ошибка.

Смена и конец второй камеры аномалиями НЕ считаются. Разрыв номеров и времени на самом стыке потоков (``seq_gap`` и
``sensor_gap`` общей проверки кадров) объясняется событием и не выдаётся аномалией; разрыв где-то ещё находится как раньше.
Этим модулем пользуются ``summary`` (одна строка на смену), ``scene-reconcile`` (справка и проверки противоречий), общая
проверка кадров камеры и ``at --seq``.
"""

from __future__ import annotations

from dataclasses import dataclass

from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_scene import (
    EVENT_FRAMES_DISCARDED,
    EVENT_STARTED,
    EVENT_STREAM_CHANGED,
    EVENT_STREAM_ENDED,
    first_scene_event,
    render_scene_lines,
    scene_events,
    scene_summary,
    stream_of,
)

CAUSE_CAMERA_SWITCHED = "camera_switched"
CAUSE_STREAM_RESTARTED = "stream_restarted"
MAIN_STREAM = "main"
SECONDARY_STREAM = "secondary"

# Слова причин и потоков для людей; слово, которого здесь нет, печатается как есть (журнал новее инструмента).
CAUSE_WORDS = {
    CAUSE_CAMERA_SWITCHED: "камера другая (переворот или смена объектива)",
    CAUSE_STREAM_RESTARTED: "поток пересобран, камера та же",
}
STREAM_WORDS = {MAIN_STREAM: "основной", SECONDARY_STREAM: "второй"}

NS_PER_MS = 1e6
NS_PER_S = 1e9
# Сколько номеров неответивших кадров называть поимённо (дальше — только число): чужое событие с огромным отрезком не должно
# раздуть ни память, ни вывод.
UNANSWERED_NUMBERS_LIMIT = 200


@dataclass(frozen=True)
class StreamChange:
    """Одна смена потока по событию ``scene_stream_changed`` плюс то, что из неё вычисляется."""

    t: int  # время записи события в журнале
    at_s: float | None  # секунды от начала сцены; ``None`` — начала нет
    stream: str
    cause: str | None
    camera: str | None
    last_seq: int | None
    last_sensor_ns: int | None
    seq: int | None
    sensor_ns: int | None
    discarded: int | None
    # Отрезки номеров, которые назвал ``scene_frames_discarded`` того же потока, обрезанные до открытого отрезка (last_seq, seq).
    named_discarded: tuple[tuple[int, int], ...]

    @property
    def pause_ms(self) -> float | None:
        """Пауза между последним кадром прежнего потока и первым нового по метке сенсора; отрицательная — камеры шли вместе."""
        if self.last_sensor_ns is None or self.sensor_ns is None:
            return None
        return (self.sensor_ns - self.last_sensor_ns) / NS_PER_MS

    @property
    def unanswered_count(self) -> int | None:
        """Сколько номеров между ``last_seq`` и ``seq`` не названо выброшенными: кадры, не дождавшиеся ответа камеры."""
        if self.last_seq is None or self.seq is None:
            return None
        between = max(self.seq - self.last_seq - 1, 0)
        return between - sum(last - first + 1 for first, last in self.named_discarded)

    def is_unanswered(self, number: int) -> bool:
        """Номер лежит строго между ``last_seq`` и ``seq`` и выброшенным не назван."""
        if self.last_seq is None or self.seq is None or not self.last_seq < number < self.seq:
            return False
        return not any(first <= number <= last for first, last in self.named_discarded)

    def unanswered_numbers(self) -> list[int]:
        """Номера неответивших кадров по возрастанию, не больше ``UNANSWERED_NUMBERS_LIMIT`` (счёт целиком — ``unanswered_count``)."""
        if self.last_seq is None or self.seq is None:
            return []
        found: list[int] = []
        for number in range(self.last_seq + 1, self.seq):
            if len(found) >= UNANSWERED_NUMBERS_LIMIT:
                break
            if self.is_unanswered(number):
                found.append(number)
        return found

    def as_json(self) -> dict:
        return {
            "at_s": self.at_s,
            "stream": self.stream,
            "cause": self.cause,
            "camera": self.camera,
            "last_seq": self.last_seq,
            "last_sensor_ns": self.last_sensor_ns,
            "seq": self.seq,
            "sensor_ns": self.sensor_ns,
            "pause_ms": self.pause_ms,
            "discarded": self.discarded,
            "unanswered_frames": self.unanswered_count,
            "unanswered_numbers": self.unanswered_numbers(),
        }


@dataclass(frozen=True)
class StreamEnd:
    """Конец потока по событию ``scene_stream_ended``: поток не вернулся за срок, сцена идёт без него."""

    at_s: float | None
    stream: str
    last_seq: int | None
    last_sensor_ns: int | None

    def as_json(self) -> dict:
        return {"at_s": self.at_s, "stream": self.stream, "last_seq": self.last_seq, "last_sensor_ns": self.last_sensor_ns}


def _scene_start_ns(journal: Journal) -> int | None:
    """Начало сцены для отсчёта времени: запись ``scene_started``, иначе начало журнала; нет ни того ни другого — ``None``."""
    started = first_scene_event(journal, EVENT_STARTED)
    started_t = None if started is None else int_field(started, "t")
    return started_t if started_t is not None else journal.started_ns


def _seconds_since(start_ns: int | None, time_ns: int) -> float | None:
    return None if start_ns is None else (time_ns - start_ns) / NS_PER_S


def _named_discarded_spans(journal: Journal, stream: str, last_seq: int | None, seq: int | None) -> tuple[tuple[int, int], ...]:
    """Отрезки номеров из ``scene_frames_discarded`` потока ``stream``, обрезанные до (last_seq, seq) и слитые без наложений."""
    if last_seq is None or seq is None:
        return ()
    clipped: list[tuple[int, int]] = []
    for record in scene_events(journal, EVENT_FRAMES_DISCARDED):
        first, last = int_field(record, "first_seq"), int_field(record, "last_seq")
        if first is None or last is None or stream_of(record) != stream:
            continue
        low, high = max(first, last_seq + 1), min(last, seq - 1)
        if low <= high:
            clipped.append((low, high))
    merged: list[tuple[int, int]] = []
    for low, high in sorted(clipped):
        if merged and low <= merged[-1][1] + 1:
            merged[-1] = (merged[-1][0], max(merged[-1][1], high))
        else:
            merged.append((low, high))
    return tuple(merged)


def stream_changes(journal: Journal) -> list[StreamChange]:
    """Смены потока журнала в порядке файла. Журнал без события даёт пустой список."""
    start_ns = _scene_start_ns(journal)
    changes: list[StreamChange] = []
    for record in scene_events(journal, EVENT_STREAM_CHANGED):
        stream = stream_of(record)
        last_seq, seq = int_field(record, "last_seq"), int_field(record, "seq")
        changes.append(
            StreamChange(
                t=record["t"],
                at_s=_seconds_since(start_ns, record["t"]),
                stream=stream,
                cause=str_field(record, "cause"),
                camera=str_field(record, "camera"),
                last_seq=last_seq,
                last_sensor_ns=int_field(record, "last_sensor_ns"),
                seq=seq,
                sensor_ns=int_field(record, "sensor_ns"),
                discarded=int_field(record, "discarded"),
                named_discarded=_named_discarded_spans(journal, stream, last_seq, seq),
            )
        )
    return changes


def stream_ends(journal: Journal) -> list[StreamEnd]:
    """Концы потоков (``scene_stream_ended``) в порядке файла."""
    start_ns = _scene_start_ns(journal)
    return [
        StreamEnd(
            at_s=_seconds_since(start_ns, record["t"]),
            stream=stream_of(record),
            last_seq=int_field(record, "last_seq"),
            last_sensor_ns=int_field(record, "last_sensor_ns"),
        )
        for record in scene_events(journal, EVENT_STREAM_ENDED)
    ]


# ---- текст: одна строка на событие (общая для summary и справки scene-reconcile) ----


def _time_text(at_s: float | None) -> str:
    return "время от начала сцены н/д" if at_s is None else f"{at_s:.2f} с от начала сцены"


def _pause_text(pause_ms: float | None) -> str:
    if pause_ms is None:
        return "н/д"
    return f"{pause_ms:.1f} мс" + (" (камеры шли одновременно)" if pause_ms < 0 else "")


def describe_change(entry: dict) -> str:
    """Смена потока (``StreamChange.as_json``) одной строкой: когда, поток, причина, камера, пауза, выброшено, без ответа.

    Печатается из словаря раздела, а не из журнала: так текст ``summary`` и его ``--json`` не могут разойтись."""
    cause = "причина н/д" if entry["cause"] is None else CAUSE_WORDS.get(entry["cause"], entry["cause"])
    camera = "н/д" if entry["camera"] is None else entry["camera"]
    known_frames = entry["last_seq"] is not None and entry["seq"] is not None
    frames = f"seq {entry['last_seq']} -> {entry['seq']}" if known_frames else "н/д"
    discarded = "н/д" if entry["discarded"] is None else str(entry["discarded"])
    unanswered = "н/д" if entry["unanswered_frames"] is None else str(entry["unanswered_frames"])
    return (
        f"{STREAM_WORDS.get(entry['stream'], entry['stream'])} поток сменился на {_time_text(entry['at_s'])}: {cause}; новая камера {camera}; "
        f"кадры {frames}; пауза между кадрами {_pause_text(entry['pause_ms'])}; выброшено кадров {discarded}; "
        f"не дождались ответа камеры {unanswered}"
    )


def describe_end(entry: dict) -> str:
    """Конец потока (``StreamEnd.as_json``) одной строкой: когда, чей поток, последний кадр и что сцена идёт дальше."""
    stream_word = STREAM_WORDS.get(entry["stream"], entry["stream"])
    last = "кадров не дал" if entry["last_seq"] is None else f"последний записанный кадр seq={entry['last_seq']}"
    rest = "сцена идёт дальше одной основной камерой" if entry["stream"] == SECONDARY_STREAM else "сцена продолжается"
    return f"{stream_word} поток кончился на {_time_text(entry['at_s'])} и не вернулся: {last}; {rest}"


def render_stream_lines(scene: dict | None) -> list[str]:
    """Строки раздела ``summary``: смена и конец потока в порядке времени. Нет событий (старый журнал) — пусто."""
    if scene is None:
        return []
    rows = [(entry, "  Смена потока: " + describe_change(entry)) for entry in scene["stream_changes"]]
    rows += [(entry, "  Конец потока: " + describe_end(entry)) for entry in scene["stream_ends"]]
    # События без времени (начала сцены нет) идут в конец.
    rows.sort(key=lambda row: float("inf") if row[0]["at_s"] is None else row[0]["at_s"])
    return [text for _, text in rows]


# ---- раздел сводки: сцена + потоки ----


def scene_summary_with_streams(journal: Journal) -> dict | None:
    """Раздел ``scene`` сводки (``scene_summary``) плюс ``stream_changes`` и ``stream_ends``; у журнала видео — ``None``."""
    scene = scene_summary(journal)
    if scene is None:
        return None
    scene["stream_changes"] = [change.as_json() for change in stream_changes(journal)]
    scene["stream_ends"] = [end.as_json() for end in stream_ends(journal)]
    return scene


def render_scene_with_streams_lines(scene: dict | None) -> list[str]:
    """Строки раздела ``scene`` сводки и под ними смены и концы потоков. Старый журнал: те же строки, что были, без новых."""
    return [*render_scene_lines(scene), *render_stream_lines(scene)]


# ---- объяснение разрыва на стыке (общая проверка кадров камеры, ``at``) ----


def main_stream_junctions(journal: Journal) -> dict[int, int]:
    """Стыки основного потока: номер первого кадра нового потока (``seq``) → последний записанный кадр прежнего (``last_seq``)."""
    return {
        change.seq: change.last_seq
        for change in stream_changes(journal)
        if change.stream == MAIN_STREAM and change.seq is not None and change.last_seq is not None
    }


def is_stream_junction(junctions: dict[int, int], previous_seq: int, current_seq: int) -> bool:
    """Пара соседних по номеру записей ``camera_frame`` стоит ровно на стыке: ``current_seq`` — первый кадр нового потока, а
    ``previous_seq`` не раньше последнего записанного кадра прежнего. Выброшенные кадры в журнале есть (их запись сделала камера),
    поэтому ``previous_seq`` бывает и позже ``last_seq``: стык объясняет любой разрыв между ``last_seq`` и ``seq``, но не раньше."""
    last_seq = junctions.get(current_seq)
    return last_seq is not None and previous_seq >= last_seq


def describe_unanswered_frame(journal: Journal, number: int) -> str | None:
    """Если номер основного потока не дождался ответа камеры на смене потока — объяснение словами, иначе ``None``."""
    for change in stream_changes(journal):
        if change.stream == MAIN_STREAM and change.is_unanswered(number):
            return (
                f"номер {number} не дождался ответа камеры: поток кончился раньше (смена потока seq {change.last_seq} -> {change.seq}, "
                f"{EVENT_STREAM_CHANGED}); записи camera_frame по нему нет, телефон кадр не обработал"
            )
    return None
