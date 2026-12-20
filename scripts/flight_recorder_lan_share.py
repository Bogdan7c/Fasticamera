"""События ``lan_share`` (sim-05): состояние раздачи сцен по Wi-Fi.

    {"k":"event","event":"lan_share","phase":"serving","connections":2,"bytes_sent":1048576}

Раздача сцен на ПК занимает процессор, сеть и накопитель телефона во время ОБЫЧНОГО видео и RAW-сцены, поэтому журнал называет её:
без этого просадку видео в такой момент нечем объяснить. Поля события:

  * ``phase`` — ``off`` (раздача выключена), ``serving`` (включена и отдаёт), ``waiting_for_recording`` (включена, но идёт съёмка
    RAW-сцены: тела файлов замерли, съёмка главнее);
  * ``connections`` — сколько соединений открыто сейчас;
  * ``bytes_sent`` — сколько байт тела ответов отдано за всё время работы сервера (накопительно).

Что делает инструмент:

  * в ``summary`` — раздел ``lan_share``: сколько событий, сколько времени в каждой фазе, последние ``connections`` и ``bytes_sent``,
    максимум ``connections``; строка в текстовой сводке. Раздела нет (``None``), если событий нет: у видео без раздачи и у старых
    журналов ничего не меняется;
  * в ``anomalies`` — справка (kind ``lan_share``, текст начинается словами «справка, не потеря скорости»): в записи работала раздача,
    это возможная причина просадок. Ошибкой она не считается.

Время в фазе считается по порядку событий: фаза события живёт до метки ``t`` следующего события, а у последнего события — до конца
журнала (``footer.ended_ns``, а у оборванного журнала — до последней записи). Раздача, включённая до начала записи, попадает в журнал
событием из предыстории (приложение повторяет своё состояние в начале каждого файла), поэтому её время считается от этого события.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol

from flight_recorder_log import Journal, int_field, str_field

EVENT_NAME = "lan_share"
KIND_LAN_SHARE = "lan_share"

PHASE_OFF = "off"
PHASE_SERVING = "serving"
PHASE_WAITING = "waiting_for_recording"
# Фазы, в которых раздача включена (сервер принимает соединения): в них она может мешать записи.
ENABLED_PHASES = frozenset({PHASE_SERVING, PHASE_WAITING})

# Слова для людей; значение, которого здесь нет, печатается как есть (журнал новее инструмента).
PHASE_WORDS = {
    PHASE_OFF: "выключена",
    PHASE_SERVING: "отдаёт",
    PHASE_WAITING: "ждёт конца съёмки RAW-сцены",
}
UNKNOWN_WORD = "?"
NS_PER_SECOND = 1e9
SECONDS_DIGITS = 6  # округление секунд в JSON: микросекунды достаточно, «хвосты» двоичной дроби не нужны


class _Sink(Protocol):
    """Куда складывать аномалии (``_Collector`` из ``flight_recorder_anomalies``)."""

    def add(self, kind: str, record: dict, text: str, *, frame_ref: dict | None = None) -> None: ...


@dataclass(frozen=True)
class LanShareEvent:
    """Одно событие раздачи: метка журнала ``t``, фаза и счётчики. Чего нет в записи или что не целое — ``None``."""

    record: dict
    t: int
    phase: str
    connections: int | None
    bytes_sent: int | None


def lan_share_events(journal: Journal) -> list[LanShareEvent]:
    """События ``lan_share`` в порядке файла."""
    return [
        LanShareEvent(
            record=record,
            t=record["t"],
            phase=str_field(record, "phase") or UNKNOWN_WORD,
            connections=int_field(record, "connections"),
            bytes_sent=int_field(record, "bytes_sent"),
        )
        for record in journal.records
        if record.get("k") == "event" and record.get("event") == EVENT_NAME
    ]


def phase_word(phase: str) -> str:
    return f"{PHASE_WORDS[phase]} ({phase})" if phase in PHASE_WORDS else phase


# ---- сводка ----


def _journal_end_ns(journal: Journal, events: list[LanShareEvent]) -> int:
    """Конец журнала для последней фазы: итог ``footer.ended_ns``, у оборванного журнала — последняя запись; не раньше последнего события."""
    candidates = [events[-1].t]
    ended = int_field(journal.footer or {}, "ended_ns")
    if ended is not None:
        candidates.append(ended)
    elif journal.records:
        candidates.append(max(record["t"] for record in journal.records))
    return max(candidates)


def _phase_seconds(journal: Journal, events: list[LanShareEvent]) -> dict[str, float]:
    """Секунды в каждой фазе по порядку событий (ключи — в порядке первого появления фазы)."""
    nanoseconds: dict[str, int] = {}
    ends = [event.t for event in events[1:]] + [_journal_end_ns(journal, events)]
    for event, end_ns in zip(events, ends):
        nanoseconds[event.phase] = nanoseconds.get(event.phase, 0) + max(0, end_ns - event.t)
    return {phase: round(value / NS_PER_SECOND, SECONDS_DIGITS) for phase, value in nanoseconds.items()}


def _last_valid(values: list[int | None]) -> int | None:
    """Последнее значение из списка, которое есть (не ``None``); значения идут в порядке файла."""
    present = [value for value in values if value is not None]
    return present[-1] if present else None


def lan_share_summary(journal: Journal) -> dict | None:
    """Раздел ``lan_share`` сводки; ``None``, если в журнале нет ни одного события раздачи."""
    events = lan_share_events(journal)
    if not events:
        return None
    phase_events: dict[str, int] = {}
    for event in events:
        phase_events[event.phase] = phase_events.get(event.phase, 0) + 1
    connections = [event.connections for event in events]
    return {
        "events": len(events),
        "phase_events": phase_events,
        "phase_seconds": _phase_seconds(journal, events),
        "last_connections": _last_valid(connections),
        "last_bytes_sent": _last_valid([event.bytes_sent for event in events]),
        "max_connections": max((value for value in connections if value is not None), default=None),
    }


def render_lan_share_lines(section: dict | None) -> list[str]:
    """Строка сводки; раздела нет — строки нет (видео без раздачи и старые журналы остаются как были)."""
    if section is None:
        return []
    seconds = ", ".join(f"{phase_word(phase)} {value:.3f} с" for phase, value in section["phase_seconds"].items())
    return [
        f"Раздача сцен по Wi-Fi (lan_share): событий {section['events']}; время по фазам: {seconds}; "
        f"в конце соединений {_number_or_unknown(section['last_connections'])}, отдано байт {_number_or_unknown(section['last_bytes_sent'])}; "
        f"максимум соединений {_number_or_unknown(section['max_connections'])}"
    ]


def _number_or_unknown(value: int | None) -> str:
    return UNKNOWN_WORD if value is None else str(value)


# ---- аномалии (справкой) ----


def find_lan_share_anomalies(journal: Journal, sink: _Sink) -> None:
    """Одна справка на журнал: раздача была включена в записи. Только выключенная раздача (``off``) справки не даёт."""
    events = lan_share_events(journal)
    enabled = [event for event in events if event.phase in ENABLED_PHASES]
    section = lan_share_summary(journal)
    if not enabled or section is None:
        return
    seconds = section["phase_seconds"]
    serving_seconds = seconds.get(PHASE_SERVING, 0.0)
    waiting_seconds = seconds.get(PHASE_WAITING, 0.0)
    sent = _bytes_sent_during_journal(events)
    sent_text = "" if sent is None else f"; за запись отдано не меньше {sent} байт"
    sink.add(
        KIND_LAN_SHARE,
        enabled[0].record,
        "справка, не потеря скорости: в записи работала раздача сцен по Wi-Fi, это возможная причина просадок; "
        f"отдавала {serving_seconds:.3f} с, ждала конца съёмки RAW-сцены {waiting_seconds:.3f} с; "
        f"максимум соединений {_number_or_unknown(section['max_connections'])}{sent_text}",
    )


def _bytes_sent_during_journal(events: list[LanShareEvent]) -> int | None:
    """Сколько байт прибавилось между первым и последним событием с известным ``bytes_sent`` (счётчик накопительный); ``None`` — нечем мерить."""
    known = [event.bytes_sent for event in events if event.bytes_sent is not None]
    if len(known) < 2:
        return None
    return max(0, known[-1] - known[0])
