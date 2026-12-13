"""Команда ``white``: белое на отрезке записи — что применил рендер, куда идёт, чьё это белое и что говорила камера.

    white <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--per second|frame] [--json]

Отрезок и единицы — как у ``exposure``. Три источника, соединённые явно:

  * ``white_frame`` (рендер, на каждый кадр обработки) — применённое белое в mired и duv, цель, переход (идёт/доля),
    поколение указания движка и номер заявки источнику;
  * ``white_state`` (движок, при смене удерживаемого белого и повтор FR36) — происхождение (источник/рука/запасное),
    слежение (выкл/следит/держит замок/пауза), удерживаемое значение, переход, правило возобновления, причина записи;
  * ``white_hint`` (поток камеры) — оценка белого самой камерой: усиления каналов и нейтральная точка, ``КАК ЕСТЬ`` — температура
    из них не выдумывается (формулы камеры у журнала нет).

Соединение кадра с состоянием движка — по ПОКОЛЕНИЮ: берётся состояние с наибольшим поколением, не превосходящим поколение
кадра; среди состояний одного поколения — последнее не позже кадра по метке ``t`` (нет таких — первое по времени). Состояние без
поколения (указание ещё не публиковалось) к кадру не присоединяется. Смена происхождения без новой директивы (``origin_changed``)
несёт поколение последней публикации, поэтому тоже находится по этому правилу.

Слой выключен — отчёт говорит об этом и показывает только действия человека и события основы (``white_take_refused``).
"""

from __future__ import annotations

from bisect import bisect_right

from flight_recorder_config import Thresholds
from flight_recorder_denoise import frame_key, number_of, sub
from flight_recorder_exposure import (
    LAYER_OFF_NOTES,
    WHITE_ACTIONS,
    WHITE_LAYER_NAME,
    ThreeAIndex,
    mired_of_kelvin,
    tag,
)
from flight_recorder_exposure_report import PER_FRAME, counts, seconds_of, selected_frames
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_time import TimeSelection
from flight_recorder_timeline import Timeline


class StateJoin:
    """Присоединение ``white_state`` к кадру по поколению (правило — в докстринге модуля)."""

    def __init__(self, states: list[dict]) -> None:
        self._by_generation: dict[int, list[dict]] = {}
        for state in states:
            generation = int_field(state, "generation")
            if generation is not None:
                self._by_generation.setdefault(generation, []).append(state)  # states уже по возрастанию t
        self._generations = sorted(self._by_generation)

    def state_for(self, generation: int | None, frame_t: int) -> dict | None:
        if generation is None:
            return None
        position = bisect_right(self._generations, generation)
        if position == 0:
            return None
        candidates = self._by_generation[self._generations[position - 1]]
        before = [state for state in candidates if state["t"] <= frame_t]
        return before[-1] if before else candidates[0]


def state_for_frame(index: ThreeAIndex, frame: dict) -> dict | None:
    """Состояние движка, под которым рендер применил белое кадра ``frame`` (запись ``white_frame``); нет — ``None``."""
    return StateJoin(index.by_kind["white_state"]).state_for(int_field(frame, "directive_generation"), frame["t"])


def state_view(state: dict | None) -> dict:
    """Что из состояния движка показывается рядом с кадром."""
    if state is None:
        return {"origin": None, "source": None, "follow": None, "held_mired": None, "state_cause": None, "state_generation": None}
    held = sub(state, "held")
    origin = sub(held, "origin")
    follow = sub(state, "follow")
    return {
        "origin": str_field(origin, "kind"), "source": str_field(origin, "source"), "follow": str_field(follow, "kind"),
        "held_mired": mired_of_kelvin(number_of(held, "kelvin")), "state_cause": str_field(state, "cause"),
        "state_generation": int_field(state, "generation"),
    }


def white_row(index: ThreeAIndex, timeline: Timeline, camera: dict, join: StateJoin) -> dict:
    """Все числа белого одного кадра: применённое, цель, переход, состояние движка, оценка HAL."""
    key = frame_key(camera)
    frame = index.white_frames_by_key.get(key, {})
    hint = index.white_hints_by_key.get(key, {})
    applied, target = sub(frame, "applied"), sub(frame, "target")
    transition = sub(frame, "transition")
    row = {
        "seq": camera["seq"], "sensor_ns": camera["sensor_ns"], "file_time_s": seconds_of(timeline.file_time_us_of_frame(camera["sensor_ns"])),
        "has_record": bool(frame), "mired": number_of(applied, "mired"), "duv": number_of(applied, "duv"), "applied_xy": sub(frame, "applied_xy") or None,
        "applied_from": str_field(frame, "applied_from"), "target_mired": number_of(target, "mired"), "target_duv": number_of(target, "duv"),
        "transition": str_field(transition, "state"), "progress": number_of(transition, "progress"),
        "directive_generation": int_field(frame, "directive_generation"), "request": int_field(frame, "request"),
        "cold_start": tag(frame, "cold_start", "state") if frame else None,
        "color_gains": hint.get("color_gains"), "neutral_point": hint.get("neutral_point"), "has_hint": bool(hint),
    }
    row.update(state_view(join.state_for(row["directive_generation"], frame["t"]) if frame else None))
    return row


def _second_rows(rows: list[dict]) -> list[dict]:
    groups: dict[int | None, list[dict]] = {}
    for row in rows:
        groups.setdefault(None if row["file_time_s"] is None else int(row["file_time_s"]), []).append(row)
    result = []
    for second in sorted(key for key in groups if key is not None) + ([None] if None in groups else []):
        members = groups[second]
        mired = [row["mired"] for row in members if row["mired"] is not None]
        duv = [row["duv"] for row in members if row["duv"] is not None]
        generations = [row["directive_generation"] for row in members if row["directive_generation"] is not None]
        result.append(
            {
                "label": "без времени файла" if second is None else f"файл {second} с", "second": second, "frames": len(members),
                "records": sum(1 for row in members if row["has_record"]), "mired_min": min(mired, default=None), "mired_max": max(mired, default=None),
                "duv_min": min(duv, default=None), "duv_max": max(duv, default=None), "ramping_frames": sum(1 for row in members if row["transition"] == "ramping"),
                "origins": counts([row["origin"] for row in members if row["has_record"]]), "follow": counts([row["follow"] for row in members if row["has_record"]]),
                "generation_first": generations[0] if generations else None, "generation_last": generations[-1] if generations else None,
                "no_directive_frames": sum(1 for row in members if row["applied_from"] == "no_directive"),
                "hints": sum(1 for row in members if row["has_hint"]),
            }
        )
    return result


def _state_entry(index: ThreeAIndex, timeline: Timeline, state: dict) -> dict:
    nearest = index.nearest_camera_frame(state["t"])
    entry = {"journal_t": state["t"], "nearest_seq": None if nearest is None else nearest["seq"],
             "file_time_s": None if nearest is None else seconds_of(timeline.file_time_us_of_frame(nearest["sensor_ns"])), "cause": str_field(state, "cause"),
             "request": int_field(state, "request"), "resume_rule": str_field(state, "resume_rule"), "follow_speed_ms": int_field(state, "follow_speed_ms"),
             "transition": tag(state, "transition"), "kelvin": number_of(sub(state, "held"), "kelvin"), "duv": number_of(sub(state, "held"), "duv")}
    entry.update(state_view(state))
    return entry


def build_white_report(journal: Journal, timeline: Timeline, thresholds: Thresholds, selection: TimeSelection, per: str) -> dict:
    """Отчёт ``white`` словарём (из него делается и текст, и ``--json``)."""
    index = ThreeAIndex(journal)
    notes: list[str] = []
    warnings = list(journal.warnings)
    report: dict = {
        "file": str(journal.path), "layer_enabled": index.white_enabled, "selection": selection.describe(), "per": per, "frames": 0, "notes": notes,
        "warnings": warnings, "problems": [], "lane_records_lost": index.lane_records_lost, "origins": {}, "follow": {}, "states": [], "actions": [],
        "refusals": counts([str_field(event, "reason") for event in index.events.get("white_take_refused", [])]), "hint_frames": 0, "rows": [],
    }
    if not index.white_enabled:
        notes.append(LAYER_OFF_NOTES[WHITE_LAYER_NAME])
    if index.lane_records_lost:
        warnings.append(f"полоса three_a потеряла {index.lane_records_lost} записей: числа ниже могут быть неполными")
    cameras = selected_frames(index, timeline, selection)
    report["frames"] = len(cameras)
    if not cameras:
        report["problems"].append(f"в отрезке ({selection.describe()}) нет кадров камеры")
        return report
    join = StateJoin(index.by_kind["white_state"])
    rows = [white_row(index, timeline, camera, join) for camera in cameras]
    with_record = [row for row in rows if row["has_record"]]
    report["origins"] = counts([row["origin"] for row in with_record])
    report["follow"] = counts([row["follow"] for row in with_record])
    report["hint_frames"] = sum(1 for row in rows if row["has_hint"])
    first_t, last_t = min(camera["t"] for camera in cameras), max(camera["t"] for camera in cameras)
    report["states"] = [_state_entry(index, timeline, state) for state in index.by_kind["white_state"] if first_t <= state["t"] <= last_t]
    report["actions"] = [
        {"action": action.get("action"), "details": {key: value for key, value in action.items() if key not in ("k", "t", "action")},
         "nearest_seq": (nearest := index.nearest_camera_frame(action["t"])) and nearest["seq"],
         "file_time_s": nearest and seconds_of(timeline.file_time_us_of_frame(nearest["sensor_ns"]))}
        for action in index.actions if action.get("action") in WHITE_ACTIONS and first_t <= action["t"] <= last_t
    ]
    report["rows"] = rows if per == PER_FRAME else _second_rows(rows)
    return report
