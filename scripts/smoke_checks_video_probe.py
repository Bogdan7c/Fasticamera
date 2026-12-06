"""Ожидания smoke-сценария ``video-probe`` (denoise 06a): 4K60 HLG10/SDR8 + AudioRecord → MP4."""

from __future__ import annotations

from smoke_checks import _is_number, _report_problem


def check_video_probe(result: dict) -> list[str]:
    """Проверяет сводку ``video-probe`` по полям отчёта."""
    problems, report = _report_problem(result)
    if problems:
        return problems
    mode = report.get("mode")
    if mode not in ("single", "endurance", "ab_power"):
        problems.append(f"неизвестный mode={mode!r}")
        return problems
    if mode == "ab_power":
        ab = report.get("ab_power")
        if not isinstance(ab, dict):
            problems.append("в режиме ab_power нет раздела report.ab_power")
            return problems
        if ab.get("rejection") is not None:
            problems.append(f"A/B замер отклонён: {ab.get('rejection')!r}")
        if not _is_number(ab.get("on_frames_composed")) or ab.get("on_frames_composed", 0) <= 0:
            problems.append(f"в окнах ON нет отправленных кадров ({ab.get('on_frames_composed')!r})")
        return problems

    outcome = report.get("outcome")
    outcome_kind = outcome.get("outcome") if isinstance(outcome, dict) else None
    if outcome_kind not in ("recorded", "recorded_with_drops", "thermal_aborted"):
        problems.append(f"неожиданный исход пробы: {outcome!r}")
    submitted = report.get("frames_submitted_to_surface")
    encoded_v = report.get("video_frames_encoded")
    if not _is_number(submitted) or submitted <= 0:
        problems.append(f"frames_submitted_to_surface={submitted!r}, ожидалось > 0")
    if not _is_number(encoded_v) or encoded_v <= 0:
        problems.append(f"video_frames_encoded={encoded_v!r}, ожидалось > 0")
    if report.get("audio") is True:
        encoded_a = report.get("audio_samples_encoded")
        if not _is_number(encoded_a) or encoded_a <= 0:
            problems.append(f"audio=true, но audio_samples_encoded={encoded_a!r}")
    if report.get("chain_mode") == "unified_video_isp":
        unified = report.get("unified_frames_rendered")
        if not _is_number(unified) or unified <= 0:
            problems.append(f"chain_mode=unified_video_isp, но unified_frames_rendered={unified!r}")
    return problems


def video_probe_notes(result: dict) -> list[str]:
    """Человекочитаемая сводка замеров для оператора после завершения пробы."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    notes: list[str] = []
    mode = report.get("mode")
    if mode == "ab_power":
        ab = report.get("ab_power") or {}
        notes.append(
            f"ab_power: pairs={ab.get('pairs_completed')}, verdict={ab.get('verdict')}, "
            f"delta_ma={ab.get('contribution_ma')}, spread_ma={ab.get('spread_ma')}, "
            f"off_gpu_p50={ab.get('off_gpu_frame_p50_ms')}, on_gpu_p50={ab.get('on_gpu_frame_p50_ms')}"
        )
        return notes
    outcome = (report.get("outcome") or {}).get("outcome")
    diff = report.get("sensor_to_video_pts_diff") or {}
    chain = report.get("chain_mode")
    profile = report.get("video_denoise_profile")
    unified = report.get("unified_frames_rendered")
    chain_suffix = f", chain={chain}, profile={profile}, unified={unified}" if chain is not None else ""
    notes.append(
        f"video-probe ({mode}, {report.get('format')}, {report.get('width')}x{report.get('height')}@{report.get('fps')}): "
        f"outcome={outcome}, submitted={report.get('frames_submitted_to_surface')}, "
        f"encoded_v={report.get('video_frames_encoded')}, encoded_a={report.get('audio_samples_encoded')}, "
        f"drops={report.get('dropped_frames_total')}, pts_max_diff_us={diff.get('max_abs_diff_us')}{chain_suffix}"
    )
    if report.get("output_path"):
        notes.append(f"MP4 на телефоне (pull): {report['output_path']}")
    return notes
