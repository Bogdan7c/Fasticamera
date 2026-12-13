"""Команда ``focus``: фокус на отрезке записи — состояния автофокуса, движение линзы, дистанция, триггеры и их исходы.

    focus <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--per second|frame] [--json]

Источники: ``focus_frame`` (поток камеры, на каждый кадр: состояние AF, линза стоит/движется, дистанция в диоптриях, номер
триггера), ``focus_state`` (движок, при смене и повтор FR36: план и прогресс — ``scanning{request}``, ``settled{request,
outcome}``), события основы ``focus_failed`` (исход ``timed_out``/``trigger_not_delivered``) и действия человека (тап).

Триггер собирается по номеру запроса тапа (``request``): начало (``scanning``), исход (``settled``: focused / not_focused /
timed_out / trigger_not_delivered), длительность по меткам журнала, первый кадр с этим номером в ``focus_frame`` и событие
сбоя основы (оно есть и при выключенном слое — тогда в отчёте только оно). Слой выключен — отчёт говорит об этом.
"""

from __future__ import annotations

from flight_recorder_config import Thresholds
from flight_recorder_denoise import frame_key, number_of, sub
from flight_recorder_exposure import FOCUS_FAILED_EVENT, FOCUS_LAYER_NAME, LAYER_OFF_NOTES, NANOSECONDS_PER_MILLISECOND, ThreeAIndex, tag
from flight_recorder_exposure_report import PER_FRAME, counts, seconds_of, selected_frames
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_time import TimeSelection
from flight_recorder_timeline import Timeline


def focus_row(index: ThreeAIndex, timeline: Timeline, camera: dict) -> dict:
    """Состояние фокуса одного кадра."""
    frame = index.focus_frames_by_key.get(frame_key(camera), {})
    return {
        "seq": camera["seq"], "sensor_ns": camera["sensor_ns"], "file_time_s": seconds_of(timeline.file_time_us_of_frame(camera["sensor_ns"])),
        "has_record": bool(frame), "af_state": str_field(frame, "af_state"), "lens_state": str_field(frame, "lens_state"),
        "distance_diopters": number_of(frame, "focus_distance_diopters"), "trigger_request": int_field(frame, "trigger_request"),
    }


def collect_triggers(index: ThreeAIndex, timeline: Timeline) -> list[dict]:
    """Триггеры по номеру запроса: начало, исход, длительность, первый кадр с номером и событие сбоя основы."""
    triggers: dict[int, dict] = {}

    def entry(request: int) -> dict:
        return triggers.setdefault(request, {"request": request, "scanning_t": None, "settled_t": None, "outcome": None, "failed_event": None, "first_frame_seq": None})

    for state in index.by_kind["focus_state"]:
        progress = sub(state, "progress")
        request = int_field(progress, "request")
        if request is None or state.get("cause") != "changed":
            continue  # повтор состояния для нового файла журнала (FR36) — не новое событие тапа
        item = entry(request)
        if progress.get("kind") == "scanning" and item["scanning_t"] is None:
            item["scanning_t"] = state["t"]
        elif progress.get("kind") == "settled":
            item["settled_t"], item["outcome"] = state["t"], str_field(progress, "outcome")
    for frame in index.by_kind["focus_frame"]:
        request = int_field(frame, "trigger_request")
        if request is not None and entry(request)["first_frame_seq"] is None:
            triggers[request]["first_frame_seq"] = frame["seq"]
    for event in index.events.get(FOCUS_FAILED_EVENT, []):
        request = int_field(event, "request")
        if request is not None:
            entry(request)["failed_event"] = str_field(event, "outcome")
    result = []
    for request in sorted(triggers):
        item = triggers[request]
        start = item["scanning_t"] if item["scanning_t"] is not None else item["settled_t"]
        nearest = None if start is None else index.nearest_camera_frame(start)
        item["duration_ms"] = (
            None if item["scanning_t"] is None or item["settled_t"] is None else (item["settled_t"] - item["scanning_t"]) / NANOSECONDS_PER_MILLISECOND
        )
        item["file_time_s"] = None if nearest is None else seconds_of(timeline.file_time_us_of_frame(nearest["sensor_ns"]))
        item["nearest_seq"] = None if nearest is None else nearest["seq"]
        result.append(item)
    return result


def _second_rows(rows: list[dict]) -> list[dict]:
    groups: dict[int | None, list[dict]] = {}
    for row in rows:
        groups.setdefault(None if row["file_time_s"] is None else int(row["file_time_s"]), []).append(row)
    result = []
    for second in sorted(key for key in groups if key is not None) + ([None] if None in groups else []):
        members = groups[second]
        distances = [row["distance_diopters"] for row in members if row["distance_diopters"] is not None]
        result.append(
            {
                "label": "без времени файла" if second is None else f"файл {second} с", "second": second, "frames": len(members),
                "records": sum(1 for row in members if row["has_record"]), "af_state": counts([row["af_state"] for row in members if row["has_record"]]),
                "lens_moving_frames": sum(1 for row in members if row["lens_state"] == "moving"),
                "distance_min": min(distances, default=None), "distance_max": max(distances, default=None),
                "triggers": sorted({row["trigger_request"] for row in members if row["trigger_request"] is not None}),
            }
        )
    return result


def build_focus_report(journal: Journal, timeline: Timeline, thresholds: Thresholds, selection: TimeSelection, per: str) -> dict:
    """Отчёт ``focus`` словарём (из него делается и текст, и ``--json``)."""
    index = ThreeAIndex(journal)
    notes: list[str] = []
    warnings = list(journal.warnings)
    report: dict = {
        "file": str(journal.path), "layer_enabled": index.focus_enabled, "selection": selection.describe(), "per": per, "frames": 0, "notes": notes,
        "warnings": warnings, "problems": [], "lane_records_lost": index.lane_records_lost, "af_states": {}, "lens_states": {}, "plans": {},
        "triggers": [], "outcomes": {}, "taps": [], "rows": [],
    }
    if not index.focus_enabled:
        notes.append(LAYER_OFF_NOTES[FOCUS_LAYER_NAME])
    if index.lane_records_lost:
        warnings.append(f"полоса three_a потеряла {index.lane_records_lost} записей: числа ниже могут быть неполными")
    cameras = selected_frames(index, timeline, selection)
    report["frames"] = len(cameras)
    if not cameras:
        report["problems"].append(f"в отрезке ({selection.describe()}) нет кадров камеры")
        return report
    rows = [focus_row(index, timeline, camera) for camera in cameras]
    records = [row for row in rows if row["has_record"]]
    report["af_states"] = counts([row["af_state"] for row in records])
    report["lens_states"] = counts([row["lens_state"] for row in records])
    first_t, last_t = min(camera["t"] for camera in cameras), max(camera["t"] for camera in cameras)
    states = [state for state in index.by_kind["focus_state"] if first_t <= state["t"] <= last_t]
    report["plans"] = counts([tag(state, "plan") for state in states])
    triggers = [
        trigger for trigger in collect_triggers(index, timeline)
        if any(first_t <= moment <= last_t for moment in (trigger["scanning_t"], trigger["settled_t"]) if moment is not None)
        or (trigger["first_frame_seq"] is not None and cameras[0]["seq"] <= trigger["first_frame_seq"] <= cameras[-1]["seq"])
        or (trigger["failed_event"] is not None and trigger["scanning_t"] is None and trigger["settled_t"] is None)
    ]
    report["triggers"] = triggers
    report["outcomes"] = counts([trigger["outcome"] or trigger["failed_event"] for trigger in triggers])
    report["taps"] = [
        {"request": action.get("request"), "lock": action.get("lock"), "rect": action.get("rect"), "nearest_seq": (nearest := index.nearest_camera_frame(action["t"])) and nearest["seq"]}
        for action in index.actions if action.get("action") == "metering_point" and first_t <= action["t"] <= last_t
    ]
    report["rows"] = rows if per == PER_FRAME else _second_rows(rows)
    return report
