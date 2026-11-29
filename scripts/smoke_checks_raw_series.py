"""Ожидания smoke-сценария ``raw-series`` (denoise 01): серия RAW по плану на телефоне (сборка REC).

Вердикт по правилам судит Rust (``series_recording::scenario_report``); здесь независимая грубая перепроверка строки
результата: серия началась, закрыта как годная, кадры записаны, потери названы числами. Подробный разбор файлов серии
после ``adb pull`` делает ``raw-series-check`` (``scripts/raw_series_pull.py``).
"""

from __future__ import annotations

from smoke_checks import _is_number, _report_problem


def check_raw_series(result: dict) -> list[str]:
    """``raw-series``: отказа нет, серия годна, записан хотя бы один кадр, счётчики числами."""
    problems, report = _report_problem(result)
    if problems:
        return problems
    if report.get("refusal"):
        problems.append(f"серия не началась: {report.get('refusal')}")
    series = report.get("series")
    if not isinstance(series, dict):
        problems.append("в отчёте нет раздела series (серия не закончилась или не началась)")
        return problems
    if series.get("usable") is not True:
        problems.append(f"серия не годна: исход {series.get('outcome')!r}")
    for field in ("frames_written", "frames_skipped", "camera_dropped_frames"):
        if not _is_number(series.get(field)):
            problems.append(f"{field}={series.get(field)!r}, ожидалось число")
    written = series.get("frames_written")
    if _is_number(written) and written <= 0:
        problems.append("в серии нет записанных кадров")
    if not series.get("series_id") or not series.get("directory"):
        problems.append("в отчёте нет id или каталога серии")
    return problems


def raw_series_notes(result: dict) -> list[str]:
    """Пояснение к прошедшему сценарию: где лежит серия и сколько в ней кадров."""
    report = result.get("report")
    series = report.get("series") if isinstance(report, dict) else None
    if not isinstance(series, dict):
        return []
    timing = series.get("timing") or {}
    fps = timing.get("frames_per_second")
    fps_text = f", {fps:.1f} к/с по меткам" if _is_number(fps) else ""
    return [
        f"серия {series.get('series_id')}: {series.get('frames_written')} кадров, пропусков {series.get('frames_skipped')}, "
        f"потерь камеры {series.get('camera_dropped_frames')}{fps_text}; каталог {series.get('directory')}"
    ]
