"""Потери записей журнала: дыры в сквозном номере ``n`` и подробности события ``journal_records_lost`` (sim-05, E134, E139).

Со схемы 3 у каждой строки журнала (кроме ``header``/``footer``) есть сквозной номер ``n``: общий для всех полос, не
сбрасывается между файлами. Порядок строк в файле — по времени постановки в очередь, а ``n`` берётся в тот же момент, поэтому
внутри одного файла номера идут без пропусков, и дыра в ``n`` — потерянная запись. Событие ``journal_records_lost`` теперь само
называет потерю: границы номеров ``first_n``/``last_n``, отрезок кадров ``first_frame``/``last_frame`` (``seq`` и ``sensor_ns``)
и число записей без ключа кадра ``without_frame_key``. Поля необязательны: потеря без сведений (сбой диска) их не несёт.
"""

from __future__ import annotations

from flight_recorder_log import Journal, int_field

EVENT_NAME = "journal_records_lost"
# Сколько диапазонов дыр показывать в тексте и ``--json`` (счёт дыр при этом полный).
HOLE_RANGES_SHOWN = 5


def ordinals_report(journal: Journal) -> dict:
    """Сквозные номера ``n``: сколько записей их несёт, диапазон и дыры. Схема 1–2 — ``applicable = False`` (номеров нет)."""
    if not journal.has_ordinals_and_inputs:
        return {"applicable": False}
    ordinals = [ordinal for record in journal.records if (ordinal := int_field(record, "n")) is not None]
    unique = sorted(set(ordinals))
    ranges = _hole_ranges(unique)
    return {
        "applicable": True,
        "records_with_n": len(ordinals),
        "records_without_n": len(journal.records) - len(ordinals),
        "first_n": unique[0] if unique else None,
        "last_n": unique[-1] if unique else None,
        "holes": sum(last - first + 1 for first, last in ranges),
        "hole_ranges": [[first, last] for first, last in ranges[:HOLE_RANGES_SHOWN]],
        "hole_range_count": len(ranges),
        "duplicates": len(ordinals) - len(unique),
    }


def _hole_ranges(sorted_unique: list[int]) -> list[tuple[int, int]]:
    """Отрезки пропущенных номеров между соседними присутствующими: ``[1, 2, 5]`` -> ``[(3, 4)]``."""
    ranges: list[tuple[int, int]] = []
    for previous, current in zip(sorted_unique, sorted_unique[1:]):
        if current - previous > 1:
            ranges.append((previous + 1, current - 1))
    return ranges


def loss_events(journal: Journal) -> list[dict]:
    """События ``journal_records_lost`` в порядке файла, приведённые к одному виду (см. ``describe_loss``)."""
    return [describe_loss(record) for record in journal.records if record.get("k") == "event" and record.get("event") == EVENT_NAME]


def describe_loss(record: dict) -> dict:
    """Событие потери как словарь: полоса, число, границы ``n``, кадры. Чего в событии нет — ``None``."""
    lane = record.get("lane")
    return {
        "t": record.get("t"),
        "lane": lane if isinstance(lane, str) else "base",
        "count": int_field(record, "count") or 0,
        "first_n": int_field(record, "first_n"),
        "last_n": int_field(record, "last_n"),
        "first_frame": _frame_key(record.get("first_frame")),
        "last_frame": _frame_key(record.get("last_frame")),
        "without_frame_key": int_field(record, "without_frame_key") or 0,
    }


def _frame_key(value: object) -> dict | None:
    """Ключ кадра ``{seq, sensor_ns}`` из события; не объект или пустой — ``None``."""
    if not isinstance(value, dict):
        return None
    seq, sensor_ns = int_field(value, "seq"), int_field(value, "sensor_ns")
    return None if seq is None and sensor_ns is None else {"seq": seq, "sensor_ns": sensor_ns}


def loss_text(loss: dict) -> str:
    """Короткое описание потери для ``summary`` и ``anomalies``: сколько, какие номера, какие кадры."""
    parts = [f"потеряно записей {loss['count']} (полоса {loss['lane']})"]
    if loss["first_n"] is not None or loss["last_n"] is not None:
        parts.append(f"номера n {_range_text(loss['first_n'], loss['last_n'])}")
    frames = _frames_text(loss["first_frame"], loss["last_frame"])
    if frames is not None:
        parts.append(f"кадры {frames}")
    if loss["without_frame_key"]:
        parts.append(f"без ключа кадра {loss['without_frame_key']}")
    return ", ".join(parts)


def _range_text(first: int | None, last: int | None) -> str:
    if first is None or last is None or first == last:
        return str(first if first is not None else last)
    return f"{first}..{last}"


def _frames_text(first: dict | None, last: dict | None) -> str | None:
    """Отрезок кадров: по ``seq``, если он известен, иначе по ``sensor_ns``; ``None`` — кадров нет."""
    ends = [end for end in (first, last) if end is not None]
    if not ends:
        return None
    if all(end["seq"] is not None for end in ends):
        return f"seq {_range_text(ends[0]['seq'], ends[-1]['seq'])}"
    return f"sensor_ns {_range_text(ends[0]['sensor_ns'], ends[-1]['sensor_ns'])}"


def loss_frame_reference(loss: dict) -> dict | None:
    """Кадр, к которому привязать аномалию потери: первый названный. ``None`` — у потери кадра нет."""
    frame = loss["first_frame"] or loss["last_frame"]
    if frame is None:
        return None
    return {key: value for key, value in frame.items() if value is not None}
