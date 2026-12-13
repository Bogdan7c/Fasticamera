"""Сводки шейдеров по зонам кадра (запись ``shader_summary``): разбор, прямоугольники зон, доли и средние.

Запись одной сводки несёт сетку зон (``grid`` = [колонки, строки]), размер выхода стадии (``extent``), размер
рабочей группы (``group``) и числа ``zones``: объект «имя поля → массив по зонам», зоны идут «строка за строкой».
Имя поля кодирует смысл числа:

  * ``<имя>_px`` / ``<имя>_cells`` — сколько точек (ячеек) попало в зону; доля = число / площадь зоны;
  * ``<имя>_q<N>_sum`` — сумма ``round(N × значение)`` по точкам зоны; среднее = сумма / (N × площадь зоны);
  * ``<имя>_min`` / ``<имя>_max`` — наименьшее / наибольшее значение по точкам зоны (стадия ``video_warp``):
    по зонам их НЕЛЬЗЯ складывать, итог кадра — наименьшее / наибольшее по зонам (``aggregate_over_zones``);
  * остальное — число как есть (без доли и среднего).

Площадь зоны считается в единицах выхода стадии (``extent`` и ``group`` заданы в тех же единицах).
Прямоугольник зоны вычисляется той же формулой, что и у механизма на телефоне: группы dispatch делятся между
колонками (строками) зон так, что колонка ``c`` из ``C`` забирает группы ``[ceil(c*G/C), ceil((c+1)*G/C))``, где
``G = ceil(extent/group)``; пиксели — группы × размер группы, обрезанные размером выхода.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from enum import StrEnum

from flight_recorder_log import int_field, str_field

_COUNT_FIELD = re.compile(r"^.+_(px|cells)$")
_Q_SUM_FIELD = re.compile(r"^.+_q(?P<scale>\d+)_sum$")
_MIN_FIELD = re.compile(r"^.+_min$")
_MAX_FIELD = re.compile(r"^.+_max$")
_Q_EXTREME_FIELD = re.compile(r"^.+_q(?P<scale>\d+)_(min|max)$")  # крайнее значение с фиксированной запятой: ``chroma_change_q64_max``


class FieldKind(StrEnum):
    """Что означает число поля, судя по его имени."""

    COUNT = "count"  # число точек/ячеек: считается доля
    Q_SUM = "q_sum"  # сумма квантованных значений: считается среднее
    MIN = "min"  # наименьшее по зоне: итог кадра — наименьшее по зонам, не сумма
    MAX = "max"  # наибольшее по зоне: итог кадра — наибольшее по зонам, не сумма
    RAW = "raw"  # имя не по соглашению: показывается число как есть


@dataclass(frozen=True)
class FieldMeaning:
    kind: FieldKind
    scale: int = 1  # N из ``_q<N>_sum``; для остальных видов 1


def classify_field(name: str) -> FieldMeaning:
    """Вид поля по имени (по соглашению имён сводок)."""
    q_sum = _Q_SUM_FIELD.match(name)
    if q_sum is not None and int(q_sum.group("scale")) > 0:
        return FieldMeaning(FieldKind.Q_SUM, int(q_sum.group("scale")))
    if _COUNT_FIELD.match(name):
        return FieldMeaning(FieldKind.COUNT)
    if _MIN_FIELD.match(name):
        return FieldMeaning(FieldKind.MIN)
    if _MAX_FIELD.match(name):
        return FieldMeaning(FieldKind.MAX)
    return FieldMeaning(FieldKind.RAW)


def extreme_scale(name: str) -> int | None:
    """N из ``<имя>_q<N>_min`` / ``_max`` (крайнее значение в фиксированной запятой 1/N); у других имён — ``None``."""
    match = _Q_EXTREME_FIELD.match(name)
    return int(match.group("scale")) if match is not None and int(match.group("scale")) > 0 else None


def aggregate_over_zones(name: str, values: list[int]) -> int:
    """Итог поля по набору зон (или кадров): ``_min`` — наименьшее, ``_max`` — наибольшее, иначе сумма. ЕДИНСТВЕННОЕ место вида итога."""
    kind = classify_field(name).kind
    if kind is FieldKind.MIN:
        return min(values)
    if kind is FieldKind.MAX:
        return max(values)
    return sum(values)


@dataclass(frozen=True)
class ZoneRect:
    """Прямоугольник зоны в единицах выхода стадии: ``[x0, x1) × [y0, y1)``."""

    x0: int
    x1: int
    y0: int
    y1: int

    @property
    def area(self) -> int:
        return max(0, self.x1 - self.x0) * max(0, self.y1 - self.y0)


@dataclass(frozen=True)
class ParsedSummary:
    """Разобранная запись ``shader_summary``: числа по полям и вся геометрия."""

    record: dict
    seq: int | None
    sensor_ns: int
    stage: str
    variant: str
    unit: str
    columns: int
    rows: int
    extent: tuple[int, int]
    group: tuple[int, int]
    fields: dict[str, list[int]]  # имя поля → числа по зонам (строка за строкой)

    @property
    def zone_count(self) -> int:
        return self.columns * self.rows

    @property
    def units(self) -> int:
        """Сколько единиц (точек или ячеек) во всём выходе стадии."""
        return self.extent[0] * self.extent[1]


def _ceil_div(numerator: int, denominator: int) -> int:
    return -(-numerator // denominator)


def axis_ranges(extent: int, group: int, zones: int) -> list[tuple[int, int]]:
    """Диапазоны ``[от, до)`` единиц по одной оси для каждой из ``zones`` зон (формула механизма, см. заголовок модуля)."""
    group_count = _ceil_div(extent, group)
    ranges = []
    for index in range(zones):
        first_group = _ceil_div(index * group_count, zones)
        last_group = _ceil_div((index + 1) * group_count, zones)
        ranges.append((min(first_group * group, extent), min(last_group * group, extent)))
    return ranges


def zone_rects(summary: ParsedSummary) -> list[ZoneRect]:
    """Прямоугольники всех зон в порядке «строка за строкой»."""
    columns = axis_ranges(summary.extent[0], summary.group[0], summary.columns)
    rows = axis_ranges(summary.extent[1], summary.group[1], summary.rows)
    return [ZoneRect(x0, x1, y0, y1) for (y0, y1) in rows for (x0, x1) in columns]


def parse_summary(record: dict) -> ParsedSummary | str:
    """Запись → ``ParsedSummary`` или текст причины, почему запись нечитаема (инструмент говорит о ней громко)."""
    sensor_ns = int_field(record, "sensor_ns")
    if sensor_ns is None:
        return "нет sensor_ns"
    grid = _int_pair(record.get("grid"))
    extent = _int_pair(record.get("extent"))
    group = _int_pair(record.get("group"))
    if grid is None or extent is None or group is None:
        return "grid/extent/group не пары целых"
    if min(grid) < 1 or min(extent) < 1 or min(group) < 1:
        return "grid/extent/group содержат нуль"
    zones = record.get("zones")
    if not isinstance(zones, dict) or not zones:
        return "нет zones"
    fields: dict[str, list[int]] = {}
    for name, values in zones.items():
        if not isinstance(values, list) or len(values) != grid[0] * grid[1] or not all(_is_int(v) for v in values):
            return f"поле {name!r}: ожидается {grid[0] * grid[1]} целых чисел"
        fields[name] = values
    return ParsedSummary(
        record=record,
        seq=int_field(record, "seq"),
        sensor_ns=sensor_ns,
        stage=str_field(record, "stage") or "?",
        variant=str_field(record, "variant") or "?",
        unit=str_field(record, "unit") or "?",
        columns=grid[0],
        rows=grid[1],
        extent=extent,
        group=group,
        fields=fields,
    )


def _is_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _int_pair(value: object) -> tuple[int, int] | None:
    if isinstance(value, list) and len(value) == 2 and all(_is_int(item) for item in value):
        return value[0], value[1]
    return None


def field_totals(summary: ParsedSummary) -> dict[str, int]:
    """Итог поля по всем зонам: сумма, а у ``_min``/``_max`` — наименьшее/наибольшее (целое)."""
    return {name: aggregate_over_zones(name, values) for name, values in summary.fields.items()}


# Суммы ``_q<N>_sum``, среднее которых считается НЕ на площадь выхода, а на число особых ячеек (средний d2 — на число принятых,
# средний вес — на число оценённых): общее правило «сумма / (N × площадь)» для них вводило бы в заблуждение. Их средние —
# производные поля шумодава (``flight_recorder_denoise_zones``); здесь они остаются просто суммами.
MEAN_NOT_OVER_AREA = frozenset({"accepted_d2_q64_sum", "weight_q1023_sum"})


def _normalized(name: str, total: int, units: int) -> tuple[FieldKind, float | None]:
    """Доля (для счётчиков) или среднее (для q-сумм) числа ``total`` на ``units`` единицах; ``None`` — не определено."""
    meaning = classify_field(name)
    if meaning.kind in (FieldKind.RAW, FieldKind.MIN, FieldKind.MAX) or units <= 0 or name in MEAN_NOT_OVER_AREA:  # у min/max доли и среднего нет
        return meaning.kind, None
    if meaning.kind is FieldKind.COUNT:
        return meaning.kind, total / units
    return meaning.kind, total / (meaning.scale * units)


def field_fractions(summary: ParsedSummary) -> dict[str, float]:
    """Доли ``*_px``/``*_cells`` по всему кадру: сумма / единицы выхода."""
    totals = field_totals(summary)
    return {
        name: value
        for name, total in totals.items()
        for kind, value in [_normalized(name, total, summary.units)]
        if kind is FieldKind.COUNT and value is not None
    }


def field_means(summary: ParsedSummary) -> dict[str, float]:
    """Средние ``*_q<N>_sum`` по всему кадру: сумма / (N × единицы выхода); у полей ``MEAN_NOT_OVER_AREA`` среднего нет (``_normalized``)."""
    totals = field_totals(summary)
    return {
        name: value
        for name, total in totals.items()
        for kind, value in [_normalized(name, total, summary.units)]
        if kind is FieldKind.Q_SUM and value is not None
    }


def zone_values(summary: ParsedSummary, field_name: str) -> list[dict]:
    """Значение поля по каждой зоне: прямоугольник, исходное число и доля/среднее (``None``, если не определено)."""
    rects = zone_rects(summary)
    rows = []
    for index, (rect, raw) in enumerate(zip(rects, summary.fields[field_name], strict=True)):
        kind, value = _normalized(field_name, raw, rect.area)
        rows.append(
            {
                "zone": index,
                "column": index % summary.columns,
                "row": index // summary.columns,
                "rect": [rect.x0, rect.y0, rect.x1, rect.y1],
                "raw": raw,
                "value": value,
                "value_kind": str(kind),
            }
        )
    return rows


QUARTERS_PER_PIXEL = 4  # поля ``*_q4_*`` стадии video_warp — четверти пикселя СЕНСОРА


def warp_digest(summary: ParsedSummary) -> dict | None:
    """Итоги варпа кадра в пикселях сенсора (стадия ``video_warp``): запас до края, вылет, сдвиг от «неподвижной камеры»; иначе ``None``."""
    totals = field_totals(summary)
    needed = ("edge_margin_q4_min", "edge_overrun_q4_max", "still_shift_q4_max", "still_shift_q4_sum")
    if summary.stage != "video_warp" or not all(name in totals for name in needed) or summary.units <= 0:
        return None
    return {
        "edge_margin_px_min": totals["edge_margin_q4_min"] / QUARTERS_PER_PIXEL,
        "edge_overrun_px_max": totals["edge_overrun_q4_max"] / QUARTERS_PER_PIXEL,
        "still_shift_px_max": totals["still_shift_q4_max"] / QUARTERS_PER_PIXEL,
        "still_shift_px_mean": totals["still_shift_q4_sum"] / (QUARTERS_PER_PIXEL * summary.units),
    }


def digest(summary: ParsedSummary) -> dict:
    """Короткое описание сводки для ``at``: геометрия, суммы, доли и средние (без массивов по зонам)."""
    return {
        "stage": summary.stage,
        "variant": summary.variant,
        "unit": summary.unit,
        "grid": [summary.columns, summary.rows],
        "extent": list(summary.extent),
        "group": list(summary.group),
        "totals": field_totals(summary),
        "aggregates": {name: classify_field(name).kind.value for name in summary.fields if classify_field(name).kind in (FieldKind.MIN, FieldKind.MAX)},
        # Крайние значения в единицах поля (``chroma_change_q64_max`` = 126 — это 1,97 σ, а не 126 σ): целое число без масштаба читалось бы неверно.
        # У стадии ``video_warp`` свои единицы (четверти пикселя) и своя строка ``warp`` в пикселях сенсора: её поля здесь не дублируются.
        "extreme_values": {
            name: aggregate_over_zones(name, values) / scale
            for name, values in summary.fields.items()
            if summary.stage != "video_warp" and (scale := extreme_scale(name)) is not None
        },
        "warp": warp_digest(summary),
        "fractions": field_fractions(summary),
        "means": field_means(summary),
    }
