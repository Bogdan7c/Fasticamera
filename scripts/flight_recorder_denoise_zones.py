"""Производные поля сводок шумодава по зонам и вид «пластик» (команда ``zones``).

Сводка шейдера отдаёт сырые числа по зонам (``accepted_d2_q64_sum``, ``full_trust_cells``…). Для разбора «пластика» нужны
не они, а отношения; общее правило имён (``*_q<N>_sum`` делится на ВСЮ площадь зоны) для них неверно: средний ``d2`` принятых
ячеек делится на ЧИСЛО ПРИНЯТЫХ ячеек, а не на площадь. Поэтому отношения собраны здесь, в одном месте, и доступны как поля
команды ``zones`` (``--stage denoise_temporal --field accepted_d2_mean``) и как строки раздела ``at``.

Производные поля (ячейка = ячейка мозаики 2×2, E39):

``denoise_temporal`` — проверка истории по ячейкам, у которых история ЕСТЬ (``оценено`` = полное доверие + частичное +
    отказ + необъяснимое; ячейки без истории, вне кадра и пересвеченные в знаменатель не входят):
    ``accepted_d2_mean``  = accepted_d2_q64_sum / (64 × (full_trust_cells + partial_trust_cells)); принятых нет — значения нет
    ``accepted_share``    = (полное + частичное) / оценено
    ``partial_share``     = частичное / оценено
    ``rejected_share``    = отказ / оценено;   ``unexplained_share`` = необъяснимое / оценено
    ``mean_weight``       = weight_q1023_sum / (1023 × оценено)   [допущение: знаменатель — оценённые ячейки]
``denoise_spatial``: ``y_cleaned_share`` = y_cleaned_cells / площадь зоны; ``n_lt3_share``; ``bypass_share``;
    ``mean_n_eff`` = n_eff_q2_sum / (2 × площадь)   [допущение: знаменатель — вся площадь зоны]
``denoise_readout``: ``n_lt3_share``, ``fresh_share``, ``at_limit_share`` (доли площади), ``mean_n_eff`` (как выше).

Нет знаменателя (ноль оценённых или принятых ячеек) или нет поля в записи — значения нет (``None``), а не деление на ноль.
"""

from __future__ import annotations

import statistics
from collections.abc import Callable
from dataclasses import dataclass

from flight_recorder_config import Thresholds
from flight_recorder_denoise import DenoiseIndex
from flight_recorder_zones import ParsedSummary, ZoneRect, aggregate_over_zones, axis_ranges, zone_rects
from flight_recorder_zones_render import format_value

# Масштабы фиксированной точки сумм, закреплённые в именах полей (_q64_sum → 64): см. flight_recorder_zones.
D2_SCALE = 64
WEIGHT_SCALE = 1023
N_EFF_SCALE = 2

ZoneCounts = dict[str, int]  # сырые числа одной зоны (или всего кадра): имя поля → значение
DerivedFunction = Callable[[ZoneCounts, int], float | None]  # (числа, площадь в ячейках) → значение или None


class DerivedViewProblem(Exception):
    """Производное представление не построить: нет сводки нужной стадии или выбор неоднозначен (текст — человеку)."""


def _ratio(numerator: int | None, denominator: int | float | None) -> float | None:
    """Отношение; нет числителя или знаменатель не положителен — ``None`` (не ошибка деления)."""
    if numerator is None or denominator is None or denominator <= 0:
        return None
    return numerator / denominator


def _sum_of(counts: ZoneCounts, *names: str) -> int | None:
    """Сумма полей; нет хотя бы одного поля в записи — ``None`` (иначе недостающее молча считалось бы нулём)."""
    if any(name not in counts for name in names):
        return None
    return sum(counts[name] for name in names)


def _evaluated(counts: ZoneCounts) -> int | None:
    return _sum_of(counts, "full_trust_cells", "partial_trust_cells", "rejected_cells", "unexplained_cells")


def _accepted(counts: ZoneCounts) -> int | None:
    return _sum_of(counts, "full_trust_cells", "partial_trust_cells")


def _share_of_evaluated(field_name: str) -> DerivedFunction:
    return lambda counts, area: _ratio(counts.get(field_name), _evaluated(counts))


def _share_of_area(field_name: str) -> DerivedFunction:
    return lambda counts, area: _ratio(counts.get(field_name), area)


def _accepted_d2_mean(counts: ZoneCounts, area: int) -> float | None:
    accepted = _accepted(counts)
    return _ratio(counts.get("accepted_d2_q64_sum"), None if accepted is None else D2_SCALE * accepted)


def _accepted_share(counts: ZoneCounts, area: int) -> float | None:
    return _ratio(_accepted(counts), _evaluated(counts))


def _mean_weight(counts: ZoneCounts, area: int) -> float | None:
    evaluated = _evaluated(counts)
    return _ratio(counts.get("weight_q1023_sum"), None if evaluated is None else WEIGHT_SCALE * evaluated)


def _mean_n_eff(counts: ZoneCounts, area: int) -> float | None:
    return _ratio(counts.get("n_eff_q2_sum"), N_EFF_SCALE * area)


# стадия → имя производного поля → (функция, подпись для таблицы)
DERIVED_FIELDS: dict[str, dict[str, tuple[DerivedFunction, str]]] = {
    "denoise_temporal": {
        "accepted_d2_mean": (_accepted_d2_mean, "средний d2 принятых ячеек (на чистом шуме ≈ 1)"),
        "accepted_share": (_accepted_share, "доля принятых (полное + частичное доверие) среди оценённых"),
        "partial_share": (_share_of_evaluated("partial_trust_cells"), "доля частичного доверия среди оценённых"),
        "rejected_share": (_share_of_evaluated("rejected_cells"), "доля отказов среди оценённых"),
        "unexplained_share": (_share_of_evaluated("unexplained_cells"), "доля необъяснимых среди оценённых"),
        "mean_weight": (_mean_weight, "средний итоговый вес истории по оценённым ячейкам"),
    },
    "denoise_spatial": {
        "y_cleaned_share": (_share_of_area("y_cleaned_cells"), "доля ячеек, где включилась чистка яркости"),
        "n_lt3_share": (_share_of_area("n_lt3_cells"), "доля ячеек с n_eff < 3"),
        "bypass_share": (_share_of_area("bypass_cells"), "доля ячеек, пропущенных слоем"),
        "mean_n_eff": (_mean_n_eff, "средний n_eff по площади зоны"),
    },
    "denoise_readout": {
        "n_lt3_share": (_share_of_area("n_lt3_cells"), "доля ячеек с n_eff < 3"),
        "fresh_share": (_share_of_area("fresh_cells"), "доля свежих ячеек"),
        "at_limit_share": (_share_of_area("at_limit_cells"), "доля ячеек на пределе накопления"),
        "mean_n_eff": (_mean_n_eff, "средний n_eff по площади зоны"),
    },
}


def is_derived_field(stage: str, field_name: str) -> bool:
    return field_name in DERIVED_FIELDS.get(stage, {})


def derived_field_names(stage: str) -> tuple[str, ...]:
    return tuple(DERIVED_FIELDS.get(stage, {}))


def _zone_counts(summary: ParsedSummary, zone: int) -> ZoneCounts:
    return {name: values[zone] for name, values in summary.fields.items()}


def frame_counts(summary: ParsedSummary) -> ZoneCounts:
    """Сырые числа ВСЕГО кадра: суммы по зонам (``_min``/``_max`` у сводок шумодава не бывает, но правило одно — ``aggregate_over_zones``)."""
    return {name: aggregate_over_zones(name, values) for name, values in summary.fields.items()}


def derived_frame_values(summary: ParsedSummary) -> dict[str, float | None]:
    """Все производные поля стадии по кадру целиком (для ``at`` и итогов); у стадии нет производных — пустой словарь."""
    counts, area = frame_counts(summary), summary.units
    return {name: function(counts, area) for name, (function, _) in DERIVED_FIELDS.get(summary.stage, {}).items()}


def derived_zone_values(summary: ParsedSummary, field_name: str) -> list[dict]:
    """Значение производного поля по каждой зоне: прямоугольник и число (``value`` ``None`` — знаменателя в зоне нет)."""
    function, _ = DERIVED_FIELDS[summary.stage][field_name]
    rows = []
    for index, rect in enumerate(zone_rects(summary)):
        rows.append(
            {
                "zone": index, "column": index % summary.columns, "row": index // summary.columns,
                "rect": [rect.x0, rect.y0, rect.x1, rect.y1], "raw": None,
                "value": function(_zone_counts(summary, index), rect.area), "value_kind": "derived",
            }
        )
    return rows


def _overlap_area(first: ZoneRect, second: ZoneRect) -> int:
    width = min(first.x1, second.x1) - max(first.x0, second.x0)
    height = min(first.y1, second.y1) - max(first.y0, second.y0)
    return max(0, width) * max(0, height)


def derived_zone_values_on_grid(summary: ParsedSummary, field_name: str, target: ParsedSummary) -> list[dict]:
    """Производное поле ``summary``, пересчитанное на зоны ``target`` (стадии с ОДНИМ выходом, но разными сетками).

    У каждой стадии шумодава своя рабочая группа (временной слой — плитка 14×14, пространственный — 16×16, выдача — 32×2), а сетка
    зон строится по группам и урезается под их число: при заказанных 8×8 у временной стадии выходит 8×8, у пространственной 8×7,
    у выдачи 5×8. Зоны разных стадий — разные прямоугольники и по номеру не сопоставляются. Пересчёт: сырые числа зоны
    ``summary`` раскладываются по зонам ``target`` пропорционально площади перекрытия (внутри зоны считаем распределение ровным),
    затем применяется та же формула отношения. Значения приближённые — тем грубее, чем неровнее распределение внутри зоны.
    """
    function, _ = DERIVED_FIELDS[summary.stage][field_name]
    source_rects = zone_rects(summary)
    rows = []
    for index, rect in enumerate(zone_rects(target)):
        counts: dict[str, float] = {name: 0.0 for name in summary.fields}
        for zone, source in enumerate(source_rects):
            overlap = _overlap_area(rect, source)
            if overlap:
                for name, values in summary.fields.items():
                    counts[name] += values[zone] * overlap / source.area
        rows.append(
            {
                "zone": index, "column": index % target.columns, "row": index // target.columns,
                "rect": [rect.x0, rect.y0, rect.x1, rect.y1], "raw": None,
                "value": function(counts, rect.area), "value_kind": "derived_resampled",  # type: ignore[arg-type]
            }
        )
    return rows


def render_derived_table(summary: ParsedSummary, field_name: str) -> list[str]:
    """Таблица зон производного поля в том же виде, что у обычных полей (``flight_recorder_zones_render``)."""
    _, label = DERIVED_FIELDS[summary.stage][field_name]
    columns = axis_ranges(summary.extent[0], summary.group[0], summary.columns)
    rows = axis_ranges(summary.extent[1], summary.group[1], summary.rows)
    values = derived_zone_values(summary, field_name)
    cells = [format_value(entry["value"]) for entry in values]
    width = max(len(cell) for cell in cells)
    lines = [
        f"Стадия {summary.stage}/{summary.variant}, производное поле {field_name} ({label}); сетка {summary.columns}x{summary.rows}, "
        f"выход {summary.extent[0]}x{summary.extent[1]} {summary.unit}, группа {summary.group[0]}x{summary.group[1]}",
        "Колонки по x: " + " ".join(f"c{index}=[{x0},{x1})" for index, (x0, x1) in enumerate(columns)),
        "Строки по y: " + " ".join(f"r{index}=[{y0},{y1})" for index, (y0, y1) in enumerate(rows)),
    ]
    for row in range(summary.rows):
        lines.append(f"r{row:<2} " + " ".join(cell.rjust(width) for cell in cells[row * summary.columns : (row + 1) * summary.columns]))
    total = derived_frame_values(summary)[field_name]
    lines.append(f"По кадру целиком: {format_value(total)}")
    return lines


# ---- вид «пластик» ----

# Зоны другой стадии пересчитываются на зоны временной, только если не грубее их больше чем во столько раз на ось: у стадий свои
# рабочие группы (плитка 14x14, 16x16, 32x2), и при заказанной 8x8 временная даёт 8x8, пространственная 8x7, выдача 5x8 (1,14 и
# 1,6 раза); сетка 1x1 против 2x2 (2 раза) — уже размазывание одного числа по всем зонам, а не сопоставление.
MAX_RESAMPLE_COARSENING = 1.75

PLASTIC_VIEW = "plastic"  # имя готового вида для zones --view

FLAG_HIDDEN_BLENDING = "hidden_blending"  # история принята, а d2 высок: подмешивается сдвинутое прошлое (временной слой)
FLAG_LUMA_CLEANING = "spatial_luma_cleaning"  # включилась чистка яркости Smart Chroma на свежих ячейках (пространственный слой)


@dataclass(frozen=True)
class _StageSelection:
    summary: ParsedSummary | None
    note: str | None


def _pick(index: DenoiseIndex, stage: str, sensor_ns: int, variant: str | None, *, required: bool) -> _StageSelection:
    found = index.summary_of(stage, sensor_ns, variant)
    if len(found) > 1:
        raise DerivedViewProblem(f"у кадра несколько сводок стадии {stage!r} (варианты: {', '.join(item.variant for item in found)}); укажите --variant")
    if found:
        return _StageSelection(found[0], None)
    if required:
        have = sorted(name for name, by_frame in index.summaries.items() if sensor_ns in by_frame)
        raise DerivedViewProblem(f"у кадра sensor_ns={sensor_ns} нет сводки стадии {stage!r} (есть: {', '.join(have) or 'ни одной'})")
    return _StageSelection(None, f"сводки {stage} у кадра нет (на 4K60 пространственный слой выключен): колонки по ней пусты")


def _same_zones(left: ParsedSummary, right: ParsedSummary) -> bool:
    """Зоны двух сводок можно сопоставлять по номеру, только если совпадают сетка и выход (иначе это разные прямоугольники)."""
    return (left.columns, left.rows) == (right.columns, right.rows) and left.extent == right.extent


def build_plastic_view(index: DenoiseIndex, sensor_ns: int, thresholds: Thresholds, variant: str | None = None) -> dict:
    """Вид «пластик» кадра: по зонам средний d2 принятых ячеек относительно фона и чистка яркости.

    Фон — МЕДИАНА среднего d2 по зонам, где он определён (человек занимает меньшинство зон; на грубой сетке 1×1 фона нет).
    Флаги: ``hidden_blending`` — d2 зоны ≥ ``denoise_plastic_d2_ratio`` × фон при доле отказов не выше
    ``denoise_plastic_rejected_share_max`` (история принята, хотя в ней сдвинутый сигнал); ``spatial_luma_cleaning`` —
    доля ячеек с чисткой яркости ≥ ``denoise_plastic_y_cleaned_share_min``.
    """
    temporal = _pick(index, "denoise_temporal", sensor_ns, None, required=True).summary
    assert temporal is not None
    spatial = _pick(index, "denoise_spatial", sensor_ns, variant, required=False)
    readout = _pick(index, "denoise_readout", sensor_ns, None, required=False)
    notes = [note for note in (spatial.note, readout.note) if note is not None]
    spatial_summary = _comparable(temporal, spatial.summary, "denoise_spatial", notes)
    readout_summary = _comparable(temporal, readout.summary, "denoise_readout", notes)

    d2_values = derived_zone_values(temporal, "accepted_d2_mean")
    known_d2 = [entry["value"] for entry in d2_values if entry["value"] is not None]
    background = statistics.median(known_d2) if known_d2 else None
    if background is None:
        notes.append("средний d2 не определён ни в одной зоне (принятых ячеек нет): сравнивать с фоном нечего")
    elif background <= 0:
        notes.append("фоновый d2 не положителен: отношение к фону не считается")
        background = None
    elif len(known_d2) == 1:
        notes.append("средний d2 определён в одной зоне: фон — она сама, отношение всегда 1 (нужна сетка мельче: Settings → Debug → Summary Grid или device-smoke.sh --flight-recorder-grid 8 и мельче)")

    columns = {
        "accepted_share": derived_zone_values(temporal, "accepted_share"),
        "rejected_share": derived_zone_values(temporal, "rejected_share"),
        "unexplained_share": derived_zone_values(temporal, "unexplained_share"),
        "partial_share": derived_zone_values(temporal, "partial_share"),
        "y_cleaned_share": _column_on(spatial_summary, "y_cleaned_share", temporal),
        "n_lt3_share": _column_on(spatial_summary, "n_lt3_share", temporal),
        "readout_n_lt3_share": _column_on(readout_summary, "n_lt3_share", temporal),
    }
    zones = [_plastic_zone(entry, zone, columns, background, thresholds) for zone, entry in enumerate(d2_values)]
    return {
        "stage_variants": {
            "denoise_temporal": temporal.variant, "denoise_spatial": None if spatial_summary is None else spatial_summary.variant,
            "denoise_readout": None if readout_summary is None else readout_summary.variant,
        },
        "grid": [temporal.columns, temporal.rows], "extent": list(temporal.extent), "background_d2_median": background,
        "thresholds": {
            "d2_ratio": thresholds.denoise_plastic_d2_ratio, "rejected_share_max": thresholds.denoise_plastic_rejected_share_max,
            "y_cleaned_share_min": thresholds.denoise_plastic_y_cleaned_share_min,
        },
        "zones": zones,
        "flagged": {flag: [row["zone"] for row in zones if flag in row["flags"]] for flag in (FLAG_HIDDEN_BLENDING, FLAG_LUMA_CLEANING)},
        "notes": notes,
    }


def _comparable(temporal: ParsedSummary, other: ParsedSummary | None, stage: str, notes: list[str]) -> ParsedSummary | None:
    """Сводка другой стадии, если её можно сопоставить с временной: тот же выход (зоны — по номеру или пересчётом); иначе ``None``."""
    if other is None:
        return None
    if other.extent != temporal.extent:
        notes.append(
            f"выход сводки {stage} ({other.extent[0]}x{other.extent[1]}) не совпадает с временной ({temporal.extent[0]}x{temporal.extent[1]}): "
            "по зонам не сопоставляются"
        )
        return None
    coarsening = max(temporal.columns / other.columns, temporal.rows / other.rows)
    if not _same_zones(temporal, other) and coarsening > MAX_RESAMPLE_COARSENING:
        notes.append(
            f"сетка сводки {stage} {other.columns}x{other.rows} не совпадает с временной {temporal.columns}x{temporal.rows} и грубее её "
            f"больше чем в {MAX_RESAMPLE_COARSENING:g} раза на ось: пересчёт размазал бы значения по соседним зонам, по зонам не сопоставляются"
        )
        return None
    if not _same_zones(temporal, other):
        notes.append(
            f"сетка сводки {stage} {other.columns}x{other.rows} (группа {other.group[0]}x{other.group[1]}) не совпадает с временной "
            f"{temporal.columns}x{temporal.rows} (группа {temporal.group[0]}x{temporal.group[1]}): значения пересчитаны на зоны временной "
            "пропорционально площади перекрытия (приближённо)"
        )
    return other


def _column_on(summary: ParsedSummary | None, field_name: str, target: ParsedSummary) -> list[dict] | None:
    """Производное поле стадии на зонах временной: напрямую при одинаковых зонах, пересчётом при разных; нет сводки — ``None``."""
    if summary is None:
        return None
    return derived_zone_values(summary, field_name) if _same_zones(target, summary) else derived_zone_values_on_grid(summary, field_name, target)


def _value_at(column: list[dict] | None, zone: int) -> float | None:
    return None if column is None else column[zone]["value"]


def _plastic_zone(d2_entry: dict, zone: int, columns: dict[str, list[dict] | None], background: float | None, thresholds: Thresholds) -> dict:
    d2 = d2_entry["value"]
    rejected = _value_at(columns["rejected_share"], zone)
    unexplained = _value_at(columns["unexplained_share"], zone)
    refused = None if rejected is None or unexplained is None else rejected + unexplained
    y_cleaned = _value_at(columns["y_cleaned_share"], zone)
    ratio = None if d2 is None or background is None else d2 / background
    flags: list[str] = []
    if ratio is not None and refused is not None and ratio >= thresholds.denoise_plastic_d2_ratio and refused <= thresholds.denoise_plastic_rejected_share_max:
        flags.append(FLAG_HIDDEN_BLENDING)
    if y_cleaned is not None and y_cleaned >= thresholds.denoise_plastic_y_cleaned_share_min:
        flags.append(FLAG_LUMA_CLEANING)
    return {
        "zone": zone, "column": d2_entry["column"], "row": d2_entry["row"], "rect": d2_entry["rect"],
        "accepted_d2_mean": d2, "d2_ratio_to_background": ratio, "accepted_share": _value_at(columns["accepted_share"], zone),
        "refused_share": refused, "partial_share": _value_at(columns["partial_share"], zone), "y_cleaned_share": y_cleaned,
        "n_lt3_share": _value_at(columns["n_lt3_share"], zone), "readout_n_lt3_share": _value_at(columns["readout_n_lt3_share"], zone),
        "flags": flags,
    }


def render_plastic_lines(view: dict) -> list[str]:
    """Текст вида «пластик»: фон, таблица зон (только зоны с флагами и общая сводка), пояснения."""
    grid = view["grid"]
    limits = view["thresholds"]
    background = view["background_d2_median"]
    lines = [
        f"Пластик: сетка {grid[0]}x{grid[1]}, выход {view['extent'][0]}x{view['extent'][1]} ячеек; фоновый d2 (медиана по зонам) "
        f"{'н/д' if background is None else format_value(background)}; пороги: d2 ≥ {limits['d2_ratio']:g}× фона при отказах ≤ "
        f"{limits['rejected_share_max']:g} — скрытое подмешивание; чистка яркости ≥ {limits['y_cleaned_share_min']:g} — чистка Y",
    ]
    header = f"  {'зона':>6} {'d2':>9} {'к фону':>8} {'отказы':>8} {'частичн.':>8} {'чистка Y':>9} {'n<3':>8}  флаги"
    lines.append(header)
    for row in view["zones"]:
        label = _zone_label(row)
        refused, y_cleaned = row["refused_share"], row["y_cleaned_share"]
        n_lt3 = row["n_lt3_share"] if row["n_lt3_share"] is not None else row["readout_n_lt3_share"]
        lines.append(
            f"  {label:>6} {format_value(row['accepted_d2_mean']):>9} {_short(row['d2_ratio_to_background']):>8} {_short(refused):>8} "
            f"{_short(row['partial_share']):>8} {_short(y_cleaned):>9} {_short(n_lt3):>8}  {','.join(row['flags']) or '-'}"
        )
    for flag, zones in view["flagged"].items():
        names = ", ".join(_zone_label(view["zones"][zone]) for zone in zones)
        lines.append(f"  {flag}: зон {len(zones)}" + (f" ({names})" if names else ""))
    lines.extend(f"ВНИМАНИЕ: {note}" for note in view["notes"])
    return lines


def _short(value: float | None) -> str:
    return "-" if value is None else f"{value:.3f}"


def _zone_label(row: dict) -> str:
    return f"c{row['column']}r{row['row']}"
