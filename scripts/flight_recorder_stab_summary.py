"""Слой «Stabilization & Gyro» в команде ``summary``: включён ли слой и что он записал.

Счётчики: записи каждого вида слоя, сырых отсчётов гироскопа, выходные кадры по исходам, упоры, деградации по причинам,
экземпляры стабилизатора и режимы, потери полосы. Предыстория считается отдельно (как у остальных частей сводки).
"""

from __future__ import annotations

from flight_recorder_log import Journal, str_field
from flight_recorder_stab import STAB_KINDS, STAB_LAYER_NAME, StabIndex, child
from flight_recorder_stab_key import render_stream_key_lines, stream_key_summary


def _count(values: list[str | None]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for value in values:
        key = str(value) if value is not None else "?"
        counts[key] = counts.get(key, 0) + 1
    return dict(sorted(counts.items(), key=lambda item: (-item[1], item[0])))


def _in_window(record: dict, window: tuple[int, int | None]) -> bool:
    """Метка журнала ``t`` записи внутри окна записи ``[record_start, record_stop]`` (конец ``None`` — открыт)."""
    start, stop = window
    return record["t"] >= start and (stop is None or record["t"] <= stop)


def _legacy_counters(frames: list[dict], events: list[dict]) -> dict:
    """Счётчики, которые сверяются со старой диагностикой стабилизатора (раздел ``stabilizer`` отчёта ``video-budget``).

    ``grid_boundary_flag`` — ровно то, что считает прежний ``frames_at_bounds_limit`` (включает предел горизонта), а НЕ ``clamped``.
    """
    return {
        "output_frames": len(frames),
        "grid_boundary_flag_frames": sum(1 for frame in frames if frame.get("grid_boundary_flag") is True),
        "horizon_at_limit_frames": sum(1 for frame in frames if child(frame, "horizon").get("at_limit") is True),
        "clamped_frames": sum(1 for frame in frames if frame.get("clamped") is True),
        "grid_source": _count([str_field(frame, "grid_source") for frame in frames]),
        "degraded_events": _count([str_field(event, "cause") for event in events]),
    }


def stab_summary(journal: Journal) -> dict:
    """Раздел ``stabilization`` сводки: слой, счёт видов и событий слоя (всё содержимое журнала, с предысторией)."""
    index = StabIndex(journal)
    kinds = journal.kind_counts()
    window = index.recording_window()
    return {
        "layer_enabled": index.layer_enabled,
        "counts": {kind: kinds.get(kind, 0) for kind in STAB_KINDS},
        "gyro_samples_total": len(index.points),
        "instances": index.instances(),
        "modes": _count([str_field(frame, "mode") for frame in index.frames]),
        "outcomes": _count([str_field(frame, "outcome") for frame in index.frames]),
        "degraded_reasons": _count([str_field(frame, "reason") for frame in index.frames if frame.get("outcome") == "degraded"]),
        "clamped_frames": sum(1 for frame in index.frames if frame.get("clamped") is True),
        "horizon_at_limit_frames": sum(1 for frame in index.frames if child(frame, "horizon").get("at_limit") is True),
        "ingest": _count([str_field(entered, "ingest") for entered in index.inputs]),
        "push_coverage": _count([str_field(entered["push"], "coverage") for entered in index.inputs if isinstance(entered.get("push"), dict)]),
        "degraded_events": _count([str_field(event, "cause") for event in index.degraded_events]),
        "lane_records_lost": index.lane_records_lost,
        "unreadable_records": index.unreadable_records,
        "stream_keys": stream_key_summary(index.inputs, journal),
        "full_grid_header": journal.header.get("stab_full_grid"),
        "grid_boundary_flag_frames": sum(1 for frame in index.frames if frame.get("grid_boundary_flag") is True),
        "fallback_grid_frames": sum(1 for frame in index.frames if frame.get("grid_source") == "fallback_identity"),
        # Для сверки со старой диагностикой: за весь журнал (с предысторией) и за окно записи по меткам t между record_start и record_stop.
        "legacy_counters": {
            "whole_journal": _legacy_counters(index.frames, index.degraded_events),
            "recording_window": None if window is None else {
                "from_t": window[0], "to_t": window[1],
                **_legacy_counters([f for f in index.frames if _in_window(f, window)], [e for e in index.degraded_events if _in_window(e, window)]),
            },
        },
    }


def _format(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def render_stab_lines(section: dict) -> list[str]:
    """Строки сводки про слой; выключенный слой — одна строка."""
    if not section["layer_enabled"]:
        return [f"Слой Stabilization & Gyro: выключен (в header.layers нет {STAB_LAYER_NAME})"]
    counts = ", ".join(f"{kind}={count}" for kind, count in section["counts"].items())
    lines = [
        f"Слой Stabilization & Gyro: включён; {counts}; сырых отсчётов {section['gyro_samples_total']}; "
        f"полная сетка {'да' if section['full_grid_header'] else 'нет'}",
        f"  экземпляры {section['instances'] or 'нет'}, режимы {_format(section['modes'])}; выходы по исходам: {_format(section['outcomes'])}; "
        f"упоров {section['clamped_frames']}, сетка у границы (grid_boundary_flag) {section['grid_boundary_flag_frames']}, "
        f"запасная сетка {section['fallback_grid_frames']}, упор горизонта {section['horizon_at_limit_frames']}",
        f"  деградации по причинам: {_format(section['degraded_reasons'])}; события stabilization_degraded по причинам: {_format(section['degraded_events'])}; "
        f"подача: {_format(section['ingest'])}; покрытие гироскопом: {_format(section['push_coverage'])}",
        f"  потеряно записей полосы слоя: {section['lane_records_lost']}",
    ]
    lines.extend(render_stream_key_lines(section["stream_keys"]))
    lines.extend(_legacy_lines(section["legacy_counters"]))
    if section["unreadable_records"]:
        lines.append(f"  записей слоя без ключей или с битыми массивами: {section['unreadable_records']} (пропущены)")
    return lines


def _legacy_lines(counters: dict) -> list[str]:
    """Две строки для сверки с ``video-budget.stabilizer``: за окно записи и за весь журнал."""
    lines = []
    for label, part in (("за окно записи (record_start..record_stop)", counters["recording_window"]), ("за весь журнал", counters["whole_journal"])):
        if part is None:
            lines.append(f"  сверка со старой диагностикой {label}: окна записи в журнале нет (нет record_start)")
            continue
        lines.append(
            f"  сверка со старой диагностикой {label}: выходов {part['output_frames']}, grid_boundary_flag {part['grid_boundary_flag_frames']}, "
            f"horizon.at_limit {part['horizon_at_limit_frames']}, stabilization_degraded по причинам: {_format(part['degraded_events'])}"
        )
    return lines
