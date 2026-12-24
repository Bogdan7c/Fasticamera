"""Вывод команды ``table``: короткий текст на экран, CSV и JSON в файлы. Значения без изменений, ``None`` — пустая ячейка."""

from __future__ import annotations

import csv
import json
from pathlib import Path


def _cell(value: object) -> str:
    """Ячейка текста: пусто вместо ``None``, дробные — четыре значащие цифры, крупные целые числа не в экспоненте."""
    if value is None:
        return ""
    if isinstance(value, float):
        return f"{value:.4g}" if abs(value) < 10_000 else f"{value:.1f}"
    return str(value)


def _aligned(header: list[str], body: list[list[str]]) -> list[str]:
    widths = [max(len(line[number]) for line in [header, *body]) for number in range(len(header))]
    return ["  ".join(cell.ljust(width) for cell, width in zip(line, widths)).rstrip() for line in [header, *body]]


def _totals_lines(report: dict) -> list[str]:
    numbers = [["колонка", "ед.", "число", "пропусков", "среднее", "медиана", "p95", "мин", "макс"]]
    decisions = []
    units = {column["name"]: column["unit"] for column in report["columns"]}
    for name, totals in report["totals"].items():
        if "values" in totals:
            shown = ", ".join(f"{value}={count}" for value, count in totals["values"].items()) or "значений нет"
            decisions.append(f"  {name}: {shown}" + (f"; пропусков {totals['missing']}" if totals["missing"] else ""))
        else:
            numbers.append([name, units[name], str(totals["count"]), str(totals["missing"]), *(_cell(totals.get(key)) for key in ("mean", "median", "p95", "min", "max"))])
    lines = ["Итоги по отрезку (числа):", *_aligned(numbers[0], numbers[1:])] if len(numbers) > 1 else []
    if decisions:
        lines.extend(["Итоги по отрезку (решения):", *decisions])
    return lines


def render_table_text(report: dict, row_limit: int) -> str:
    """Экран: не больше ``row_limit`` строк (0 — все); итоги считаются по всему отрезку."""
    names = [column["name"] for column in report["columns"]]
    rows = report["rows"] if row_limit == 0 else report["rows"][:row_limit]
    lines = [f"Таблица: {report['input']}", f"Отрезок: {report['selection']}; кадров {report['frames']}"]
    lines.extend(_aligned(names, [[_cell(row[name]) for name in names] for row in rows]))
    if len(rows) < report["frames"]:
        lines.append(f"... показано {len(rows)} из {report['frames']} (--limit 0 — все; --csv/--json пишут все)")
    lines.extend(_totals_lines(report))
    lines.extend(f"Примечание: {note}" for note in report["notes"])
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)


def write_csv(report: dict, path: Path) -> None:
    """CSV только строк таблицы: заголовок — имена колонок (единицы в ``--list-columns``), ``None`` — пустая ячейка."""
    names = [column["name"] for column in report["columns"]]
    with path.open("w", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=names)
        writer.writeheader()
        writer.writerows(report["rows"])


def write_json(report: dict, path: Path) -> None:
    """Весь отчёт (колонки, строки, итоги, примечания)."""
    path.write_text(json.dumps(report, ensure_ascii=False) + "\n", encoding="utf-8")
