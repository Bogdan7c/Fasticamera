"""Ожидания smoke-сценария сессии 09 (`video-dual-cam`)."""

from __future__ import annotations

from smoke_checks import _report_problem


def check_video_dual_cam(result: dict) -> list[str]:
    """Проверяет сводку сценария ``video-dual-cam`` (Dual-Cam PiP в 1 файл, холодный 0.6×↔1× и нулевые утечки)."""
    problems, report = _report_problem(result)
    if problems:
        return problems

    kind = report.get("kind")
    if kind != "video-dual-cam":
        problems.append(f"неизвестный kind={kind!r}")
        return problems

    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария {kind}: {violations!r}")

    for field, expected in [
        ("cpu_video_frame_copies", 0),
        ("primary_leaked_leases", 0),
        ("primary_frames_leaked", 0),
        ("secondary_leaked_leases", 0),
        ("secondary_frames_leaked", 0),
        ("secondary_leases_leaked_on_teardown", 0),
        ("dual_cam_open_count", 1),
        ("standby_promotions", 0),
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

    for key in (
        "secondary_frames_imported",
        "secondary_frames_rendered",
        "secondary_reused_ticks",
        "pip_frames_composed_encoder",
        "secondary_frames_during_rear_switch",
    ):
        val = report.get(key)
        if not isinstance(val, int) or val <= 0:
            problems.append(f"{key}={val!r}, ожидалось > 0")

    if report.get("saw_ultrawide_during_dual_cam") is not True:
        problems.append(f"saw_ultrawide_during_dual_cam={report.get('saw_ultrawide_during_dual_cam')!r}, ожидалось True")

    return problems


def video_dual_cam_notes(result: dict) -> list[str]:
    """Читаемая сводка прогона ``video-dual-cam``."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    return [
        f"video-dual-cam: clips={report.get('clips_passed')}/{report.get('clips_total')}, "
        f"open_count={report.get('dual_cam_open_count')}, "
        f"sec_rendered={report.get('secondary_frames_rendered')}, "
        f"sec_reused={report.get('secondary_reused_ticks')}, "
        f"lut_bakes={report.get('secondary_lut_bakes')}, "
        f"sec_gpu_us={report.get('secondary_isp_gpu_us_last')}, "
        f"pip_enc={report.get('pip_frames_composed_encoder')}, "
        f"sec_during_switch={report.get('secondary_frames_during_rear_switch')}, "
        f"leaked=({report.get('primary_leaked_leases')}, {report.get('secondary_leaked_leases')}, teardown={report.get('secondary_leases_leaked_on_teardown')})"
    ]
