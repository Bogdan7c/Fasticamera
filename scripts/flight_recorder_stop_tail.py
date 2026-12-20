"""Событие ``stop_tail_timeout``: хвост стопа не дождался кадра границы за срок.

Поля (sim-04d, необязательные; в старых журналах их нет): ``boundary_ns`` — граница стопа (метка сенсора) и
``last_written_sensor_ns`` — метка сенсора последнего кадра, который попал в файл. Разница — сколько времени кадров не хватило
файлу до границы стопа. Нет обоих полей — текст как раньше, ничего не домысливается.
"""

from __future__ import annotations

from flight_recorder_log import int_field

EVENT_NAME = "stop_tail_timeout"
NS_PER_MS = 1e6


def stop_tail_text(record: dict) -> str:
    """Текст аномалии: имя события, поля и, если известны оба, сколько миллисекунд не хватило файлу до границы."""
    boundary_ns = int_field(record, "boundary_ns")
    last_written_ns = int_field(record, "last_written_sensor_ns")
    fields = " ".join(f"{name}={value}" for name, value in record.items() if name not in ("k", "t", "event"))
    head = f"{EVENT_NAME} {fields}".strip()
    if boundary_ns is None or last_written_ns is None:
        return head if fields == "" else f"{head}: сколько не хватило файлу, неизвестно (нет {_missing(boundary_ns, last_written_ns)})"
    shortfall_ms = (boundary_ns - last_written_ns) / NS_PER_MS
    if shortfall_ms < 0:
        return f"{head}: последний записанный кадр позже границы стопа на {-shortfall_ms:.1f} мс (недостачи нет, срок всё же вышел)"
    return f"{head}: файлу не хватило {shortfall_ms:.1f} мс до границы стопа (последний записанный кадр раньше границы)"


def _missing(boundary_ns: int | None, last_written_ns: int | None) -> str:
    names = [name for name, value in (("boundary_ns", boundary_ns), ("last_written_sensor_ns", last_written_ns)) if value is None]
    return " и ".join(names)
