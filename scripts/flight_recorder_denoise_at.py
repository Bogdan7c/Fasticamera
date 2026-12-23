"""Шумодав и обработка в команде ``at``: что известно про кадр, пакет которого стоит на этом времени файла.

Раздел ``records.denoise`` результата ``at``:

    frame       запись ``denoise_frame`` кадра (политика, исход, причина сброса, история, шум, ручки) — правда процессора;
    align       запись ``denoise_align`` кадра (вердикт видеокарты) и сводка плиток: статусы, наибольший остаточный сдвиг сошедшихся плиток (поверх подсказки гироскопа);
    base_events события основы ``denoise_reset`` / ``denoise_gpu_reset`` этого кадра;
    episode     если кадр — реальный кадр сброса или эхо сброса видеокарты, то сам эпизод (склейка E35);
    history_bursts  провалы истории (``denoise_history_rejected_burst``), в которые входит этот кадр: доля отвергнутых ячеек,
                совмещение и исход процессора, самые затронутые зоны (flight_recorder_denoise_burst);
    summaries   разбор четырёх сводок шейдеров кадра (``denoise_hot|temporal|readout|spatial``): суммы и ПРОИЗВОДНЫЕ значения
                (средний d2 принятых ячеек делится на число принятых, а не на площадь — общее «среднее» тут не годится).

Раздел ``records.processing`` (слой «Обработка и зум»): последняя запись ``processing_params`` не позже кадра, план зума кадра
(и его смена на этом кадре), ближайшая смена потока. Выключенный слой — одна честная строка, ничего не выдумывается.
"""

from __future__ import annotations

from flight_recorder_config import Thresholds
from flight_recorder_denoise import (
    DENOISE_LAYER_NAME,
    DENOISE_SUMMARY_STAGES,
    NANOSECONDS_PER_MILLISECOND,
    DenoiseIndex,
    sub,
)
from flight_recorder_denoise_burst import describe_burst, find_rejected_bursts
from flight_recorder_denoise_join import align_tile_grid, build_episodes, tile_status_counts
from flight_recorder_denoise_zones import derived_frame_values
from flight_recorder_log import int_field
from flight_recorder_timeline import FrameRecords
from flight_recorder_zones import field_totals
from flight_recorder_zones_render import format_value

PARAMS_VALUE_FIELDS = ("white_xy", "wb_gains", "black", "white_level", "ccm", "gamut", "output_profile", "tone_base", "exposure_gain", "lens_shading", "stages", "look_fingerprint")


def _offset_length(tile: dict) -> float | None:
    """Длина ``offset_px`` плитки; нет поля или оно не пара чисел — ``None``."""
    offset = tile.get("offset_px")
    if isinstance(offset, list) and len(offset) == 2 and all(isinstance(value, (int, float)) and not isinstance(value, bool) for value in offset):
        return (offset[0] ** 2 + offset[1] ** 2) ** 0.5
    return None


def _model_choice_line(record: dict, threshold: object) -> str | None:
    """Строка о выборе модели по F-тесту решателя; журнал без этих полей (старый) — ``None``, строки нет.

    ``model_f_ratio`` и ``model_rss_perspective`` — разбор решения видеокарты: по ним видно, согласна ли выбранная модель
    с собственным F (гомография тогда и только тогда, когда F не меньше порога из заголовка).
    """
    if "model_f_ratio" not in record:
        return None
    ratio = record.get("model_f_ratio")
    if not isinstance(ratio, (int, float)):
        return "    выбор модели: F-тест не считался"
    known = isinstance(threshold, (int, float))
    line = f"    выбор модели: F {ratio:.2f} при пороге {threshold if known else 'н/д'}, сумма квадратов остатков гомографии {record.get('model_rss_perspective')} px²"
    model = record.get("model")
    if known and model in ("affine", "perspective") and (model == "perspective") != (ratio >= threshold):
        line += " — МОДЕЛЬ НЕ СОГЛАСНА С F"
    return line


def _tile_summary(align: dict) -> dict:
    """Статусы 24 плиток, сетка и наибольший остаточный сдвиг ``offset_px``; плиток нет (копия не снята) — ``present: False``.

    ``offset_px`` — остаток поверх подсказки гироскопа (сид решателя), а не полный сдвиг кадра, и осмыслен только у СОШЕДШЕЙСЯ плитки:
    у ``not_converged`` там полпути итераций (на сбое сцены — 10 px мусора), у ``diverged`` — нули. Поэтому ``offset_px_max`` берётся по
    ``converged``; значение по несошедшимся отдельно — ``offset_px_max_unconverged`` (для разбора, не для вывода о сдвиге).
    """
    statuses = tile_status_counts(align)
    tiles = [tile for tile in align.get("tiles", []) if isinstance(tile, dict)] if isinstance(align.get("tiles"), list) else []
    converged = [length for tile in tiles if tile.get("status") == "converged" and (length := _offset_length(tile)) is not None]
    unconverged = [length for tile in tiles if tile.get("status") == "not_converged" and (length := _offset_length(tile)) is not None]
    grid = align_tile_grid(align)
    return {
        "present": bool(tiles), "grid": None if grid is None else list(grid), "status": statuses,
        "offset_px_max": max(converged, default=None), "offset_px_max_unconverged": max(unconverged, default=None),
    }


def _stage_digest(index: DenoiseIndex, stage: str, sensor_ns: int) -> list[dict]:
    digests = []
    for summary in index.summary_of(stage, sensor_ns):
        digests.append(
            {
                "stage": stage, "variant": summary.variant, "grid": [summary.columns, summary.rows], "extent": list(summary.extent),
                "totals": field_totals(summary), "derived": derived_frame_values(summary),
            }
        )
    return digests


def _episode_roles(episodes: list, sensor_ns: int) -> list[dict]:
    roles = []
    for episode in episodes:
        if episode.sensor_ns == sensor_ns:
            roles.append({"role": "real", **episode.to_json()})
        elif episode.gpu is not None and episode.cpu is not None and episode.cpu.sensor_ns == sensor_ns:
            roles.append({"role": "echo", **episode.to_json()})
    return roles


def _latest_params(index: DenoiseIndex, frame: FrameRecords) -> dict | None:
    """Последняя запись ``processing_params`` не позже кадра (по времени сенсора; у записи без него — по метке журнала)."""
    reference_t = None if frame.camera_frame is None else frame.camera_frame["t"]
    latest = None
    for record in index.params:  # по возрастанию t
        sensor_ns = int_field(record, "sensor_ns")
        if (sensor_ns is not None and sensor_ns <= frame.sensor_ns) or (sensor_ns is None and reference_t is not None and record["t"] <= reference_t):
            latest = record
    return latest


def _nearest_stream_change(index: DenoiseIndex, frame: FrameRecords) -> dict | None:
    if not index.stream_changes or frame.camera_frame is None:
        return None
    reference_t = frame.camera_frame["t"]
    nearest = min(index.stream_changes, key=lambda record: abs(record["t"] - reference_t))
    return {"record": nearest, "distance_ms": (nearest["t"] - reference_t) / NANOSECONDS_PER_MILLISECOND}


def denoise_section_of_frame(index: DenoiseIndex, frame: FrameRecords, thresholds: Thresholds) -> dict:
    """Раздел ``denoise`` результата ``at`` для кадра ``frame`` (``Timeline.frame``)."""
    sensor_ns = frame.sensor_ns
    base = [event for event in (*index.reset_events, *index.gpu_reset_events) if event["sensor_ns"] == sensor_ns]
    section: dict = {  # события основы и эпизоды сброса есть и при выключенном слое
        "layer_enabled": index.layer_enabled, "frame": None, "align": None, "base_events": base, "summaries": [], "history_bursts": [],
        "episodes": _episode_roles(build_episodes(index, thresholds), sensor_ns),
    }
    if not index.layer_enabled:
        return section
    frames = index.frames_by_sensor_ns.get(sensor_ns, [])
    aligns = index.aligns_by_sensor_ns.get(sensor_ns, [])
    section["frame"] = frames[0] if frames else None
    if aligns:
        settings = index.journal.header.get("settings")
        section["align"] = {
            "record": {key: value for key, value in aligns[0].items() if key != "tiles"},
            "tiles": _tile_summary(aligns[0]),
            "model_f_threshold": settings.get("denoise_model_f_threshold") if isinstance(settings, dict) else None,
        }
    section["history_bursts"] = [
        {**burst.to_json(), "description": describe_burst(burst, thresholds)}
        for burst in find_rejected_bursts(index, thresholds, include_prehistory=True)
        if any(rejection.sensor_ns == sensor_ns for rejection in burst.frames)
    ]
    section["summaries"] = [digest for stage in DENOISE_SUMMARY_STAGES for digest in _stage_digest(index, stage, sensor_ns)]
    return section


def processing_section_of_frame(index: DenoiseIndex, frame: FrameRecords) -> dict:
    """Раздел ``processing`` результата ``at``: параметры в силе, план зума кадра, ближайшая смена потока."""
    section: dict = {"layer_enabled": index.processing_zoom_enabled, "params": None, "zoom_plan": None, "zoom_plan_changed": [], "stream_change": None}
    if not index.processing_zoom_enabled:
        return section
    section["params"] = _latest_params(index, frame)
    section["zoom_plan"] = index.zoom_plan_by_sensor_ns.get(frame.sensor_ns)
    section["zoom_plan_changed"] = [record for record in index.zoom_changes if int_field(record, "sensor_ns") == frame.sensor_ns]
    section["stream_change"] = _nearest_stream_change(index, frame)
    return section


# ---- текст ----


def _knobs(frame: dict) -> str:
    knobs = sub(frame, "knobs")
    temporal, spatial = sub(knobs, "temporal"), sub(knobs, "spatial")
    parts = [f"временной {temporal}" if temporal else "", f"пространственный {spatial}" if spatial else ""]
    return "; ".join(part for part in parts if part)


def render_denoise_lines(section: dict | None, processing: dict | None) -> list[str]:
    """Строки разделов ``denoise`` и ``processing`` для текста ``at``; ``None`` (старый результат) — пусто."""
    if section is None:
        return []
    lines: list[str] = []
    if not section["layer_enabled"]:
        lines.append(f"  Denoise & Motion: слой {DENOISE_LAYER_NAME} выключен на этой записи (header.layers)" + ("; события основы ниже" if section["base_events"] else ""))
    else:
        lines.extend(_frame_lines(section))
    for event in section["base_events"]:
        details = " ".join(f"{key}={value}" for key, value in event.items() if key not in ("k", "t", "event", "seq", "sensor_ns"))
        lines.append(f"  событие основы {event.get('event')}: {details}")
    for episode in section["episodes"]:
        lines.append(_episode_line(episode))
    lines.extend(f"  провал истории: ЭТОТ кадр входит в серию — {burst['description']}" for burst in section.get("history_bursts", []))
    for digest in section["summaries"]:
        lines.extend(_summary_lines(digest))
    lines.extend(_processing_lines(processing))
    return lines


def _frame_lines(section: dict) -> list[str]:
    frame = section["frame"]
    if frame is None:
        return ["  denoise_frame: записи шумодава для этого кадра в журнале нет (не отправлен, потеряна полосой processing или шумодав не работал)"]
    policy, history, noise = sub(frame, "policy"), sub(frame, "history"), sub(frame, "noise")
    restart, fold = sub(frame, "restart"), sub(frame, "fold")
    lines = [
        f"  denoise_frame: исход {frame.get('outcome')}, политика {policy.get('state')}/{policy.get('context')}/{policy.get('strength')}, "
        f"история {history.get('frames_held')}/{history.get('limit')}, режим по плану процессора {frame.get('planned_gpu_mode')}",
    ]
    if restart:
        lines.append(f"    сброс: причина {restart.get('reason')}, запрос {restart.get('cause')}, движение {restart.get('motion')}, опоры нет: {restart.get('anchor_missing')}")
    if frame.get("refusal"):
        lines.append(f"    отказ: {frame.get('refusal')}")
    if fold:
        lines.append(f"    сложение: {fold}")
    lines.append(f"    шум: источник {noise.get('source')}, ISO {noise.get('iso')}, усреднение {noise.get('averaging_factor')}; ручки: {_knobs(frame) or 'н/д'}")
    align = section["align"]
    if align is None:
        lines.append("  denoise_align: вердикта видеокарты для этого кадра нет (совмещение не шло или запись не дошла)")
    else:
        record, tiles = align["record"], align["tiles"]
        lines.append(
            f"  denoise_align: статус {record.get('status')}, модель {record.get('model')}, плиток годных {record.get('usable_tiles')}, "
            f"согласных {record.get('inlier_tiles')} из {record.get('attempted_tiles')} (нужно {record.get('required_inliers')}), "
            f"остаток {record.get('residual_px')} px, ожидаемая ошибка {record.get('expected_error_px')} px"
        )
        choice = _model_choice_line(record, align["model_f_threshold"])
        if choice is not None:
            lines.append(choice)
        if tiles["present"]:
            offset = tiles["offset_px_max"]
            shift = "сошедшихся плиток нет" if offset is None else f"наибольший остаточный сдвиг сошедшейся плитки (поверх гироскопа) {offset:.2f} px"
            lines.append(f"    плитки {tiles['grid']}: " + ", ".join(f"{name}={count}" for name, count in tiles["status"].items()) + f"; {shift}")
        else:
            lines.append("    плиток в записи нет (копия итога плиток не снималась)")
    return lines


def _episode_line(episode: dict) -> str:
    if episode["role"] == "real":
        text = f"  сброс памяти: ЭТОТ кадр — реальный кадр сброса ({episode['kind']}, причина {episode['reason']})"
        if episode["delay_frames"] is not None:
            text += f"; эхо на процессоре через {episode['delay_frames']} кадров (seq={episode['cpu']['seq']})"
        return text
    return f"  сброс памяти: ЭТОТ кадр — эхо сброса видеокарты кадра seq={episode['seq']} (задержка {episode['delay_frames']} кадров)"


def _summary_lines(digest: dict) -> list[str]:
    totals = digest["totals"]
    derived = {name: value for name, value in digest["derived"].items() if value is not None}
    head = f"  сводка {digest['stage']}/{digest['variant']}: сетка {digest['grid'][0]}x{digest['grid'][1]}, выход {digest['extent'][0]}x{digest['extent'][1]} ячеек"
    values = ", ".join(f"{name}={format_value(value)}" for name, value in derived.items()) or "производных значений нет (знаменателей нет)"
    return [head, f"    итоги: {', '.join(f'{name}={value}' for name, value in totals.items())}", f"    производные: {values}"]


def _processing_lines(processing: dict | None) -> list[str]:
    if processing is None:
        return []
    if not processing["layer_enabled"]:
        return ["  Обработка и зум: слой processing_zoom выключен на этой записи (header.layers)"]
    lines: list[str] = []
    params = processing["params"]
    if params is None:
        lines.append("  processing_params: до этого кадра параметров в журнале нет (запись началась позже смены)")
    else:
        values = ", ".join(f"{name}={params[name]}" for name in PARAMS_VALUE_FIELDS if name in params)
        cause = f"причина {params['cause']}, " if "cause" in params else ""  # журнал до пакета F3 поля не писал
        lines.append(f"  processing_params в силе (seq={params.get('seq')}): {cause}изменено {params.get('changed')}; {values}")
    plan = processing["zoom_plan"]
    if plan is None:
        lines.append("  zoom_plan: записи плана зума для этого кадра нет")
    else:
        lines.append(
            f"  zoom_plan: {plan.get('kind')}/{plan.get('source')}, выборка {plan.get('sampling')}, кроп {plan.get('crop')}, выход {plan.get('output_cells')}, "
            f"шаг чтения {plan.get('read_step_milli')}/1000, зум {plan.get('zoom')}, переключений {plan.get('switches')}"
        )
    lines.extend(f"  zoom_plan_changed на этом кадре: {record.get('from')} -> {record.get('to')} (переключений {record.get('switches')})" for record in processing["zoom_plan_changed"])
    stream = processing["stream_change"]
    if stream is not None:
        record = stream["record"]
        lines.append(f"  ближайшая смена потока: поколение {record.get('generation')}, камера {record.get('camera')}, причина {record.get('cause')}, {stream['distance_ms']:+.1f} мс от кадра")
    return lines
