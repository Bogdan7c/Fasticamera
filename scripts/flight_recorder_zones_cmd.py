"""Команда ``zones``: сетка зон одного поля сводки шейдера для кадра или ряд по секундам файла.

    zones <журнал> --stage S --field F (--file-time СЕК | --seq N) [--variant V] [--json]
    zones <журнал> --stage S --field F --series [--variant V] [--json]
    zones <журнал> --view plastic (--file-time СЕК | --seq N) [--variant V] [--json]

``--field`` может быть и производным полем сводок шумодава (``accepted_d2_mean``, ``y_cleaned_share``…, см.
``flight_recorder_denoise_zones``); ``--view plastic`` — вид «пластик»: по зонам средний d2 принятых ячеек относительно
фона и доля чистки яркости с флагами «скрытое подмешивание» и «чистка Y». Это отдельный ВИД, а не поле: он сводит три
стадии шумодава одним кадром, поэтому ``--stage``/``--field`` для него не нужны.

Кадр выбирается временем в файле (цепочка пакет → подача → кадр, как у ``at``) или номером ``seq``. ``--series``
складывает поле по всем кадрам каждой секунды файла: так видно «на 1:05 пересвет подскочил».
"""

from __future__ import annotations

from dataclasses import dataclass

from flight_recorder_at import locate_frame
from flight_recorder_config import Thresholds
from flight_recorder_denoise import DenoiseIndex
from flight_recorder_denoise_zones import (
    DERIVED_FIELDS,
    DerivedViewProblem,
    build_plastic_view,
    derived_zone_values,
    frame_counts,
    is_derived_field,
    render_derived_table,
    render_plastic_lines,
)
from flight_recorder_log import Journal
from flight_recorder_timeline import Timeline
from flight_recorder_zones import MEAN_NOT_OVER_AREA, FieldKind, ParsedSummary, aggregate_over_zones, classify_field, parse_summary, zone_values
from flight_recorder_zones_render import format_value, render_zone_table

MICROSECONDS_PER_SECOND = 1_000_000


class ZonesProblem(Exception):
    """Запрос не выполнить: нет кадра, стадии, поля или выбор неоднозначен (код выхода 1, текст — человеку)."""


@dataclass(frozen=True)
class ZonesQuery:
    stage: str
    field: str
    variant: str | None = None


def _summaries_of_stage(records: list[dict], query: ZonesQuery) -> tuple[list[ParsedSummary], list[str]]:
    """Разобранные сводки нужной стадии (и варианта) и предупреждения о нечитаемых."""
    parsed, warnings = [], []
    for record in records:
        if record.get("stage") != query.stage:
            continue
        if query.variant is not None and record.get("variant") != query.variant:
            continue
        result = parse_summary(record)
        if isinstance(result, str):
            warnings.append(f"сводка seq={record.get('seq')} стадии {query.stage} не разобрана: {result}")
        else:
            parsed.append(result)
    return parsed, warnings


def _frame_sensor_ns(journal: Journal, timeline: Timeline, thresholds: Thresholds, file_time_s: float | None, seq: int | None) -> int:
    if seq is not None:
        sensor_ns = timeline.seq_to_sensor_ns.get(seq)
        if sensor_ns is None:
            raise ZonesProblem(f"в журнале нет кадра камеры seq={seq}")
        return sensor_ns
    assert file_time_s is not None
    located = locate_frame(journal, timeline, thresholds, file_time_s, window_ms=0.0)
    if located["frame"] is None:
        raise ZonesProblem("; ".join(located["problems"]) or "кадр на этом времени не найден")
    return located["frame"]["sensor_ns"]


def zones_of_frame(journal: Journal, timeline: Timeline, thresholds: Thresholds, query: ZonesQuery, *, file_time_s: float | None, seq: int | None) -> dict:
    """Результат для одного кадра: описание, таблица зон и значения по зонам."""
    sensor_ns = _frame_sensor_ns(journal, timeline, thresholds, file_time_s, seq)
    frame = timeline.frame(sensor_ns)
    records = [] if frame is None else frame.shader_summaries
    stages = sorted({str(record.get("stage")) for record in records})
    parsed, warnings = _summaries_of_stage(records, query)
    if not parsed:
        have = ", ".join(stages) or "ни одной"
        raise ZonesProblem(f"у кадра sensor_ns={sensor_ns} нет сводки стадии {query.stage!r} (есть: {have})")
    if len(parsed) > 1:
        variants = ", ".join(f"{summary.variant}" for summary in parsed)
        raise ZonesProblem(f"у кадра несколько сводок стадии {query.stage!r} (варианты: {variants}); укажите --variant")
    summary = parsed[0]
    derived = is_derived_field(query.stage, query.field)
    if not derived and query.field not in summary.fields:
        raise ZonesProblem(f"в сводке {query.stage!r} нет поля {query.field!r} (есть: {', '.join(summary.fields)})")
    return {
        "seq": summary.seq,
        "sensor_ns": sensor_ns,
        "file_time_us": timeline.file_time_us_of_frame(sensor_ns),
        "stage": summary.stage,
        "variant": summary.variant,
        "field": query.field,
        "grid": [summary.columns, summary.rows],
        "extent": list(summary.extent),
        "group": list(summary.group),
        "zones": derived_zone_values(summary, query.field) if derived else zone_values(summary, query.field),
        "table": render_derived_table(summary, query.field) if derived else render_zone_table(summary, query.field),
        "warnings": warnings,
    }


def plastic_of_frame(
    journal: Journal, timeline: Timeline, thresholds: Thresholds, *, file_time_s: float | None, seq: int | None, variant: str | None
) -> dict:
    """Вид «пластик» одного кадра (``zones --view plastic``): кадр выбирается так же, как у остальных видов ``zones``."""
    sensor_ns = _frame_sensor_ns(journal, timeline, thresholds, file_time_s, seq)
    try:
        view = build_plastic_view(DenoiseIndex(journal), sensor_ns, thresholds, variant)
    except DerivedViewProblem as error:
        raise ZonesProblem(str(error)) from error
    frame = timeline.frame(sensor_ns)
    return {
        "seq": None if frame is None else frame.seq, "sensor_ns": sensor_ns, "file_time_us": timeline.file_time_us_of_frame(sensor_ns),
        "view": "plastic", **view,
    }


def render_plastic_text(result: dict) -> str:
    file_part = "" if result["file_time_us"] is None else f", время в файле {result['file_time_us'] / MICROSECONDS_PER_SECOND:.3f} с"
    return "\n".join([f"Кадр seq={result['seq']} sensor_ns={result['sensor_ns']}{file_part}", *render_plastic_lines(result)])


def render_frame_text(result: dict) -> str:
    file_part = "" if result["file_time_us"] is None else f", время в файле {result['file_time_us'] / MICROSECONDS_PER_SECOND:.3f} с"
    header = f"Кадр seq={result['seq']} sensor_ns={result['sensor_ns']}{file_part}"
    return "\n".join([header, *result["table"], *(f"ВНИМАНИЕ: {warning}" for warning in result["warnings"])])


def series_by_second(journal: Journal, timeline: Timeline, query: ZonesQuery) -> dict:
    """Итог поля по секундам файла (сумма; у ``_min``/``_max`` — наименьшее/наибольшее по кадрам секунды): сводка идёт в секунду её кадра."""
    meaning = classify_field(query.field)
    seconds: dict[int, dict] = {}
    without_file_time = 0
    missing_field = 0
    records = [record for record in journal.records if record.get("k") == "shader_summary"]
    parsed, warnings = _summaries_of_stage(records, query)
    for summary in parsed:
        if query.field not in summary.fields:
            missing_field += 1
            continue
        file_time_us = timeline.file_time_us_of_frame(summary.sensor_ns)
        if file_time_us is None:
            without_file_time += 1
            continue
        bucket = seconds.setdefault(file_time_us // MICROSECONDS_PER_SECOND, {"summaries": 0, "totals": [], "units": 0})
        bucket["summaries"] += 1
        bucket["totals"].append(aggregate_over_zones(query.field, summary.fields[query.field]))  # итог кадра по зонам
        bucket["units"] += summary.units
    rows = []
    for second in sorted(seconds):
        bucket = {"summaries": seconds[second]["summaries"], "units": seconds[second]["units"],
                  "total": aggregate_over_zones(query.field, seconds[second]["totals"])}  # итог секунды по кадрам: тот же вид (сумма/min/max)
        value: float | None = None
        if meaning.kind is FieldKind.COUNT and bucket["units"] > 0:
            value = bucket["total"] / bucket["units"]
        elif meaning.kind is FieldKind.Q_SUM and bucket["units"] > 0 and query.field not in MEAN_NOT_OVER_AREA:
            value = bucket["total"] / (meaning.scale * bucket["units"])
        rows.append({"second": second, **bucket, "value": value})
    if missing_field:
        warnings.append(f"в {missing_field} сводках стадии {query.stage!r} нет поля {query.field!r}")
    if not parsed:
        warnings.append(f"в журнале нет сводок стадии {query.stage!r}")
    return {
        "stage": query.stage,
        "field": query.field,
        "value_kind": str(meaning.kind),
        "seconds": rows,
        "without_file_time": without_file_time,
        "warnings": warnings,
    }


def derived_series_by_second(journal: Journal, timeline: Timeline, query: ZonesQuery) -> dict:
    """Ряд производного поля по секундам файла: сырые числа кадров секунды складываются, потом применяется формула поля.

    Отношение секунды — это отношение СУММ (средний d2 секунды = сумма d2 / (64 × принятые ячейки секунды)), а не среднее
    средних кадров: кадр с малым числом принятых ячеек не весит столько же, сколько кадр с полным.
    """
    function, _ = DERIVED_FIELDS[query.stage][query.field]
    records = [record for record in journal.records if record.get("k") == "shader_summary"]
    parsed, warnings = _summaries_of_stage(records, query)
    seconds: dict[int, dict] = {}
    without_file_time = 0
    for summary in parsed:
        file_time_us = timeline.file_time_us_of_frame(summary.sensor_ns)
        if file_time_us is None:
            without_file_time += 1
            continue
        bucket = seconds.setdefault(file_time_us // MICROSECONDS_PER_SECOND, {"summaries": 0, "counts": {}, "units": 0})
        bucket["summaries"] += 1
        bucket["units"] += summary.units
        for name, total in frame_counts(summary).items():
            bucket["counts"][name] = bucket["counts"].get(name, 0) + total
    rows = [
        {"second": second, "summaries": bucket["summaries"], "units": bucket["units"], "total": None, "value": function(bucket["counts"], bucket["units"])}
        for second, bucket in sorted(seconds.items())
    ]
    if not parsed:
        warnings.append(f"в журнале нет сводок стадии {query.stage!r}")
    return {"stage": query.stage, "field": query.field, "value_kind": "derived", "seconds": rows, "without_file_time": without_file_time, "warnings": warnings}


def render_series_text(result: dict) -> str:
    if result["value_kind"] == "derived":
        lines = [f"Стадия {result['stage']}, производное поле {result['field']} по секундам файла (отношение сумм кадров секунды):"]
        lines.extend(f"файл {row['second']} с: сводок {row['summaries']} значение={format_value(row['value'])}" for row in result["seconds"])
        if not result["seconds"]:
            lines.append("нет ни одной сводки со временем в файле")
        if result["without_file_time"]:
            lines.append(f"без времени в файле (предыстория, потерянные или не вошедшие в видео кадры): {result['without_file_time']}")
        lines.extend(f"ВНИМАНИЕ: {warning}" for warning in result["warnings"])
        return "\n".join(lines)
    kind = {FieldKind.COUNT: "доля", FieldKind.Q_SUM: "среднее"}.get(FieldKind(result["value_kind"]))
    lines = [f"Стадия {result['stage']}, поле {result['field']} по секундам файла:"]
    for row in result["seconds"]:
        value_part = "" if kind is None or row["value"] is None else f" {kind}={format_value(row['value'])}"
        label = {FieldKind.MIN: "наименьшее", FieldKind.MAX: "наибольшее"}.get(FieldKind(result["value_kind"]), "сумма")
        lines.append(f"файл {row['second']} с: сводок {row['summaries']} {label}={row['total']}{value_part}")
    if not result["seconds"]:
        lines.append("нет ни одной сводки со временем в файле")
    if result["without_file_time"]:
        lines.append(f"без времени в файле (предыстория, потерянные или не вошедшие в видео кадры): {result['without_file_time']}")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in result["warnings"])
    return "\n".join(lines)
