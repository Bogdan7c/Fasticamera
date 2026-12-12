"""Слой «Speed & Encoder» и питание в команде ``summary``: включён ли слой, что записано, режим подсказки, нагрев и батарея."""

from __future__ import annotations

from flight_recorder_log import Journal
from flight_recorder_power import performance_hint_mode, power_at_start, power_range, render_power_at_start, render_power_lines
from flight_recorder_speed import SPEED_KINDS, SPEED_LAYER_NAME


def speed_power_summary(journal: Journal) -> dict:
    """Раздел ``speed_encoder`` сводки: слой, счёт его видов, подсказка системе и питание за запись (без предыстории)."""
    layers = journal.header.get("layers")
    counts = journal.kind_counts()
    hints = [r for r in journal.records if r.get("k") == "performance_hint"]
    samples = [r for r in journal.records if r.get("k") == "power_sample" and not journal.is_prehistory(r)]
    return {
        "layer_enabled": isinstance(layers, list) and SPEED_LAYER_NAME in layers,
        "counts": {kind: counts.get(kind, 0) for kind in SPEED_KINDS},
        "performance_hint": {
            "mode": performance_hint_mode(journal.header),
            "records": len(hints),
            "failed": sum(1 for hint in hints if hint.get("report") == "failed" or hint.get("target_update") == "failed"),
        },
        "power_at_start": power_at_start(journal.header),
        "power": power_range(samples),
    }


def render_speed_power_lines(section: dict) -> list[str]:
    """Строки сводки: слой, подсказка, зарядка на старте, нагрев и батарея."""
    counts = ", ".join(f"{kind}={count}" for kind, count in section["counts"].items())
    hint = section["performance_hint"]
    mode = hint["mode"] or "н/д (в заголовке нет performance_hint)"
    lines = [
        f"Слой Speed & Encoder: {'включён' if section['layer_enabled'] else 'выключен (в header.layers нет speed_encoder)'}; {counts}",
        f"Подсказка системе: режим {mode}; записей {hint['records']}, неудачных {hint['failed']}",
        render_power_at_start(section["power_at_start"]),
    ]
    lines.extend(render_power_lines(section["power"]))
    return lines
