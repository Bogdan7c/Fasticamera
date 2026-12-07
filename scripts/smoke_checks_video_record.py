"""Ожидания smoke-сценариев приёмки видеозаписи сессии 02 (`video-record-*`)."""

from __future__ import annotations

from smoke_checks import _is_number, _report_problem


def check_video_record_core(result: dict) -> list[str]:
    """Проверяет сводку сценариев ``video-record-matrix|pause-still|interrupt|sound-check``."""
    problems, report = _report_problem(result)
    if problems:
        return problems

    kind = report.get("kind")
    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария {kind}: {violations!r}")

    if kind == "video-record-matrix":
        total = report.get("combos_total")
        passed = report.get("combos_passed")
        failed = report.get("combos_failed")
        if total != 26 or passed != 26 or failed != 0:
            problems.append(
                f"матрица кодеков: total={total!r}, passed={passed!r}, failed={failed!r} (ожидалось 26/26/0)"
            )
        return problems

    cpu_copies = report.get("cpu_video_frame_copies")
    if cpu_copies != 0:
        problems.append(f"cpu_video_frame_copies={cpu_copies!r}, ожидалось 0")
    encoded_v = report.get("encoded_video_frames")
    if not _is_number(encoded_v) or encoded_v <= 0:
        problems.append(f"encoded_video_frames={encoded_v!r}, ожидалось > 0")
    size_bytes = report.get("file_size_bytes")
    if not _is_number(size_bytes) or size_bytes <= 0:
        problems.append(f"file_size_bytes={size_bytes!r}, ожидалось > 0")

    if kind == "video-record-pause-still":
        if not report.get("heif_still_uri"):
            problems.append("нет heif_still_uri для фото во время видео")
        if not report.get("jpeg_still_uri"):
            problems.append("нет jpeg_still_uri для JPEG-фото во время видео")
    elif kind == "video-record-interrupt":
        if report.get("interrupt_stop_reason") != "lifecycle_interrupted":
            problems.append(
                f"interrupt_stop_reason={report.get('interrupt_stop_reason')!r}, "
                "ожидалось 'lifecycle_interrupted'"
            )
    elif kind == "video-record-sound-check":
        during = report.get("haptic_during_recording")
        during_outcome = during.get("outcome") if isinstance(during, dict) else during
        after = report.get("haptic_after_stop")
        after_outcome = after.get("outcome") if isinstance(after, dict) else after
        if during_outcome != "suppressed_by_recording":
            problems.append(
                f"haptic_during_recording={during!r}, "
                "ожидалось 'suppressed_by_recording'"
            )
        if after_outcome == "suppressed_by_recording":
            problems.append("haptic_after_stop остался 'suppressed_by_recording' после остановки записи")
    elif kind == "video-color-profiles":
        total = report.get("clips_total")
        passed = report.get("clips_passed")
        failed = report.get("clips_failed")
        if total != 4 or passed != 4 or failed != 0:
            problems.append(
                f"профили цвета: total={total!r}, passed={passed!r}, failed={failed!r} (ожидалось 4/4/0)"
            )
        if report.get("view_assist_verified") is not True:
            problems.append(f"view_assist_verified={report.get('view_assist_verified')!r}, ожидалось True")
    else:
        problems.append(f"неизвестный kind={kind!r}")

    return problems


def check_video_color_profiles(result: dict) -> list[str]:
    """Проверяет сводку сценария ``video-color-profiles`` (сессия 03)."""
    problems, report = _report_problem(result)
    if problems:
        return problems
    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария video-color-profiles: {violations!r}")
    cpu_copies = report.get("cpu_video_frame_copies")
    if cpu_copies != 0:
        problems.append(f"cpu_video_frame_copies={cpu_copies!r}, ожидалось 0")
    total = report.get("clips_total")
    passed = report.get("clips_passed")
    failed = report.get("clips_failed")
    if total != 4 or passed != 4 or failed != 0:
        problems.append(f"клипы профилей цвета: total={total!r}, passed={passed!r}, failed={failed!r} (ожидалось 4/4/0)")
    if report.get("view_assist_verified") is not True:
        problems.append(f"view_assist_verified={report.get('view_assist_verified')!r}, ожидалось True")
    return problems


def video_color_profiles_notes(result: dict) -> list[str]:
    """Человекочитаемая сводка результата ``video-color-profiles``."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    notes = [
        f"video-color-profiles: clips={report.get('clips_passed')}/{report.get('clips_total')}, "
        f"view_assist_verified={report.get('view_assist_verified')}, "
        f"cpu_copies={report.get('cpu_video_frame_copies')}"
    ]
    for clip in report.get("clips") or []:
        if isinstance(clip, dict):
            notes.append(
                f"  {clip.get('label')}: color={clip.get('color')}, assist={clip.get('view_assist')}, "
                f"frames={clip.get('encoded_video_frames')}, bytes={clip.get('file_size_bytes')}, "
                f"path={clip.get('file_path')}"
            )
    return notes


def check_video_audio_profiles(result: dict) -> list[str]:
    """Проверяет сводку сценариев ``video-audio-profiles`` и ``video-audio-clap`` (сессия 04)."""
    problems, report = _report_problem(result)
    if problems:
        return problems
    kind = report.get("kind")
    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария {kind}: {violations!r}")
    cpu_copies = report.get("cpu_video_frame_copies")
    if cpu_copies != 0:
        problems.append(f"cpu_video_frame_copies={cpu_copies!r}, ожидалось 0")
    if report.get("bluetooth_sco_activated_unexpectedly") is True:
        problems.append("включился Bluetooth SCO при встроенном/USB-микрофоне (нарушение VD13)")
    expected_clips = 2 if kind == "video-audio-clap" else 4
    total = report.get("clips_total")
    passed = report.get("clips_passed")
    failed = report.get("clips_failed")
    if total != expected_clips or passed != expected_clips or failed != 0:
        problems.append(
            f"аудио-профили ({kind}): total={total!r}, passed={passed!r}, failed={failed!r} "
            f"(ожидалось {expected_clips}/{expected_clips}/0)"
        )
    return problems


def video_audio_profiles_notes(result: dict) -> list[str]:
    """Человекочитаемая сводка результата ``video-audio-profiles|clap``."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    notes = [
        f"{report.get('kind')}: clips={report.get('clips_passed')}/{report.get('clips_total')}, "
        f"cpu_copies={report.get('cpu_video_frame_copies')}, "
        f"unexpected_sco={report.get('bluetooth_sco_activated_unexpectedly')}"
    ]
    for clip in report.get("clips") or []:
        if isinstance(clip, dict):
            notes.append(
                f"  {clip.get('label')}: backend={clip.get('actual_backend')}, container={clip.get('container')}, "
                f"src={clip.get('requested_source')}->{clip.get('actual_source')} "
                f"(fallback={clip.get('fell_back_to_built_in')}, hfp_warn={clip.get('bluetooth_hfp_warning')}), "
                f"a2dp={clip.get('a2dp_before')}/{clip.get('a2dp_during')}/{clip.get('a2dp_after')}, "
                f"sco={clip.get('bluetooth_sco_on')}, ts_ok={clip.get('timestamps_available')}, "
                f"bytes={clip.get('file_size_bytes')}, path={clip.get('file_path')}"
            )
    return notes


def check_video_storage_otg(result: dict) -> list[str]:
    """Проверяет сводку сценария ``video-storage-otg`` (сессия 05)."""
    problems, report = _report_problem(result)
    if problems:
        return problems
    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария video-storage-otg: {violations!r}")
    if report.get("cpu_video_frame_copies") != 0:
        problems.append(
            f"cpu_video_frame_copies={report.get('cpu_video_frame_copies')!r}, ожидалось 0"
        )
    if report.get("usb_otg_unavailable_rejected") is not True:
        problems.append("префлайт при отсутствующем USB OTG не отклонил старт (VD15)")

    expected_clips = 5 if report.get("usb_otg_tested") is True else 2
    total = report.get("clips_total")
    passed = report.get("clips_passed")
    failed = report.get("clips_failed")
    if total != expected_clips or passed != expected_clips or failed != 0:
        problems.append(
            f"клипы video-storage-otg: total={total!r}, passed={passed!r}, failed={failed!r} "
            f"(ожидалось {expected_clips}/{expected_clips}/0)"
        )
    return problems


def video_storage_otg_notes(result: dict) -> list[str]:
    """Человекочитаемая сводка результата ``video-storage-otg``."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    notes = [
        f"video-storage-otg: rejected_missing_usb={report.get('usb_otg_unavailable_rejected')}, "
        f"usb_tested={report.get('usb_otg_tested')} ({report.get('usb_otg_status')}), "
        f"clips={report.get('clips_passed')}/{report.get('clips_total')}, "
        f"cpu_copies={report.get('cpu_video_frame_copies')}"
    ]
    for clip in report.get("clips") or []:
        if isinstance(clip, dict):
            notes.append(
                f"  {clip.get('label')}: dest={clip.get('destination')}, muxer={clip.get('muxer')}, "
                f"uri={clip.get('media_uri')}, bytes={clip.get('file_size_bytes')}, "
                f"v={clip.get('encoded_video_frames')}, a={clip.get('encoded_audio_frames')}, "
                f"space_ok={clip.get('space_estimate_ok')} (free={clip.get('space_free_bytes')}, "
                f"rem_s={clip.get('space_remaining_seconds')})"
            )
    return notes


def video_record_core_notes(result: dict) -> list[str]:
    """Человекочитаемая сводка результата ``video-record-*``."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    kind = report.get("kind")
    if kind == "video-record-matrix":
        return [
            f"video-record-matrix: total={report.get('combos_total')}, "
            f"passed={report.get('combos_passed')}, failed={report.get('combos_failed')}"
        ]
    notes = [
        f"{kind}: duration_us={report.get('recorded_duration_us')}, "
        f"encoded_v={report.get('encoded_video_frames')}, "
        f"lost={report.get('camera_lost_frames')}, "
        f"busy_drops={report.get('encoder_busy_drops')}, "
        f"cpu_copies={report.get('cpu_video_frame_copies')}, "
        f"bytes={report.get('file_size_bytes')}"
    ]
    if report.get("file_path"):
        notes.append(f"файл видео: {report['file_path']}")
    if report.get("heif_still_uri") or report.get("jpeg_still_uri"):
        notes.append(
            f"stills: heif={report.get('heif_still_uri')} ({report.get('heif_still_dimensions')}), "
            f"jpeg={report.get('jpeg_still_uri')} ({report.get('jpeg_still_dimensions')})"
        )
    if report.get("interrupt_stop_reason") is not None:
        notes.append(f"interrupt_stop_reason={report.get('interrupt_stop_reason')}")
    if report.get("haptic_during_recording") is not None:
        notes.append(
            f"haptics: during={report.get('haptic_during_recording')}, "
            f"after={report.get('haptic_after_stop')}"
        )
    return notes
