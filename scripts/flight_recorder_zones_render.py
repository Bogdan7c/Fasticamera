"""Текст сводок шейдеров: короткие итоги кадра для ``at`` и таблица зон для ``zones`` (только вывод, без разбора)."""

from __future__ import annotations

from flight_recorder_zones import MEAN_NOT_OVER_AREA, FieldKind, ParsedSummary, axis_ranges, classify_field, field_totals, zone_values

_AGGREGATE_LABELS = {"min": " (наименьшее по зонам)", "max": " (наибольшее по зонам)"}
VALUE_DIGITS = 6  # знаков после запятой у долей и средних: хватает, чтобы видеть доли сотых процента


def format_value(value: float | None) -> str:
    return "-" if value is None else f"{value:.{VALUE_DIGITS}f}"


def render_digest_lines(digests: list[dict]) -> list[str]:
    """Строки для ``at``: по каждой сводке кадра её геометрия, суммы, доли и средние."""
    lines = []
    for digest in digests:
        grid = digest["grid"]
        extent, group = digest["extent"], digest["group"]
        lines.append(
            f"  сводка {digest['stage']}/{digest['variant']}: сетка {grid[0]}x{grid[1]}, выход {extent[0]}x{extent[1]} "
            f"{digest['unit']}, группа {group[0]}x{group[1]}"
        )
        for name, total in digest["totals"].items():
            if name in digest["fractions"]:
                lines.append(f"    {name}={total} доля={format_value(digest['fractions'][name])}")
            elif name in digest["means"]:
                lines.append(f"    {name}={total} среднее={format_value(digest['means'][name])}")
            else:
                scaled = digest.get("extreme_values", {}).get(name)
                unit = "" if scaled is None else f"; в единицах поля {format_value(scaled)}"
                label = _AGGREGATE_LABELS.get(digest.get("aggregates", {}).get(name), "")
                lines.append(f"    {name}={total}{label[:-1] + unit + ')' if unit and label else label}")
        warp = digest.get("warp")
        if warp is not None:
            lines.append(
                f"    варп (px сенсора): наименьший запас до края {warp['edge_margin_px_min']:g}, наибольший вылет {warp['edge_overrun_px_max']:g}, "
                f"сдвиг от «неподвижной камеры»: наибольший {warp['still_shift_px_max']:g}, средний {format_value(warp['still_shift_px_mean'])}"
            )
    return lines


def _meaning_text(field_name: str) -> str:
    meaning = classify_field(field_name)
    if meaning.kind is FieldKind.COUNT:
        return "доля = число / площадь зоны"
    if field_name in MEAN_NOT_OVER_AREA:
        return f"сумма как есть (шкала {meaning.scale}); среднее делится не на площадь, а на число ячеек — см. производные поля шумодава (accepted_d2_mean, mean_weight)"
    if meaning.kind is FieldKind.Q_SUM:
        return f"среднее = сумма / ({meaning.scale} × площадь зоны)"
    if meaning.kind is FieldKind.MIN:
        return "наименьшее по зоне; по кадру — наименьшее по зонам"
    if meaning.kind is FieldKind.MAX:
        return "наибольшее по зоне; по кадру — наибольшее по зонам"
    return "число как есть"


def render_zone_table(summary: ParsedSummary, field_name: str) -> list[str]:
    """Таблица зон одного поля: подписи прямоугольников по осям и значения «строка за строкой»."""
    columns = axis_ranges(summary.extent[0], summary.group[0], summary.columns)
    rows = axis_ranges(summary.extent[1], summary.group[1], summary.rows)
    values = zone_values(summary, field_name)
    total = field_totals(summary)[field_name]
    lines = [
        f"Стадия {summary.stage}/{summary.variant}, поле {field_name} ({_meaning_text(field_name)}); "
        f"сетка {summary.columns}x{summary.rows}, выход {summary.extent[0]}x{summary.extent[1]} {summary.unit}, "
        f"группа {summary.group[0]}x{summary.group[1]}",
        "Колонки по x: " + " ".join(f"c{index}=[{x0},{x1})" for index, (x0, x1) in enumerate(columns)),
        "Строки по y: " + " ".join(f"r{index}=[{y0},{y1})" for index, (y0, y1) in enumerate(rows)),
    ]
    cells = [format_value(entry["value"]) if entry["value"] is not None else str(entry["raw"]) for entry in values]
    width = max(len(cell) for cell in cells)
    for row in range(summary.rows):
        row_cells = cells[row * summary.columns : (row + 1) * summary.columns]
        lines.append(f"r{row:<2} " + " ".join(cell.rjust(width) for cell in row_cells))
    label = {FieldKind.MIN: "Наименьшее по зонам", FieldKind.MAX: "Наибольшее по зонам"}.get(classify_field(field_name).kind, "Сумма по кадру")
    lines.append(f"{label}: {total}")
    return lines
