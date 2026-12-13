"""Общие помощники сверки журнала со счётчиками старой диагностики (отчёт ``video-budget``): шумодав, автоматика 3A и следующие слои.

Один источник правды для: поиска раздела отчёта, неотрицательных миллисекунд, перевода в наносекунды, подсчёта записей в окне
``(после, до]``, покрытия окна журналом (предыстория, итог, период сброса на диск). Раньше эти помощники жили приватными в модулях
шумодава и копировались в модуль автоматики 3A; теперь оба слоя берут их отсюда.
"""

from __future__ import annotations

from bisect import bisect_right
from collections.abc import Sequence

from flight_recorder_log import Journal, int_field

NANOSECONDS_PER_MILLISECOND = 1e6


def find_section(node: object, name: str, depth: int) -> dict | None:
    """Раздел отчёта на верхнем уровне файла или в одном из вложенных объектов (на ``depth`` уровней вглубь)."""
    if not isinstance(node, dict):
        return None
    if isinstance(node.get(name), dict):
        return node[name]
    if depth <= 0:
        return None
    return next((found for child in node.values() if (found := find_section(child, name, depth - 1)) is not None), None)


def count_between(times: Sequence[int], after_ns: int, until_ns: int) -> int:
    """Сколько меток в ``(after_ns, until_ns]`` (``times`` по возрастанию); окно перевёрнуто — 0."""
    if until_ns <= after_ns:
        return 0
    return bisect_right(times, until_ns) - bisect_right(times, after_ns)


def non_negative_ms(value: object) -> float | None:
    """Неотрицательное конечное число миллисекунд (``bool`` числом не считается) или ``None``."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    number = float(value)
    return number if number >= 0 and number != float("inf") else None


def to_ns(milliseconds: float) -> int:
    return round(milliseconds * NANOSECONDS_PER_MILLISECOND)


def journal_coverage(journal: Journal) -> tuple[int | None, int | None]:
    """Отрезок меток ``t``, который журнал заведомо покрывает: ``(начало, конец)``; неизвестная граница — ``None``.

    Начало — старт записи минус длина предыстории из ``header.config.prehistory_ms`` (до неё записей в файле нет, и их нехватка
    ничего не значит). Конец — итог ``footer.ended_ns`` у целого журнала; у оборванного — последняя запись минус период сброса
    на диск (``flush_interval_ms``): убитое приложение не успевает сбросить последние записи.
    """
    config = journal.header.get("config")
    config = config if isinstance(config, dict) else {}
    started = journal.started_ns
    prehistory_ms = non_negative_ms(config.get("prehistory_ms")) or 0.0
    start = None if started is None else started - to_ns(prehistory_ms)
    last_record = max((record["t"] for record in journal.records), default=None)
    if journal.is_complete:
        ended = int_field(journal.footer or {}, "ended_ns")
        return start, ended if ended is not None else last_record
    flush_ms = non_negative_ms(config.get("flush_interval_ms")) or 0.0
    return start, None if last_record is None else last_record - to_ns(flush_ms)


def coverage_reason(journal: Journal, needed_from: int, needed_to: int) -> str | None:
    """Почему журнал не покрывает окно сверки ``[needed_from, needed_to]``; ``None`` — покрывает."""
    start, end = journal_coverage(journal)
    if start is None or end is None:
        return "границы покрытия журнала неизвестны (нет started_ns в заголовке или нет записей)"
    if start > needed_from:
        return (
            f"журнал начинается на {(start - needed_from) / 1e6:.0f} мс позже, чем нужно сверке "
            "(предыстория короче окна: показание before снято раньше начала журнала)"
        )
    if end < needed_to:
        return f"журнал кончается на {(needed_to - end) / 1e6:.0f} мс раньше at_stop (оборван или обрезан)"
    return None
