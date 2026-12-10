"""Ожидания smoke-сценариев видеостабилизации сессии 07 (`video-stab-probe`, `video-stab-handheld`)."""

from __future__ import annotations

from smoke_checks import _report_problem


def _parse_summary_item(entry: str) -> dict | None:
    parts = entry.split(":")
    if len(parts) < 5:
        return None
    label, mode = parts[0], parts[1]
    tail_timeouts = None
    degraded = None
    size_bytes = None
    for part in parts[2:]:
        if part.startswith("tail_timeout="):
            try:
                tail_timeouts = int(part.split("=", 1)[1])
            except ValueError:
                tail_timeouts = None
        elif part.startswith("deg="):
            try:
                degraded = int(part.split("=", 1)[1])
            except ValueError:
                degraded = None
        else:
            try:
                size_bytes = int(part)
            except ValueError:
                size_bytes = None
    return {
        "label": label,
        "mode": mode,
        "stop_tail_timeouts": tail_timeouts,
        "stabilizer_degraded_frames": degraded,
        "file_size_bytes": size_bytes,
    }


def _collect_clips(report: dict) -> list[dict]:
    clips = report.get("clips")
    if isinstance(clips, list) and clips:
        return [c for c in clips if isinstance(c, dict)]
    summary = report.get("clips_summary")
    if isinstance(summary, list):
        parsed = []
        for entry in summary:
            if isinstance(entry, str):
                item = _parse_summary_item(entry)
                if item is not None:
                    parsed.append(item)
        return parsed
    return []


def check_video_stab(result: dict) -> list[str]:
    """Проверяет сводку сценариев ``video-stab-probe`` и ``video-stab-handheld``."""
    problems, report = _report_problem(result)
    if problems:
        return problems

    kind = report.get("kind")
    if kind not in ("video-stab-probe", "video-stab-handheld"):
        problems.append(f"неизвестный kind={kind!r}")
        return problems

    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария {kind}: {violations!r}")

    cpu_copies = report.get("cpu_video_frame_copies")
    if cpu_copies != 0:
        problems.append(f"cpu_video_frame_copies={cpu_copies!r}, ожидалось 0")

    leaked_leases = report.get("leaked_leases")
    if leaked_leases != 0:
        problems.append(f"leaked_leases={leaked_leases!r}, ожидалось 0")

    frames_leaked = report.get("frames_leaked")
    if frames_leaked != 0:
        problems.append(f"frames_leaked={frames_leaked!r}, ожидалось 0")

    vvl_errors = report.get("validation_errors")
    vvl_warnings = report.get("validation_warnings")
    if vvl_errors not in (None, 0):
        problems.append(f"validation_errors={vvl_errors!r}, ожидалось 0")
    if vvl_warnings not in (None, 0):
        problems.append(f"validation_warnings={vvl_warnings!r}, ожидалось 0")

    total = report.get("clips_total")
    passed = report.get("clips_passed")
    failed = report.get("clips_failed")
    if total != 5 or passed != 5 or failed != 0:
        problems.append(f"клипы {kind}: total={total!r}, passed={passed!r}, failed={failed!r} (ожидалось 5/5/0)")

    for clip in _collect_clips(report):
        label = clip.get("label")
        mode = clip.get("mode")
        tail_timeouts = clip.get("stop_tail_timeouts")
        degraded = clip.get("stabilizer_degraded_frames")
        size_bytes = clip.get("file_size_bytes")
        if not isinstance(size_bytes, int) or size_bytes <= 0:
            problems.append(f"клип {label}: file_size_bytes={size_bytes!r}, ожидалось > 0")
        # D1: хвост look-ahead дописывают следующие кадры камеры до границы стопа (таймаутов нет).
        if tail_timeouts != 0:
            problems.append(f"клип {label}: stop_tail_timeouts={tail_timeouts!r}, ожидалось 0")
        if mode != "off" and isinstance(degraded, int) and degraded > 5:
            problems.append(f"клип {label}: stabilizer_degraded_frames={degraded!r}, ожидалось <= 5")
        if clip.get("error"):
            problems.append(f"клип {label}: ошибка {clip.get('error')!r}")

    return problems


def video_stab_notes(result: dict) -> list[str]:
    """Человекочитаемая сводка результата ``video-stab-probe`` / ``video-stab-handheld``."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    tails = [
        f"{c.get('label')}:{c.get('stop_tail_timeouts')}(deg={c.get('stabilizer_degraded_frames')})"
        for c in _collect_clips(report)
    ]
    return [
        f"{report.get('kind')}: clips={report.get('clips_passed')}/{report.get('clips_total')}, "
        f"readout={report.get('readout_aspect')}, leaked_leases={report.get('leaked_leases')}, "
        f"cpu_copies={report.get('cpu_video_frame_copies')}, tail_timeouts=[{', '.join(tails)}]"
    ]
