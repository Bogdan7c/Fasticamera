"""Команда ``current``: ток батареи по нескольким журналам сразу и сводная таблица окон «идёт запись» (доприёмка sim-04).

    flight_recorder.py current scene-1080p60.journal.jsonl video-1080p60.journal.jsonl scene-4k60.journal.jsonl video-4k60.journal.jsonl

Для каждого журнала печатается раздел ``battery_current`` (см. ``flight_recorder_battery_current``), в конце — таблица окон «идёт
запись» в порядке аргументов: число отсчётов, ток разряда (среднее и медиана, мА), мощность (мВт), можно ли сравнивать. Окно, которое
сравнивать нельзя (зарядка, неизвестный знак), в таблице помечено, а под таблицей названа причина крупно: число из такого окна в
сравнение не годится. Таблица ничего не вычитает и не делает выводов: какие два журнала сравнивать между собой — решает человек.
"""

from __future__ import annotations

from pathlib import Path

from flight_recorder_battery_current import WINDOW_RECORDING, battery_current_summary, render_battery_current_lines
from flight_recorder_log import Journal

EMPTY_JOURNAL_TEXT = "отсчётов battery_current нет: журнал снят сборкой без чтения тока или журнал включился слишком поздно"
NOT_COMPARABLE_TEXT = "нельзя сравнивать"


def build_current_report(journals: list[Journal], forced_sign: str | None) -> dict:
    """Отчёт по журналам: раздел каждого и строка таблицы окна «идёт запись»."""
    entries = []
    for journal in journals:
        section = battery_current_summary(journal, forced_sign)
        entries.append(
            {
                "file": str(journal.path),
                "name": _name_of(journal.path),
                "mode": "scene" if journal.is_scene else "video",
                "current": section,
            }
        )
    return {"journals": entries, "table": [_row_of(entry) for entry in entries]}


def _name_of(path: Path) -> str:
    return path.name.removesuffix(".journal.jsonl")


def _row_of(entry: dict) -> dict:
    section = entry["current"]
    base = {"name": entry["name"], "mode": entry["mode"]}
    if section is None:
        return {**base, "samples": 0, "mean_ma": None, "median_ma": None, "mean_mw": None, "comparable": False, "blockers": [EMPTY_JOURNAL_TEXT]}
    window = section["windows"][WINDOW_RECORDING]
    discharge, power = window["discharge_ma"], window["power_mw"]
    return {
        **base,
        "samples": window["samples"],
        "mean_ma": None if discharge is None else discharge["mean"],
        "median_ma": None if discharge is None else discharge["median"],
        "mean_mw": None if power is None or not power["n"] else power["mean"],
        "comparable": window["comparable"],
        "blockers": window["blockers"],
    }


def _cell(value: float | None, digits: int) -> str:
    return "—" if value is None else f"{value:.{digits}f}"


def render_current_text(report: dict) -> str:
    lines: list[str] = []
    for entry in report["journals"]:
        lines.append(f"{entry['name']} ({'RAW-сцена' if entry['mode'] == 'scene' else 'видео'}):")
        section_lines = render_battery_current_lines(entry["current"]) or [f"  {EMPTY_JOURNAL_TEXT}"]
        lines.extend(section_lines)
    if len(report["table"]) > 1:
        lines.append("")
        lines.append("Окно «идёт запись» (ток разряда: положительное число — разряд):")
        lines.append(f"{'журнал':<40} {'вид':<6} {'отсчётов':>8} {'среднее, мА':>12} {'медиана, мА':>12} {'мощность, мВт':>14}  сравнение")
        for row in report["table"]:
            verdict = "можно" if row["comparable"] else f"{NOT_COMPARABLE_TEXT.upper()}"
            lines.append(
                f"{row['name']:<40} {'сцена' if row['mode'] == 'scene' else 'видео':<6} {row['samples']:>8} "
                f"{_cell(row['mean_ma'], 1):>12} {_cell(row['median_ma'], 1):>12} {_cell(row['mean_mw'], 0):>14}  {verdict}"
            )
        for row in report["table"]:
            for blocker in row["blockers"]:
                lines.append(f"  {row['name']}: СРАВНИВАТЬ НЕЛЬЗЯ — {blocker}")
    return "\n".join(lines)
