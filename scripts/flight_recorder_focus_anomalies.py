"""Аномалии слоя «Focus» (сессия 05, E7): пороги из ``flight_recorder_thresholds.toml``.

    focus_hunting   охота фокуса: в окне ``focus_hunting_window_ms`` БЕЗ тапа и триггера набралось не меньше
                    ``focus_hunting_min_af_changes`` смен состояния AF или ``focus_hunting_min_reversals`` разворотов направления
                    дистанции (разворот — только если дистанция сдвинулась не меньше ``focus_hunting_min_step_diopters``);
                    пересекающиеся окна — одна находка
    focus_failed    фокус не дался: событие основы ``focus_failed`` (``not_focused``, ``timed_out``, ``trigger_not_delivered``) —
                    ОДИН сбой — ОДНА находка, работает и при выключенном слое

Охота читает ``focus_frame`` (слой выключен — молча пропускается); ``focus_failed`` — событие основы, слой не нужен.
"""

from __future__ import annotations

from flight_recorder_config import Thresholds
from flight_recorder_denoise import number_of
from flight_recorder_exposure import FOCUS_FAILED_EVENT, NANOSECONDS_PER_MILLISECOND, ThreeAIndex
from flight_recorder_log import int_field, str_field
from flight_recorder_speed_anomalies import AnomalySink


# Действия, после которых сканирование фокуса ожидаемо: тап по точке и смена камеры (объектива, потока): камера ищет фокус заново.
REFOCUS_ACTIONS = frozenset({"metering_point", "lens_switched", "camera_stream_inactive"})


def find_focus_anomalies(index: ThreeAIndex, thresholds: Thresholds, sink: AnomalySink) -> None:
    for event in index.events.get(FOCUS_FAILED_EVENT, []):
        sink.add(
            "focus_failed", event,
            f"фокус не дался: запрос тапа #{event.get('request')}, исход {event.get('outcome')}",
            frame_ref=index.nearest_camera_frame(event["t"]),
        )
    if index.focus_enabled:
        _hunting(index, thresholds, sink)


def _af_changes_and_reversals(frames: list[dict], min_step: float) -> tuple[list[int], list[int]]:
    """Позиции кадров, где сменилось состояние AF, и где развернулась дистанция (с гистерезисом ``min_step`` диоптрий)."""
    changes: list[int] = []
    reversals: list[int] = []
    previous_state: str | None = None
    reference: float | None = None
    direction = 0
    for position, frame in enumerate(frames):
        state = str_field(frame, "af_state")
        if state is not None:
            if previous_state is not None and state != previous_state:
                changes.append(position)
            previous_state = state
        distance = number_of(frame, "focus_distance_diopters")
        if distance is None:
            continue
        if reference is None:
            reference = distance
            continue
        delta = distance - reference
        if direction == 0:
            if abs(delta) >= min_step:
                direction, reference = (1 if delta > 0 else -1), distance
        elif delta * direction > 0:
            reference = distance  # движение продолжается в ту же сторону
        elif abs(delta) >= min_step:
            direction, reference = -direction, distance
            reversals.append(position)
    return changes, reversals


def _hunting(index: ThreeAIndex, thresholds: Thresholds, sink: AnomalySink) -> None:
    frames = index.by_kind["focus_frame"]
    if len(frames) < 2:
        return
    changes, reversals = _af_changes_and_reversals(frames, thresholds.focus_hunting_min_step_diopters)
    window_ns = thresholds.focus_hunting_window_ms * NANOSECONDS_PER_MILLISECOND
    spans: list[list[int]] = []  # [первая позиция, последняя позиция] охотящихся окон, пересекающиеся слиты
    end = 0
    for start in range(len(frames)):
        end = max(end, start)
        while end + 1 < len(frames) and frames[end + 1]["sensor_ns"] - frames[start]["sensor_ns"] <= window_ns:
            end += 1
        in_window = lambda positions: sum(1 for position in positions if start < position <= end)  # noqa: E731
        if in_window(changes) < thresholds.focus_hunting_min_af_changes and in_window(reversals) < thresholds.focus_hunting_min_reversals:
            continue
        if _excused(index, frames, start, end, window_ns):
            continue
        if spans and start <= spans[-1][1]:
            spans[-1][1] = max(spans[-1][1], end)
        else:
            spans.append([start, end])
    for first, last in spans:
        in_span = sorted(position for position in (*changes, *reversals) if first < position <= last)
        first_event, last_event = in_span[0], in_span[-1]  # находка начинается с первого настоящего события, а не с начала окна
        n_changes = sum(1 for position in changes if first_event <= position <= last_event)
        n_reversals = sum(1 for position in reversals if first_event <= position <= last_event)
        duration_ms = (frames[last_event]["sensor_ns"] - frames[first_event]["sensor_ns"]) / NANOSECONDS_PER_MILLISECOND
        sink.add(
            "focus_hunting", frames[first_event],
            f"охота фокуса без тапа: за {duration_ms:.0f} мс (seq {frames[first_event]['seq']}..{frames[last_event]['seq']}) смен состояния AF {n_changes}, разворотов дистанции {n_reversals} "
            f"(порог {thresholds.focus_hunting_min_af_changes} смен или {thresholds.focus_hunting_min_reversals} разворотов в окне {thresholds.focus_hunting_window_ms:g} мс)",
        )


def _excused(index: ThreeAIndex, frames: list[dict], start: int, end: int, window_ns: float) -> bool:
    """Окно рядом с тапом, триггером фокуса или сменой камеры: сканирование после них ожидаемо, это не охота.

    «Рядом» — тап или кадр с номером триггера внутри окна ИЛИ не раньше одной длины окна до его начала: линза реагирует на тап
    не мгновенно, и сканирование, начатое тапом, заходит в следующее окно.
    """
    low, high = frames[start]["sensor_ns"] - window_ns, frames[end]["sensor_ns"]
    if any(low <= frame["sensor_ns"] <= high and int_field(frame, "trigger_request") is not None for frame in frames[max(0, start - 1) : end + 1]):
        return True
    return any(action.get("action") in REFOCUS_ACTIONS and low <= action["t"] <= high for action in index.actions)
