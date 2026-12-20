"""Команда ``at``: время в видеофайле → пакет → подача → кадр камеры → все записи этого кадра (+ кадр в PNG).

Цепочка строится явными записями (см. ``flight_recorder_timeline``); неоднозначность и обрыв цепочки
не угадываются, а выводятся громко в ``problems`` (код выхода 1).

У журнала сцены (схема 2) видеофайла нет, времени в нём — тоже: кадр задаётся номером камеры (``--seq``,
``locate_frame_by_seq``); у видео ``--seq`` тоже работает и находит кадр без пакета.
"""

from __future__ import annotations

from pathlib import Path

from flight_recorder_config import Thresholds
from flight_recorder_frame_fate import fate_section_of_frame, render_fate_lines
from flight_recorder_log import Journal, int_field
from flight_recorder_scene_switch import describe_unanswered_frame
from flight_recorder_timeline import (
    LINK_AMBIGUOUS,
    LINK_NO_SUBMIT,
    PresentTimingCensus,
    PresentVerdict,
    Timeline,
    census_untimed_presents,
)
from flight_recorder_speed import SpeedIndex
from flight_recorder_speed_at import render_speed_lines, speed_section_of_frame
from flight_recorder_denoise import DenoiseIndex
from flight_recorder_denoise_at import denoise_section_of_frame, processing_section_of_frame
from flight_recorder_denoise_at import render_denoise_lines
from flight_recorder_exposure import ThreeAIndex
from flight_recorder_exposure_at import (
    exposure_section_of_frame,
    focus_section_of_frame,
    render_exposure_lines,
    render_focus_lines,
    render_white_lines,
    white_section_of_frame,
)
from flight_recorder_stab import StabIndex
from flight_recorder_stab_at import render_stab_lines, stab_section_of_frame
from flight_recorder_zones import digest, parse_summary
from flight_recorder_zones_render import render_digest_lines
from flight_recorder_video import (
    VideoToolError,
    extract_frame_png,
    find_frame_index,
    probe_frame_pts_us,
)

# Запас на округление введённого времени (секунды с 6 знаками = микросекунды).
INPUT_ROUNDING_TOLERANCE_US = 1


def _empty_result(journal: Journal, window_ms: float) -> dict:
    """Пустой ответ ``at``: общий вид и для поиска по времени файла, и для поиска по номеру кадра."""
    return {
        "file_time_s": None,
        "file_time_us": None,
        "requested_seq": None,
        "packet": None,
        "submit": None,
        "frame": None,
        "records": {},
        "window": {"half_width_ms": window_ms, "center": None, "events": [], "actions": []},
        "problems": [],
        "frame_png": None,
        "warnings": list(journal.warnings),
    }


def locate_frame(journal: Journal, timeline: Timeline, thresholds: Thresholds, file_time_s: float, window_ms: float) -> dict:
    """Всё, что известно о кадре, который на ``file_time_s`` на экране плеера."""
    file_time_us = round(file_time_s * 1_000_000)
    result = _empty_result(journal, window_ms)
    result["file_time_s"] = file_time_s
    result["file_time_us"] = file_time_us
    if journal.is_scene:
        result["problems"].append("журнал сцены: видеофайла и времени в нём нет, кадр задаётся номером камеры (--seq N)")
        return result
    packet = timeline.packet_at_file_time(file_time_us, INPUT_ROUNDING_TOLERANCE_US)
    if packet is None:
        result["problems"].append(f"в журнале нет видеопакета на {file_time_s:.6f} с (раньше первого пакета или после конца видео)")
        return result
    result["packet"] = packet
    link = timeline.link_of(packet)
    if link.status == LINK_NO_SUBMIT:
        result["problems"].append(f"у пакета raw_pts_us={packet['raw_pts_us']} нет подачи в кодер: до кадра камеры связь не дойти")
        return _with_window(journal, timeline, result, window_ms, center_ns=packet["t"])
    if link.status == LINK_AMBIGUOUS:
        pts_list = ", ".join(str(candidate.get("pts_ns")) for candidate in link.candidates)
        result["problems"].append(
            f"НЕОДНОЗНАЧНО: пакет raw_pts_us={packet['raw_pts_us']} подходит к нескольким подачам (pts_ns: {pts_list}); кадр не выбран"
        )
        return _with_window(journal, timeline, result, window_ms, center_ns=packet["t"])
    submit = link.submit
    result["submit"] = submit
    sensor_ns = int_field(submit, "sensor_ns")
    frame = None if sensor_ns is None else timeline.frame(sensor_ns)
    if frame is None:
        result["problems"].append(f"подача pts_ns={submit.get('pts_ns')} не связана с кадром камеры (нет sensor_ns)")
        return _with_window(journal, timeline, result, window_ms, center_ns=packet["t"])
    _describe_frame(journal, timeline, thresholds, result, frame, submit)
    return _with_window(journal, timeline, result, window_ms, center_ns=frame.sensor_ns)


def locate_frame_by_seq(journal: Journal, timeline: Timeline, thresholds: Thresholds, seq: int, window_ms: float) -> dict:
    """Всё, что известно о кадре камеры с номером ``seq``: журнал сцены (видеофайла нет) или видео без пакета.

    Подача в кодер берётся, если у кадра она одна принятая; у сцены её нет, и раздел «Speed & Encoder» не строится.
    """
    result = _empty_result(journal, window_ms)
    result["requested_seq"] = seq
    sensor_ns = timeline.seq_to_sensor_ns.get(seq)
    frame = None if sensor_ns is None else timeline.frame(sensor_ns)
    if frame is None:
        reason = describe_unanswered_frame(journal, seq)  # журнал сцены: номер на стыке потоков, кадра не было
        result["problems"].append(f"в журнале нет кадра камеры с seq={seq} (записи camera_frame нет)" + ("" if reason is None else f": {reason}"))
        return result
    queued = [submit for submit in frame.submits if submit.get("outcome") == "queued"]
    submit = queued[0] if len(queued) == 1 else None
    result["submit"] = submit
    _describe_frame(journal, timeline, thresholds, result, frame, submit)
    return _with_window(journal, timeline, result, window_ms, center_ns=frame.sensor_ns)


def _describe_frame(journal: Journal, timeline: Timeline, thresholds: Thresholds, result: dict, frame, submit: dict | None) -> None:
    """Кладёт в ``result`` кадр и все его записи; ``submit`` — подача в кодер или ``None`` (сцена: кодера нет)."""
    census = census_untimed_presents(journal)
    denoise_index = DenoiseIndex(journal)
    three_a_index = ThreeAIndex(journal)
    result["frame"] = {"seq": frame.seq, "sensor_ns": frame.sensor_ns, "submit_kind": None if submit is None else submit.get("kind")}
    result["records"] = {
        "camera_frame": frame.camera_frame,
        "video_step": frame.video_steps,
        "video_step_gpu": frame.video_step_gpus,
        "encoder_submit": frame.submits,
        "muxer_packet": [] if submit is None else timeline.packets_of_submit.get(id(submit), []),
        "fate": fate_section_of_frame(journal, frame.seq, frame.sensor_ns),
        "screen": [_tick_with_present(timeline, census, tick) for tick in frame.shown_ticks],
        "shader_summary": _summary_digests(frame.shader_summaries, result["warnings"]),
        "speed_encoder": None
        if submit is None
        else speed_section_of_frame(SpeedIndex(journal, timeline, thresholds), frame, submit, result["problems"]),
        "stabilization": stab_section_of_frame(StabIndex(journal), frame, thresholds),
        "denoise": denoise_section_of_frame(denoise_index, frame, thresholds),
        "processing": processing_section_of_frame(denoise_index, frame),
        "exposure": exposure_section_of_frame(three_a_index, frame, thresholds),
        "white": white_section_of_frame(three_a_index, frame, thresholds),
        "focus": focus_section_of_frame(three_a_index, frame, thresholds),
    }
    if frame.camera_frame is None:
        result["problems"].append("записи camera_frame для этого кадра нет")


def _summary_digests(records: list[dict], warnings: list[str]) -> list[dict]:
    """Итоги сводок шейдеров кадра (суммы, доли, средние); нечитаемая сводка — предупреждение, а не молчание."""
    digests = []
    for record in records:
        parsed = parse_summary(record)
        if isinstance(parsed, str):
            warnings.append(f"сводка шейдера {record.get('stage')} seq={record.get('seq')} не разобрана: {parsed}")
        else:
            digests.append(digest(parsed))
    return digests


def _tick_with_present(timeline: Timeline, census: PresentTimingCensus, tick: dict) -> dict:
    """Тик, запись времени его показа (если пришла) и вердикт: был ли показ отброшен композитором."""
    return {"tick": tick, "presented": timeline.present_of_tick(tick), "present_verdict": str(census.verdict_of(tick))}


def _with_window(journal: Journal, timeline: Timeline, result: dict, window_ms: float, center_ns: int) -> dict:
    """События и действия около кадра: по времени ``t`` (оно в масштабе времени сенсора) и по прямой ссылке на кадр."""
    half_ns = int(window_ms * 1_000_000)
    frame = result["frame"]
    window = result["window"]
    window["center"] = center_ns
    for record in journal.records:
        kind = record.get("k")
        if kind not in ("event", "action"):
            continue
        near = abs(record["t"] - center_ns) <= half_ns
        linked = frame is not None and timeline.sensor_ns_of(record) == frame["sensor_ns"]
        if near or linked:
            entry = {**record, "linked_to_frame": linked}
            window["events" if kind == "event" else "actions"].append(entry)
    return result


def attach_frame_png(result: dict, video: Path, output_png: Path, tolerance_us: int) -> None:
    """Вынимает кадр, чей pts в файле равен ``file_pts_us`` найденного пакета. Сбой — в ``problems``, а не молча."""
    packet = result["packet"]
    if packet is None:
        result["problems"].append("кадр из видео не вынут: пакет не найден")
        return
    try:
        frame_pts = probe_frame_pts_us(video)
        index = find_frame_index(frame_pts, int(packet["file_pts_us"]), tolerance_us)
        if index is None:
            result["problems"].append(
                f"в видео нет единственного кадра с pts={packet['file_pts_us']} мкс (допуск {tolerance_us} мкс): журнал и файл не сходятся"
            )
            return
        extract_frame_png(video, index, output_png)
    except VideoToolError as error:
        result["problems"].append(f"кадр из видео не вынут: {error}")
        return
    result["frame_png"] = str(output_png)
    result["frame_index_in_video"] = index


def _brief(record: dict | None, keys: tuple[str, ...]) -> str:
    if record is None:
        return "нет"
    return " ".join(f"{key}={record[key]}" for key in keys if key in record)


def render_at_text(result: dict, journal: Journal) -> str:
    lines: list[str] = []
    packet = result["packet"]
    if result["requested_seq"] is not None:
        lines.append(f"Кадр камеры seq={result['requested_seq']}" + (" (журнал сцены: видеофайла и времени в файле нет)" if journal.is_scene else ""))
    elif result["file_time_s"] is not None:
        lines.append(f"Время в файле {result['file_time_s']:.6f} с ({result['file_time_us']} мкс)")
    if packet is not None:
        lines.append(
            f"Пакет: file_pts_us={packet['file_pts_us']} raw_pts_us={packet['raw_pts_us']} "
            f"size={packet.get('size_bytes', '?')} key={packet.get('key_frame', '?')}"
        )
    submit = result["submit"]
    if submit is not None:
        lines.append(f"Подача: pts_ns={submit.get('pts_ns')} kind={submit.get('kind')} outcome={submit.get('outcome')}")
    frame = result["frame"]
    if frame is not None:
        lines.append(f"Кадр: seq={frame['seq']} sensor_ns={frame['sensor_ns']}")
        records = result["records"]
        lines.append("  camera_frame: " + _brief(records["camera_frame"], ("frame_number", "exposure_ns", "iso", "frame_duration_ns", "meta", "missing_reason")))
        for step in records["video_step"]:
            lines.append("  video_step: " + _brief(step, ("slot", "route", "wait_ns", "cpu_ns", "outcome")))
        for gpu in records["video_step_gpu"]:
            lines.append("  video_step_gpu: " + _brief(gpu, ("slot", "gpu_total_ns", "denoise_align_ns", "isp_warp_ns", "encoder_compose_ns")))
        lines.extend(render_fate_lines(records.get("fate")))
        for entry in records["screen"]:
            tick, presented = entry["tick"], entry["presented"]
            text = f"  экран: тик {tick.get('tick')} {tick.get('outcome')} present_id={tick.get('present_id')}"
            if presented is not None:
                text += f" actual_ns={presented.get('actual_ns')} desired_ns={presented.get('desired_ns', '-')}"
            elif entry["present_verdict"] == PresentVerdict.DROPPED_BY_COMPOSITOR:
                text += " ОТБРОШЕН КОМПОЗИТОРОМ: кадр отдан экрану, но SurfaceFlinger его не показал (времени показа нет, соседние показы в одном такте)"
            elif entry["present_verdict"] == PresentVerdict.UNKNOWN:
                text += " времени показа от драйвера нет: показан ли кадр — неизвестно"
            lines.append(text)
        if not records["screen"]:
            lines.append("  экран: этот кадр ни на одном тике не показан")
        lines.extend(render_digest_lines(records["shader_summary"]))
        lines.extend(render_speed_lines(records.get("speed_encoder")))
        lines.extend(render_stab_lines(records.get("stabilization")))
        lines.extend(render_denoise_lines(records.get("denoise"), records.get("processing")))
        lines.extend(render_exposure_lines(records.get("exposure")))
        lines.extend(render_white_lines(records.get("white")))
        lines.extend(render_focus_lines(records.get("focus")))
    window = result["window"]
    if window["center"] is not None:
        lines.append(f"События/действия в окне ±{window['half_width_ms']:g} мс вокруг кадра:")
        entries = [*window["events"], *window["actions"]]
        for entry in sorted(entries, key=lambda e: e["t"]):
            seconds = journal.journal_seconds(entry["t"])
            name = entry.get("event") or entry.get("action")
            details = " ".join(f"{k}={v}" for k, v in entry.items() if k not in ("k", "t", "event", "action", "linked_to_frame"))
            marker = " [про этот кадр]" if entry["linked_to_frame"] else ""
            lines.append(f"  j{'' if seconds is None else f'{seconds:+.3f}'} {entry['k']}:{name} {details}{marker}".rstrip())
        if not entries:
            lines.append("  нет")
    if result["frame_png"]:
        lines.append(f"Картинка файла на этом времени (по pts пакета, от связи журнала не зависит): {result['frame_png']}")
    lines.extend(f"ПРОБЛЕМА: {problem}" for problem in result["problems"])
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in result["warnings"])
    return "\n".join(lines)
