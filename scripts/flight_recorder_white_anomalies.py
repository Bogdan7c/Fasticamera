"""Аномалии слоя «White Balance» (сессия 05, E7): пороги из ``flight_recorder_thresholds.toml``.

    white_color_jump   применённое белое между соседними кадрами сменилось больше ``white_jump_mired`` mired или ``white_jump_duv``
                       БЕЗ плавного перехода; подряд идущие скачки (до ``exposure_jump_cluster_gap_frames`` кадров друг от друга) —
                       одна находка. Причина (новое указание движка, действие человека рядом) называется в тексте, находка остаётся.

Не судятся пары, где у одного из кадров нет применённого белого (запасное D65 без указания движка), идёт плавный переход
(``transition: ramping``), кадр скрыт холодным стартом (``cold_start: hide``) — там цвет меняется по замыслу. Слой выключен —
проверка молча пропускается.
"""

from __future__ import annotations

from flight_recorder_config import Thresholds
from flight_recorder_denoise import number_of, sub
from flight_recorder_exposure import CONTEXT_ACTIONS, WHITE_ACTIONS, ThreeAIndex, tag
from flight_recorder_log import int_field, str_field
from flight_recorder_speed_anomalies import AnomalySink
from flight_recorder_white import StateJoin, state_view


def _judgeable(frame: dict) -> bool:
    """Кадр можно сравнивать по цвету: белое применено из указания, перехода нет, кадр не скрыт."""
    return (
        number_of(sub(frame, "applied"), "mired") is not None
        and str_field(frame, "applied_from") == "directive"
        and tag(frame, "transition", "state") == "none"
        and tag(frame, "cold_start", "state") != "hide"
    )


def find_white_anomalies(index: ThreeAIndex, thresholds: Thresholds, sink: AnomalySink) -> None:
    if not index.white_enabled:
        return
    frames = index.by_kind["white_frame"]
    jumps: list[int] = []
    for position in range(1, len(frames)):
        before, after = frames[position - 1], frames[position]
        if after["seq"] - before["seq"] != 1 or not (_judgeable(before) and _judgeable(after)):
            continue
        d_mired = abs(after["applied"]["mired"] - before["applied"]["mired"])
        d_duv = abs((number_of(after["applied"], "duv") or 0.0) - (number_of(before["applied"], "duv") or 0.0))
        if d_mired > thresholds.white_jump_mired or d_duv > thresholds.white_jump_duv:
            jumps.append(position)
    clusters: list[list[int]] = []
    for position in jumps:
        if clusters and frames[position]["seq"] - frames[clusters[-1][-1]]["seq"] <= thresholds.exposure_jump_cluster_gap_frames:
            clusters[-1].append(position)
        else:
            clusters.append([position])
    join = StateJoin(index.by_kind["white_state"])
    for cluster in clusters:
        before, after = frames[cluster[0] - 1], frames[cluster[-1]]
        d_mired = after["applied"]["mired"] - before["applied"]["mired"]
        d_duv = (number_of(after["applied"], "duv") or 0.0) - (number_of(before["applied"], "duv") or 0.0)
        sink.add(
            "white_color_jump", frames[cluster[0]],
            f"применённое белое {d_mired:+.1f} mired и {d_duv:+.4f} duv за кадры seq {before['seq']}..{after['seq']} без плавного перехода "
            f"(шагов выше порога {len(cluster)}; порог {thresholds.white_jump_mired:g} mired / {thresholds.white_jump_duv:g} duv); причина: {_cause(index, thresholds, join, before, after)}",
        )


def _cause(index: ThreeAIndex, thresholds: Thresholds, join: StateJoin, before: dict, after: dict) -> str:
    causes = []
    generation_before, generation_after = int_field(before, "directive_generation"), int_field(after, "directive_generation")
    if generation_before != generation_after:
        view = state_view(join.state_for(generation_after, after["t"]))
        causes.append(
            f"новое указание движка (поколение {generation_before} → {generation_after}; причина записи {view['state_cause']}, происхождение {view['origin']}"
            + (f" {view['source']}" if view["source"] else "") + ")"
        )
    names = WHITE_ACTIONS | CONTEXT_ACTIONS
    actions = index.actions_near(before["t"], thresholds.exposure_cause_window_ms, names)
    actions += [action for action in index.actions_near(after["t"], thresholds.exposure_cause_window_ms, names) if action not in actions]
    if actions:
        causes.append(f"действие человека рядом (±{thresholds.exposure_cause_window_ms:g} мс): " + ", ".join(sorted({str(action.get('action')) for action in actions})))
    return "; ".join(causes) if causes else "не найдена: указание движка не менялось, действий рядом нет"
