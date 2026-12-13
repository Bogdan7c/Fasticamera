"""Слой «Stabilization & Gyro» в команде ``at``: что известно про стабилизацию кадра, пакет которого стоит на этом времени файла.

Раздел ``records.stabilization`` результата ``at``:

    stab_frame   решение стабилизатора по ЭТОМУ выходному кадру (поправка, автозум, упор, look-ahead, горизонт);
    stab_input   когда этот же кадр (тот же ``frame_id``, иначе тот же ``seq``) был подан стабилизатору и что видел гироскоп;
    gyro         сырые отсчёты из окна подачи (``push.window_from_ns .. window_to_ns``), первые ``stab_at_gyro_rows``;
    events       события ``stabilization_degraded`` этого кадра; controls — операции ``stab_control`` перед его подачей.

Выходной кадр отстаёт от входного на глубину look-ahead, поэтому подача стоит в файле журнала раньше: ``input_lead_ms``
— на сколько раньше (по меткам журнала). Слой выключен — раздел говорит об этом и больше ничего не выдумывает.
"""

from __future__ import annotations

import math

from flight_recorder_config import Thresholds
from flight_recorder_stab import STAB_LAYER_NAME, StabIndex, child, number_field, number_list, to_degrees
from flight_recorder_log import int_field
from flight_recorder_timeline import FrameRecords


def _degrees_triplet(record: dict, name: str) -> list[float | None] | None:
    vector = number_list(record, name, 3)
    return None if vector is None else [math.degrees(value) for value in vector]


def stab_section_of_frame(index: StabIndex, frame: FrameRecords, thresholds: Thresholds) -> dict:
    """Раздел ``stabilization`` результата ``at`` для кадра ``frame`` (``Timeline.frame``)."""
    section: dict = {"layer_enabled": index.layer_enabled, "outputs": [], "inputs_without_output": [], "events": [], "gyro_rows_limit": thresholds.stab_at_gyro_rows}
    if not index.layer_enabled:
        return section
    outputs = index.frames_by_sensor_ns.get(frame.sensor_ns, [])
    paired_inputs: list[dict] = []
    for output in outputs:
        entered = index.inputs_by_key.get((output["instance"], output["frame_id"]))
        if entered is None:  # ключ не сошёлся: ищем подачу по тому же seq (в разделе это видно как «по seq»)
            entered = next(iter(index.inputs_by_seq.get(output["seq"], [])), None)
        if entered is not None:
            paired_inputs.append(entered)
        section["outputs"].append(_output_entry(index, output, entered, thresholds.stab_at_gyro_rows))
    if frame.seq is not None:  # подача кадра без выхода (деградация, потеря в look-ahead) тоже видна
        for entered in index.inputs_by_seq.get(frame.seq, []):
            if not any(entered is paired for paired in paired_inputs):
                section["inputs_without_output"].append(_input_entry(index, entered, None, thresholds.stab_at_gyro_rows))
    section["events"] = [
        event for event in index.degraded_events
        if (frame.seq is not None and int_field(event, "seq") == frame.seq) or int_field(event, "sensor_ns") == frame.sensor_ns
    ]
    return section


def _output_entry(index: StabIndex, output: dict, entered: dict | None, rows_limit: int) -> dict:
    horizon = child(output, "horizon")
    return {
        "frame": output,
        "correction_deg": _degrees_triplet(output, "correction"),
        "limiter_deg": _degrees_triplet(output, "limiter"),
        "applied_roll_deg": to_degrees(number_field(horizon, "applied_roll_rad")),
        "input": None if entered is None else _input_entry(index, entered, output, rows_limit),
        "config": _config_entry(index, output["instance"]),
    }


def _input_entry(index: StabIndex, entered: dict, output: dict | None, rows_limit: int) -> dict:
    push = child(entered, "push")
    window_from, window_to = int_field(push, "window_from_ns"), int_field(push, "window_to_ns")
    points = [] if window_from is None or window_to is None or window_to <= 0 else index.points_between(window_from, window_to)
    controls = [c for c in index.controls if c["instance"] == entered["instance"] and c["before_frame_id"] == entered["frame_id"]]
    lead_ns = None if output is None else output["t"] - entered["t"]
    return {
        "record": entered,
        "input_lead_ms": None if lead_ns is None else lead_ns / 1e6,
        "gyro": {
            "window_ns": [window_from, window_to],
            "samples_in_journal": len(points),
            "rows": [{"ts": p.ts, "x": p.x, "y": p.y, "z": p.z} for p in points[:rows_limit]],
            "hidden_rows": max(0, len(points) - rows_limit),
        },
        "controls": controls,
    }


def _config_entry(index: StabIndex, instance: int) -> dict:
    return {"instance": instance, "mode": index.config_value(instance, "mode"), "look_ahead_frames": index.look_ahead_frames_of(instance)}


# ---- текст ----


def _fmt(value: float | None, digits: int = 3) -> str:
    return "н/д" if value is None else f"{value:.{digits}f}"


def _triplet(values: list[float | None] | None) -> str:
    return "н/д (нечисло)" if values is None else "[" + ", ".join(_fmt(value) for value in values) + "]"


def render_stab_lines(section: dict | None) -> list[str]:
    """Строки раздела ``stabilization`` для текста ``at``; ``None`` (старый результат) — пусто."""
    if section is None:
        return []
    if not section["layer_enabled"]:
        return [f"  Stabilization & Gyro: слой {STAB_LAYER_NAME} выключен на этой записи (header.layers)"]
    lines: list[str] = []
    for entry in section["outputs"]:
        lines.extend(_output_lines(entry))
    if not section["outputs"]:
        lines.append("  stab_frame: выхода стабилизатора для этого кадра в журнале нет")
    for entry in section["inputs_without_output"]:
        lines.append("  stab_input без выхода (по seq кадра):")
        lines.extend(_input_lines(entry))
    for event in section["events"]:
        lines.append(f"  stabilization_degraded: причина {event.get('cause')} (seq={event.get('seq', '-')} sensor_ns={event.get('sensor_ns', '-')})")
    return lines


def _output_lines(entry: dict) -> list[str]:
    frame = entry["frame"]
    look, horizon = child(frame, "look_ahead"), child(frame, "horizon")
    degraded = f", причина {frame.get('reason')}" if frame.get("reason") else ""
    lines = [
        f"  stab_frame: экземпляр {frame['instance']} режим {frame.get('mode')} исход {frame.get('outcome')}{degraded}; поправка° {_triplet(entry['correction_deg'])}; "
        f"автозум {_fmt(number_field(frame, 'auto_zoom'))} кроп {_fmt(number_field(frame, 'crop_scale'))}; упор {frame.get('clamped')} запас до края {_fmt(number_field(frame, 'edge_margin_px'), 1)} px; "
        f"ограничитель° {_triplet(entry['limiter_deg'])}",
        f"    look-ahead: кадров {look.get('future_frames')}, будущее {_fmt((int_field(look, 'future_span_ns') or 0) / 1e6, 1)} мс, сужение {_fmt(number_field(look, 'narrowing'), 2)}; "
        f"горизонт {horizon.get('behavior')}/{horizon.get('reference')}: наклон камеры {_fmt(to_degrees(number_field(horizon, 'camera_roll_rad')))}°, "
        f"применённый крен {_fmt(entry['applied_roll_deg'])}°, упор {horizon.get('at_limit')}; скорость {_fmt(to_degrees(number_field(frame, 'angular_speed_rad_s')), 2)} °/с",
    ]
    if entry["input"] is not None:
        lines.extend(_input_lines(entry["input"]))
    else:
        lines.append("  stab_input: подачи этого кадра в журнале нет")
    return lines


def _input_lines(entry: dict) -> list[str]:
    record = entry["record"]
    push, gyro = child(record, "push"), entry["gyro"]
    lead = entry["input_lead_ms"]
    if not push:  # кадр не дошёл до стабилизатора (no_geometry / bad_timing): гироскоп он не смотрел
        return [f"  stab_input: ingest={record.get('ingest')} — кадр стабилизатору не подан, отчёта о подаче (push) нет"]
    lines = [
        f"  stab_input: подан {'' if lead is None else f'за {lead:.1f} мс до выхода, '}ingest={record.get('ingest')}; гироскоп coverage={push.get('coverage')}, "
        f"отсчётов в окне {push.get('samples')}, наибольший промежуток {_fmt((int_field(push, 'max_spacing_ns') or 0) / 1e6, 1)} мс, "
        f"последний отданный отсчёт (gyro_hwm_ns) {record.get('gyro_hwm_ns', 'н/д')}; гравитация {push.get('gravity_gate')}",
    ]
    lines.extend(f"    операция stab_control перед подачей: {control.get('op')} {control.get('orientation', '')}".rstrip() for control in entry["controls"])
    if gyro["window_ns"][0] is not None:
        lines.append(f"    сырые отсчёты в окне подачи ({gyro['window_ns'][0]}..{gyro['window_ns'][1]}): в журнале {gyro['samples_in_journal']}")
        lines.extend(f"      ts={row['ts']} x={_fmt(row['x'], 4)} y={_fmt(row['y'], 4)} z={_fmt(row['z'], 4)}" for row in gyro["rows"])
        if gyro["hidden_rows"]:
            lines.append(f"      ... ещё {gyro['hidden_rows']} (--json — те же первые строки; порог stab_at_gyro_rows)")
    return lines
