"""Аномалии слоёв «Exposure», «White Balance», «Focus» (сессия 05, E7): пороги из ``flight_recorder_thresholds.toml``.

Экспозиция (этот модуль):

    exposure_brightness_jump   эффективная экспозиция (log2 «выдержка × ISO» + остаточная подтяжка ТОГО ЖЕ кадра) между соседними
                               кадрами сменилась больше порога ``exposure_jump_ev_per_frame``; подряд идущие скачки — одна находка;
                               причина (новый запрос, подтяжка ISP, действие человека рядом) названа в тексте, находка остаётся
    exposure_applied_mismatch  применённая камерой выдержка/ISO отличается от запрошенной больше допуска: называет кадр, номер
                               запроса, запрошено/применено
    exposure_request_late      от якоря запроса до первого кадра с его номером больше ``exposure_request_late_frames`` кадров
    exposure_stamp_lost_run    серия кадров без метки экспозиции (по событиям основы ``exposure_stamp_lost`` и записям
                               ``exposure_frame``); один кадр без метки — серия длины 1 (порог ``exposure_stamp_lost_run_min_frames``)
    three_a_lane_records_lost  полоса ``three_a`` потеряла записи (``journal_records_lost{lane: three_a}``)

Белое (``flight_recorder_white_anomalies``): ``white_color_jump``. Фокус (``flight_recorder_focus_anomalies``): ``focus_hunting``,
``focus_failed``. События основы ``exposure_stamp_lost`` и ``focus_failed`` общий путь ``event:<имя>`` пропускает: их разбирают
свои проверки (серия; один сбой — одна находка), и они работают при выключенном слое.

Слой выключен — проверки по его записям молча пропускаются; проверки по событиям основы и потере полосы работают всегда.
Записи без ключа кадра (запрос, состояние, событие) привязываются к ближайшему кадру камеры по метке ``t`` (``frame_ref``).
"""

from __future__ import annotations

from flight_recorder_config import Thresholds
from flight_recorder_denoise import frame_key, number_of
from flight_recorder_exposure import (
    CONTEXT_ACTIONS,
    EXPOSURE_ACTIONS,
    NANOSECONDS_PER_MILLISECOND,
    STAMP_LOST_EVENT,
    ThreeAIndex,
    describe_exposure,
    tag,
)
from flight_recorder_exposure_chain import build_chains, find_mismatches
from flight_recorder_focus_anomalies import find_focus_anomalies
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_speed_anomalies import AnomalySink
from flight_recorder_white_anomalies import find_white_anomalies


TRIM_EV = 0.01  # шаг эффективной экспозиции на кадре ниже этого — яркость на кадре «не менялась» (шум чисел, не движение AE)


def find_three_a_anomalies(journal: Journal, thresholds: Thresholds, sink: AnomalySink, warnings: list[str]) -> None:
    """Все проверки трёх слоёв автоматики и событий основы про неё."""
    index = ThreeAIndex(journal)
    for record in index.lane_losses:
        sink.add(
            "three_a_lane_records_lost", record,
            f"полоса three_a потеряла {record.get('count')} записей: замеры, запросы, состояния белого и фокуса на этом отрезке неполны",
            frame_ref=index.nearest_camera_frame(record["t"]),
        )
    if index.unreadable_records:
        warnings.append(f"слои автоматики: записей без ключа кадра или номера {index.unreadable_records}, пропущены")
    _stamp_lost_runs(index, thresholds, sink)
    if index.exposure_enabled:
        _applied_mismatch_and_late(index, thresholds, sink)
        _brightness_jumps(index, thresholds, sink, warnings)
    find_white_anomalies(index, thresholds, sink)
    find_focus_anomalies(index, thresholds, sink)


# ---- метки экспозиции ----


def _stamp_lost_runs(index: ThreeAIndex, thresholds: Thresholds, sink: AnomalySink) -> None:
    """Серии кадров без метки: события основы и записи ``exposure_frame`` (кадр может быть и там и там — считается один раз)."""
    lost: dict[int, dict] = {}
    for event in index.events.get(STAMP_LOST_EVENT, []):
        if int_field(event, "seq") is not None:
            lost.setdefault(event["seq"], event)
    for record in index.by_kind["exposure_frame"]:
        if tag(record, "stamp", "state") == "lost":
            lost.setdefault(record["seq"], record)
    runs: list[list[int]] = []
    for seq in sorted(lost):
        if runs and seq - runs[-1][-1] == 1:
            runs[-1].append(seq)
        else:
            runs.append([seq])
    for run in runs:
        if len(run) < thresholds.exposure_stamp_lost_run_min_frames:
            continue
        first = lost[run[0]]
        origins = sorted({str_field(lost[seq], "origin") or "?" for seq in run})
        sink.add(
            "exposure_stamp_lost_run", first,
            f"метка экспозиции потеряна на {len(run)} кадрах подряд (seq {run[0]}..{run[-1]}, происхождение {', '.join(origins)}): "
            "кадр без метки автоматика не меряет (skipped_no_exposure_stamp)",
        )


# ---- запрошено и применено, поздние запросы ----


def _applied_mismatch_and_late(index: ThreeAIndex, thresholds: Thresholds, sink: AnomalySink) -> None:
    chains = build_chains(index, thresholds)
    for mismatch in find_mismatches(index, chains, thresholds):
        frame = index.exposure_frames_by_key[(mismatch.seq, mismatch.sensor_ns)]
        sink.add(
            "exposure_applied_mismatch", frame,
            f"запрос #{mismatch.ticket}, кадр seq={mismatch.seq}: запрошено {describe_exposure(mismatch.requested_exposure_ns, mismatch.requested_iso)}, "
            f"применено {describe_exposure(mismatch.applied_exposure_ns, mismatch.applied_iso)}; кадров с расхождением {mismatch.frames_mismatching} из {mismatch.frames_checked} "
            f"(допуск выдержки {thresholds.exposure_mismatch_shutter_tolerance_fraction:.0%}, ISO {thresholds.exposure_mismatch_iso_tolerance_fraction:.0%})",
        )
    for chain in chains:
        if chain.submitted and chain.latency_frames is not None and chain.latency_frames > thresholds.exposure_request_late_frames:
            first = chain.first_frame
            assert first is not None  # задержка известна только при наличии первого кадра
            sink.add(
                "exposure_request_late", first,
                f"запрос #{chain.ticket} дошёл до кадров через {chain.latency_frames} кадров (порог {thresholds.exposure_request_late_frames}): "
                f"якорь {chain.request.get('last_result')}, первый кадр с номером seq={first['seq']} ({chain.latency_basis})",
            )


# ---- скачки яркости ----


def _effective_ev(index: ThreeAIndex, camera: dict) -> tuple[float, float, float] | None:
    """``(эффективная, произведение, подтяжка)`` кадра в EV; нужны выдержка, ISO и ``ae_frame`` ЭТОГО же кадра (подтяжка чужого кадра врёт)."""
    key = frame_key(camera)
    applied = index.applied(key)
    product = None if applied is None else applied.log2_s_iso
    gain = number_of(index.ae_frames_by_key.get(key, {}), "display_gain_ev")
    return None if product is None or gain is None else (product + gain, product, gain)


def _brightness_jumps(index: ThreeAIndex, thresholds: Thresholds, sink: AnomalySink, warnings: list[str]) -> None:
    cameras = index.camera_frames
    jumps: list[tuple[int, float]] = []  # (позиция кадра «после», шаг в EV)
    values = [_effective_ev(index, camera) for camera in cameras]
    unjudged = 0
    for position in range(1, len(cameras)):
        before, after = values[position - 1], values[position]
        if cameras[position]["seq"] - cameras[position - 1]["seq"] != 1:
            continue  # разрыв seq — отдельная находка (seq_gap), яркость через дыру не сравнивается
        if before is None or after is None:
            unjudged += 1
            continue
        step = after[0] - before[0]
        if abs(step) > thresholds.exposure_jump_ev_per_frame:
            jumps.append((position, step))
    if unjudged:
        warnings.append(
            f"скачки яркости: {unjudged} пар соседних кадров не судились — у кадра нет своих выдержки/ISO или записи ae_frame (подтяжку соседа к нему не примеряем; "
            "вендорский AE, потеря записей полосы three_a или слой выключен посреди записи)"
        )
    for start, end in _jump_intervals(cameras, values, jumps, thresholds):
        first, last = values[start], values[end]
        assert first is not None and last is not None
        net = last[0] - first[0]
        inside = [jump for jump in jumps if start < jump[0] <= end]
        worst = max(inside, key=lambda jump: abs(jump[1]), default=None)
        staged = "" if inside else "; ступенчатое изменение: каждый шаг ниже порога, но суммарно выше окна"
        worst_text = "" if worst is None else f", наибольший {worst[1]:+.2f} EV на кадре seq={cameras[worst[0]]['seq']}"
        sink.add(
            "exposure_brightness_jump", cameras[start + 1],
            f"эффективная экспозиция {net:+.2f} EV за кадры seq {cameras[start]['seq']}..{cameras[end]['seq']} (шагов выше порога {len(inside)}{worst_text}; "
            f"порог {thresholds.exposure_jump_ev_per_frame:g} EV за кадр, окно {thresholds.exposure_jump_window_ev:g} EV за {thresholds.exposure_jump_window_frames} кадров{staged}); "
            f"произведение выдержка×ISO {last[1] - first[1]:+.2f} EV, подтяжка ISP {last[2] - first[2]:+.2f} EV; "
            f"причина: {_jump_cause(index, thresholds, cameras[start], cameras[end], last[1] - first[1], last[2] - first[2])}",
        )


def _jump_intervals(cameras: list[dict], values: list[tuple[float, float, float] | None], jumps: list[tuple[int, float]], thresholds: Thresholds) -> list[tuple[int, int]]:
    """Интервалы кадров ``(начало, конец)`` (позиции), в которых яркость сменилась. Два признака, пересекающиеся и близкие интервалы слиты:

    * шаг между соседними кадрами выше ``exposure_jump_ev_per_frame`` (интервал из двух кадров);
    * суммарный сдвиг эффективной экспозиции не меньше ``exposure_jump_window_ev`` в пределах ``exposure_jump_window_frames`` кадров:
      так находится ступенчатый шаг, разбитый на мелкие (EV +1 разошёлся на две ступени по 0,5 EV с разрывом в 10 кадров)."""
    intervals = [(position - 1, position) for position, _ in jumps]
    for start in range(len(cameras)):
        if values[start] is None:
            continue
        for end in range(start + 1, len(cameras)):
            judged = cameras[end]["seq"] - cameras[end - 1]["seq"] == 1 and values[end] is not None
            if not judged or cameras[end]["seq"] - cameras[start]["seq"] > thresholds.exposure_jump_window_frames:
                break  # дыра в seq, кадр без чисел или окно кончилось
            if abs(values[end][0] - values[start][0]) >= thresholds.exposure_jump_window_ev:  # type: ignore[index]
                intervals.append((start, end))
                break
    merged: list[tuple[int, int]] = []
    for start, end in sorted(_trimmed(values, interval) for interval in intervals):
        if merged and cameras[start]["seq"] - cameras[merged[-1][1]]["seq"] <= thresholds.exposure_jump_cluster_gap_frames:
            merged[-1] = (merged[-1][0], max(merged[-1][1], end))
        else:
            merged.append((start, end))
    return merged


def _trimmed(values: list[tuple[float, float, float] | None], interval: tuple[int, int]) -> tuple[int, int]:
    """Интервал окна обрезается до кадров, где яркость действительно менялась: окно «12 кадров» начинается раньше самого шага,
    а находка должна называть кадры шага (шаг меньше ``TRIM_EV`` на кадре — «не менялась»)."""
    start, end = interval
    while start < end - 1 and abs(values[start + 1][0] - values[start][0]) < TRIM_EV:  # type: ignore[index]
        start += 1
    while end > start + 1 and abs(values[end][0] - values[end - 1][0]) < TRIM_EV:  # type: ignore[index]
        end -= 1
    return start, end


def _jump_cause(index: ThreeAIndex, thresholds: Thresholds, first: dict, last: dict, product_step: float, gain_step: float) -> str:
    """Что объясняет скачок: новый запрос (смена номера), чистая подтяжка ISP, действия человека рядом. Ничего — так и пишем."""
    causes = []
    tickets = []
    for camera in index.camera_frames:
        if first["seq"] <= camera["seq"] <= last["seq"]:
            ticket = int_field(index.exposure_frames_by_key.get(frame_key(camera), {}), "ticket")
            if ticket is not None and (not tickets or tickets[-1] != ticket):
                tickets.append(ticket)
    if len(tickets) > 1:
        causes.append(f"смена запроса {' → '.join(f'#{ticket}' for ticket in tickets)}")
    if abs(product_step) <= thresholds.exposure_jump_ev_per_frame / 4 and abs(gain_step) > thresholds.exposure_jump_ev_per_frame / 2:
        causes.append("изменилась только остаточная подтяжка ISP (выдержка и ISO те же)")
    names = EXPOSURE_ACTIONS | CONTEXT_ACTIONS
    margin_ns = thresholds.exposure_cause_window_ms * NANOSECONDS_PER_MILLISECOND
    actions = [action for action in index.actions if action.get("action") in names and first["t"] - margin_ns <= action["t"] <= last["t"] + margin_ns]
    if actions:
        names = ", ".join(sorted({str(action.get("action")) for action in actions}))
        causes.append(f"действие человека рядом (±{thresholds.exposure_cause_window_ms:g} мс): {names}")
    return "; ".join(causes) if causes else "не найдена: ни смены запроса, ни действия человека рядом"
