"""События ``frame_discarded`` (sim-04d): кадр, который камера отдала, а видеопуть выбросил СОЗНАТЕЛЬНО.

    {"k":"event","event":"frame_discarded","seq":17,"sensor_ns":850,"place":"stabilizer_look_ahead","cause":"stream_ended"}

Это НЕ потеря скорости (``frame_lost``): система успевала, но кадр стал не нужен — сменилась камера, закрылся путь, кадр опоздал.
Поэтому:

  * в ``summary`` — число по месту и по причине (``discard_summary``);
  * в ``anomalies`` — справкой, одним пунктом на серию подряд идущих кадров с одним местом и причиной (kind ``frame_discarded``,
    текст начинается словами «справка, не потеря скорости»);
  * в ``at`` — строка «судьба кадра» (модуль ``flight_recorder_frame_fate``);
  * в ``lost`` — отдельной строкой; «подозреваемого по часам» для них не ищут, и ``lost_total`` они не растят;
  * в ``scene-reconcile`` — НЕ объяснение отсутствия кадра в сцене: сцену пишет рекордер, а выбрасывает видеопуть (разные потребители
    одного кадра).

Старые журналы события не знают: ``discard_summary`` тогда даёт нули, а аномалий нет.
"""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass
from typing import Protocol

from flight_recorder_log import Journal, int_field, str_field

EVENT_NAME = "frame_discarded"
KIND_DISCARDED = "frame_discarded"

# Слова для людей; значение, которого здесь нет, печатается как есть (журнал новее инструмента).
PLACE_WORDS = {
    "stabilizer_look_ahead": "окно взгляда вперёд стабилизатора",
    "viewfinder_queue": "очередь видоискателя",
    "video_intake": "приём видеопути",
}
CAUSE_WORDS = {
    "stream_ended": "поток камеры кончился",
    "stream_exchanged": "камеры обменялись ролями, поток не останавливался",
    "facing_changed": "направление камеры сменилось без остановки потока",
    "path_closed": "видеопуть закрыт",
    "published_late": "кадр опубликован позже более нового",
    "timestamp_not_newer": "метка сенсора не новее уже принятой",
}
UNKNOWN_WORD = "?"
# Причина потери, у которой есть место, и место, которое подразумевается без поля: очередь камеры в потоке кадров.
OVERFLOW_REASON, CAMERA_QUEUE_PLACE = "queue_overflow", "viewfinder_queue"


class _Sink(Protocol):
    """Куда складывать аномалии (``_Collector`` из ``flight_recorder_anomalies``)."""

    def add(self, kind: str, record: dict, text: str, *, frame_ref: dict | None = None) -> None: ...


@dataclass(frozen=True)
class DiscardedFrame:
    """Один выброшенный кадр: ключи кадра, где лежал и почему. Ключей может не быть — тогда ``None``."""

    record: dict
    seq: int | None
    sensor_ns: int | None
    place: str
    cause: str


def overflow_place_of(record: dict) -> str | None:
    """Где переполнение вытеснило кадр (``frame_lost`` с ``queue_overflow``); поля ``place`` нет — очередь камеры.
    У потерь по другим причинам места нет (``None``)."""
    if record.get("reason") != OVERFLOW_REASON:
        return None
    place = record.get("place")
    return CAMERA_QUEUE_PLACE if place is None else str(place)


def discarded_frames(journal: Journal) -> list[DiscardedFrame]:
    """События ``frame_discarded`` в порядке файла."""
    return [
        DiscardedFrame(
            record=record,
            seq=int_field(record, "seq"),
            sensor_ns=int_field(record, "sensor_ns"),
            place=str_field(record, "place") or UNKNOWN_WORD,
            cause=str_field(record, "cause") or UNKNOWN_WORD,
        )
        for record in journal.records
        if record.get("k") == "event" and record.get("event") == EVENT_NAME
    ]


def place_text(place: str) -> str:
    return f"{PLACE_WORDS[place]} ({place})" if place in PLACE_WORDS else place


def cause_text(cause: str) -> str:
    return f"{CAUSE_WORDS[cause]} ({cause})" if cause in CAUSE_WORDS else cause


# ---- сводка ----


def discard_summary(journal: Journal) -> dict:
    """Раздел ``frame_discarded`` сводки: всего, по месту, по причине и по паре «место/причина»."""
    found = discarded_frames(journal)
    return {
        "total": len(found),
        "by_place": _sorted_counts(Counter(item.place for item in found)),
        "by_cause": _sorted_counts(Counter(item.cause for item in found)),
        "by_place_and_cause": _sorted_counts(Counter(f"{item.place}/{item.cause}" for item in found)),
    }


def _sorted_counts(counts: Counter[str]) -> dict[str, int]:
    return dict(sorted(counts.items(), key=lambda item: (-item[1], item[0])))


def render_discard_lines(section: dict) -> list[str]:
    """Одна строка сводки; нет событий — строки нет (старые журналы и чистые записи остаются как были)."""
    if not section["total"]:
        return []
    pairs = ", ".join(f"{name}={count}" for name, count in section["by_place_and_cause"].items())
    return [f"Кадры, выброшенные видеопутём сознательно (frame_discarded, это не потеря скорости): {section['total']}; место/причина: {pairs}"]


def render_discard_lost_line(section: dict) -> list[str]:
    """Строка команды ``lost``: выброшенные кадры отдельно от потерянных; виновника по часам для них не ищут."""
    if not section["total"]:
        return []
    pairs = ", ".join(f"{name}={count}" for name, count in section["by_place_and_cause"].items())
    return [f"Выброшено видеопутём сознательно (frame_discarded): {section['total']} ({pairs}); это не потеря скорости, виновник по часам для них не ищется"]


# ---- аномалии (справкой) ----


def find_discard_anomalies(journal: Journal, sink: _Sink) -> None:
    """Справка по каждой серии подряд идущих кадров с одним местом и причиной (по возрастанию ``seq``; без ``seq`` — по одному)."""
    keyed = sorted((item for item in discarded_frames(journal) if item.seq is not None), key=lambda item: item.seq)
    for item in (item for item in discarded_frames(journal) if item.seq is None):
        sink.add(KIND_DISCARDED, item.record, _text([item]))
    for run in _runs(keyed):
        sink.add(KIND_DISCARDED, run[0].record, _text(run))


def _runs(keyed: list[DiscardedFrame]) -> list[list[DiscardedFrame]]:
    runs: list[list[DiscardedFrame]] = []
    for item in keyed:
        last = runs[-1][-1] if runs else None
        joins = last is not None and (item.place, item.cause) == (last.place, last.cause) and item.seq == last.seq + 1
        if joins:
            runs[-1].append(item)
        else:
            runs.append([item])
    return runs


def _text(run: list[DiscardedFrame]) -> str:
    first, last = run[0], run[-1]
    if first.seq is None:
        where = f"кадр sensor_ns={first.sensor_ns} (номера нет)"
    elif len(run) == 1:
        where = f"кадр seq={first.seq} sensor_ns={first.sensor_ns}"
    else:
        where = f"{len(run)} кадров seq {first.seq}..{last.seq} sensor_ns {first.sensor_ns}..{last.sensor_ns}"
    return f"справка, не потеря скорости: видеопуть выбросил сознательно {where}; место: {place_text(first.place)}; причина: {cause_text(first.cause)}"
