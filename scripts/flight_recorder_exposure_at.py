"""Экспозиция, белое и фокус в команде ``at``: что известно про кадр, пакет которого стоит на этом времени файла.

Разделы ``records.exposure``, ``records.white``, ``records.focus`` результата ``at``:

    exposure  применённое камерой (``camera_frame``), ``exposure_frame`` (номер запроса и эхо метки), ``ae_frame`` кадра обработки,
              ``ae_metering`` (если этот кадр БЫЛ ИЗМЕРЕН), запрос по номеру (``ae_request`` и его цепочка: замер, ворота, первый кадр,
              задержка), расхождение запрошенного и применённого, предложение в силе на кадре (последнее опубликованное не позже
              него) с вердиктом ворот, действия человека рядом;
    white     ``white_frame`` кадра, состояние движка по поколению (правило — ``flight_recorder_white``), оценка HAL ``white_hint``,
              действия человека рядом;
    focus     ``focus_frame`` кадра, последнее ``focus_state`` не позже кадра, триггер кадра, тапы и сбои рядом.

Слой выключен — раздел несёт ``layer_enabled: false`` и то, что есть в основе; ничего не выдумывается.
"""

from __future__ import annotations

from flight_recorder_config import Thresholds
from flight_recorder_denoise import sub
from flight_recorder_exposure import (
    EXPOSURE_ACTIONS,
    FOCUS_FAILED_EVENT,
    NANOSECONDS_PER_MILLISECOND,
    WHITE_ACTIONS,
    ThreeAIndex,
    describe_exposure,
)
from flight_recorder_exposure_chain import build_chains, find_mismatches
from flight_recorder_log import int_field
from flight_recorder_timeline import FrameRecords
from flight_recorder_white import StateJoin, state_view


def _actions_near(index: ThreeAIndex, camera: dict | None, window_ms: float, names: frozenset[str]) -> list[dict]:
    return [] if camera is None else index.actions_near(camera["t"], window_ms, names)


def exposure_section_of_frame(index: ThreeAIndex, frame: FrameRecords, thresholds: Thresholds) -> dict:
    key = (frame.seq, frame.sensor_ns)
    camera = index.camera_by_key.get(key)
    applied = index.applied(key)
    section: dict = {
        "layer_enabled": index.exposure_enabled,
        "applied": None if applied is None else {"exposure_ns": applied.exposure_ns, "iso": applied.iso, "log2_s_iso": applied.log2_s_iso, "frame_number": applied.frame_number},
        "actions_nearby": _actions_near(index, camera, thresholds.exposure_cause_window_ms, EXPOSURE_ACTIONS),
        "exposure_frame": None, "ae_frame": None, "metering": None, "request": None, "chain": None, "mismatch": None, "proposal_in_force": None,
    }
    if not index.exposure_enabled:
        return section
    echo = index.exposure_frames_by_key.get(key)
    section["exposure_frame"], section["ae_frame"], section["metering"] = echo, index.ae_frames_by_key.get(key), index.meterings_by_key.get(key)
    ticket = None if echo is None else int_field(echo, "ticket")
    if ticket is not None:
        chains = {chain.ticket: chain for chain in build_chains(index, thresholds)}
        chain = chains.get(ticket)
        section["request"] = None if chain is None else chain.request
        section["chain"] = None if chain is None else chain.to_json()
        if chain is not None:
            mismatches = [item for item in find_mismatches(index, [chain], thresholds) if item.seq == frame.seq]
            section["mismatch"] = mismatches[0].to_json() if mismatches else None
    published = [record for record in index.by_kind["ae_frame"] if "proposal" in record and record["sensor_ns"] <= frame.sensor_ns]
    if published:
        record = published[-1]
        measured = int_field(sub(record, "proposal"), "measured_sensor_ns")
        reviews = [] if measured is None else index.reviews_by_measured.get(measured, [])
        section["proposal_in_force"] = {"published_on_seq": record["seq"], "proposal": record["proposal"], "review": reviews[-1] if reviews else None}
    return section


def white_section_of_frame(index: ThreeAIndex, frame: FrameRecords, thresholds: Thresholds) -> dict:
    key = (frame.seq, frame.sensor_ns)
    camera = index.camera_by_key.get(key)
    section: dict = {
        "layer_enabled": index.white_enabled, "white_frame": None, "state": None, "state_view": None, "hint": None,
        "actions_nearby": _actions_near(index, camera, thresholds.exposure_cause_window_ms, WHITE_ACTIONS),
    }
    if not index.white_enabled:
        return section
    record = index.white_frames_by_key.get(key)
    section["white_frame"], section["hint"] = record, index.white_hints_by_key.get(key)
    if record is not None:
        state = StateJoin(index.by_kind["white_state"]).state_for(int_field(record, "directive_generation"), record["t"])
        section["state"], section["state_view"] = state, state_view(state)
    return section


def focus_section_of_frame(index: ThreeAIndex, frame: FrameRecords, thresholds: Thresholds) -> dict:
    key = (frame.seq, frame.sensor_ns)
    camera = index.camera_by_key.get(key)
    window_ns = thresholds.exposure_cause_window_ms * NANOSECONDS_PER_MILLISECOND
    failures = [
        event for event in index.events.get(FOCUS_FAILED_EVENT, []) if camera is not None and abs(event["t"] - camera["t"]) <= window_ns
    ]
    section: dict = {
        "layer_enabled": index.focus_enabled, "focus_frame": None, "state": None, "failures_nearby": failures,
        "taps_nearby": [action for action in _actions_near(index, camera, thresholds.exposure_cause_window_ms, EXPOSURE_ACTIONS) if action.get("action") == "metering_point"],
    }
    if not index.focus_enabled:
        return section
    section["focus_frame"] = index.focus_frames_by_key.get(key)
    if camera is not None:
        earlier = [state for state in index.by_kind["focus_state"] if state["t"] <= camera["t"]]
        section["state"] = earlier[-1] if earlier else None
    return section


# ---- текст ----


def _layer_off(name: str, layer: str, extra: str = "") -> str:
    return f"  {name}: слой {layer} выключен на этой записи (header.layers)" + (f"; {extra}" if extra else "")


def render_exposure_lines(section: dict | None) -> list[str]:
    if section is None:
        return []
    applied = section["applied"]
    lines = []
    if applied is not None:
        lines.append(f"  применено камерой: {describe_exposure(applied['exposure_ns'], applied['iso'])}, log2 с·ISO {_num(applied['log2_s_iso'])}")
    if not section["layer_enabled"]:
        lines.append(_layer_off("Exposure", "exposure"))
    else:
        echo, ae, metering = section["exposure_frame"], section["ae_frame"], section["metering"]
        lines.append("  exposure_frame: " + ("записи нет (кадр без эха или полоса three_a потеряла запись)" if echo is None else
                     f"номер запроса {echo.get('ticket', 'нет')}, метка {sub(echo, 'stamp').get('state')}, происхождение {echo.get('origin')}, состояние AE камеры {echo.get('ae_state', 'н/д')}, мерцание {echo.get('scene_flicker', 'н/д')}"))
        if ae is not None:
            stats = sub(ae, "stats")
            lines.append(
                f"  ae_frame: власть {ae.get('authority')}/{ae.get('tracking')}, замок {ae.get('lock')}, область {ae.get('area')}, EV {ae.get('bias_ev')}, цель {ae.get('target_log2_s_iso', 'н/д')}, "
                f"сходимость {ae.get('convergence', 'н/д')}, подтяжка {ae.get('display_gain_ev', 'н/д')} EV, расписание {stats.get('verdict')} (период {stats.get('period')}, {stats.get('reason', '-')}), "
                f"поколение директивы {ae.get('directive_generation', 'н/д')}" + ("; на кадре опубликовано предложение" if "proposal" in ae else "")
            )
        if metering is not None:
            measurement = sub(metering, "measurement")
            lines.append(f"  ae_metering (этот кадр измерен): исход {metering.get('verdict')}, яркость кадра в области замера (log2) {measurement.get('scene_log2_luminance', 'н/д')}, потребность сцены (log2 с·ISO) {measurement.get('required_log2_s_iso', 'н/д')}, качество {measurement.get('quality', 'н/д')}")
        chain = section["chain"]
        if chain is not None:
            request = chain["exposure_ns"] is None and "вендорский AE" or describe_exposure(chain["exposure_ns"], chain["iso"])
            lines.append(
                f"  запрос #{chain['ticket']}: {request}, источник {chain['source']}, якорь {chain['anchor']}, первый кадр с номером seq={chain['first_frame_seq']}, "
                f"задержка {chain['latency_frames']} кадров ({chain['latency_basis']}); замер {chain['metering_verdict'] or 'нет'}, ворота {chain['review_verdict'] or 'нет'}"
            )
        elif echo is not None and echo.get("ticket") is not None:
            lines.append(f"  запрос #{echo['ticket']}: записи ae_request с этим номером в журнале нет (запрос ушёл до включения слоя или запись потеряна)")
        mismatch = section["mismatch"]
        if mismatch is not None:
            lines.append(
                f"  РАСХОЖДЕНИЕ: запрошено {describe_exposure(mismatch['requested_exposure_ns'], mismatch['requested_iso'])}, применено {describe_exposure(mismatch['applied_exposure_ns'], mismatch['applied_iso'])}"
            )
        force = section["proposal_in_force"]
        if force is not None:
            review = force["review"]
            lines.append(f"  предложение в силе (опубликовано на seq={force['published_on_seq']}): {force['proposal']}; ворота: {review.get('verdict') if review else 'вердикта нет'}")
    if section["actions_nearby"]:
        lines.append("  действия рядом: " + "; ".join(f"{action.get('action')} {_details(action)}" for action in section["actions_nearby"]))
    return lines


def render_white_lines(section: dict | None) -> list[str]:
    if section is None:
        return []
    if not section["layer_enabled"]:
        return [_layer_off("White Balance", "white")]
    record = section["white_frame"]
    lines = ["  white_frame: записи нет" if record is None else
             f"  white_frame: применено {record.get('applied', 'н/д')} (xy {record.get('applied_xy')}, {record.get('applied_from')}), цель {record.get('target', 'н/д')}, переход {record.get('transition')}, "
             f"поколение {record.get('directive_generation', 'н/д')}, заявка {record.get('request', 'н/д')}, холодный старт {record.get('cold_start', '-')}"]
    view = section["state_view"]
    if view is not None and section["state"] is not None:
        state = section["state"]
        lines.append(
            f"  состояние движка (поколение {view['state_generation']}, причина {view['state_cause']}): происхождение {view['origin']}" + (f" {view['source']}" if view["source"] else "")
            + f", слежение {view['follow']}, значение {sub(state, 'held').get('kelvin')} K duv {sub(state, 'held').get('duv')}, правило {state.get('resume_rule')}"
        )
    hint = section["hint"]
    lines.append("  white_hint: записи нет" if hint is None else f"  white_hint (оценка HAL, как есть): усиления {hint.get('color_gains', 'н/д')}, нейтральная точка {hint.get('neutral_point', 'н/д')}")
    if section["actions_nearby"]:
        lines.append("  действия рядом: " + "; ".join(f"{action.get('action')} {_details(action)}" for action in section["actions_nearby"]))
    return lines


def render_focus_lines(section: dict | None) -> list[str]:
    if section is None:
        return []
    lines = []
    if not section["layer_enabled"]:
        lines.append(_layer_off("Focus", "focus", "сбои фокуса рядом ниже, если были"))
    else:
        frame = section["focus_frame"]
        lines.append("  focus_frame: записи нет" if frame is None else
                     f"  focus_frame: AF {frame.get('af_state', 'н/д')}, линза {frame.get('lens_state', 'н/д')}, дистанция {frame.get('focus_distance_diopters', 'н/д')} дптр, триггер {frame.get('trigger_request', 'нет')}")
        state = section["state"]
        if state is not None:
            lines.append(f"  focus_state в силе: план {state.get('plan')}, прогресс {state.get('progress')}, причина {state.get('cause')}")
    lines.extend(f"  focus_failed рядом: запрос #{event.get('request')}, исход {event.get('outcome')}" for event in section["failures_nearby"])
    lines.extend(f"  тап рядом: запрос #{tap.get('request')} {tap.get('rect')} замок {tap.get('lock')}" for tap in section["taps_nearby"])
    return lines


def _details(action: dict) -> str:
    return " ".join(f"{key}={value}" for key, value in action.items() if key not in ("k", "t", "action"))


def _num(value: float | None) -> str:
    return "н/д" if value is None else f"{value:.3f}"
