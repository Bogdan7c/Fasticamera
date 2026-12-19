"""Ожидания smoke-сценария сессии 08 (`video-lens-flip`)."""

from __future__ import annotations

from smoke_checks import _report_problem


def check_video_lens_flip(result: dict) -> list[str]:
    """Проверяет сводку сценария ``video-lens-flip`` (зум, standby, переворот back↔front и Lock Camera)."""
    problems, report = _report_problem(result)
    if problems:
        return problems

    kind = report.get("kind")
    if kind != "video-lens-flip":
        problems.append(f"неизвестный kind={kind!r}")
        return problems

    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария {kind}: {violations!r}")

    for field, expected in [
        ("cpu_video_frame_copies", 0),
        ("leaked_leases", 0),
        ("frames_leaked", 0),
    ]:
        val = report.get(field)
        if val != expected:
            problems.append(f"{field}={val!r}, ожидалось {expected}")

    vvl_errors = report.get("validation_errors")
    vvl_warnings = report.get("validation_warnings")
    if vvl_errors not in (None, 0):
        problems.append(f"validation_errors={vvl_errors!r}, ожидалось 0")
    if vvl_warnings not in (None, 0):
        problems.append(f"validation_warnings={vvl_warnings!r}, ожидалось 0")

    total = report.get("clips_total")
    passed = report.get("clips_passed")
    failed = report.get("clips_failed")
    if total != 2 or passed != 2 or failed != 0:
        problems.append(f"клипы {kind}: total={total!r}, passed={passed!r}, failed={failed!r} (ожидалось 2/2/0)")

    for key in ("warm_promotions", "held_transition_frames", "front_doubled_frames", "lens_locked_rejections"):
        val = report.get(key)
        if not isinstance(val, int) or val <= 0:
            problems.append(f"{key}={val!r}, ожидалось > 0")

    if report.get("front_fps_actual") != 30:
        problems.append(f"front_fps_actual={report.get('front_fps_actual')!r}, ожидалось 30")
    if report.get("back_restored_fps") != 60:
        problems.append(f"back_restored_fps={report.get('back_restored_fps')!r}, ожидалось 60")

    return problems


def video_lens_flip_notes(result: dict) -> list[str]:
    """Читаемая сводка прогона ``video-lens-flip``."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    return [
        f"video-lens-flip: clips={report.get('clips_passed')}/{report.get('clips_total')}, "
        f"warm={report.get('warm_promotions')}, held_blur={report.get('held_transition_frames')}, "
        f"front_doubled={report.get('front_doubled_frames')}, lock_rej={report.get('lens_locked_rejections')}, "
        f"front_fps={report.get('front_fps_actual')}->back_fps={report.get('back_restored_fps')}, "
        f"leaked={report.get('leaked_leases')}"
    ]
