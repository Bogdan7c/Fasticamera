"""Ожидания smoke-сценария ``raw-series`` (denoise 01): серия RAW по плану на телефоне (сборка REC).

Вердикт по правилам судит Rust (``series_recording::scenario_report``); здесь независимая грубая перепроверка строки
результата: серия началась, закрыта как годная, кадры записаны, счётчики потока названы числами. Подробный разбор файлов
серии после ``adb pull`` делает ``raw-series-check`` (``scripts/raw_series_pull.py``).

Счётчики потока за серию — два разных числа:
* ``reader_pool_exhaustions`` — сколько раз reader камеры упёрся в предел пула: кадр задержан, но НЕ потерян;
* ``camera_lost_frames`` — потери камеры (дыры в метках сенсора): ``{"counted": N}``; ``"not_counted"`` у свежей серии
  рекордера быть не должно (счёт недоступен только при аварийном закрытии).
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
    for field in ("frames_written", "frames_skipped", "reader_pool_exhaustions"):
        if not _is_number(series.get(field)):
            problems.append(f"{field}={series.get(field)!r}, ожидалось число")
    if _counted_camera_losses(series) is None:
        problems.append(
            f"camera_lost_frames={series.get('camera_lost_frames')!r}, ожидалось {{\"counted\": число}} (потери камеры не посчитаны)"
        )
    written = series.get("frames_written")
    if _is_number(written) and written <= 0:
        problems.append("в серии нет записанных кадров")
    if not series.get("series_id") or not series.get("directory"):
        problems.append("в отчёте нет id или каталога серии")
    return problems


def _counted_camera_losses(series: dict) -> int | None:
    """Посчитанные потери камеры из ``{"counted": N}``; ``None`` — не посчитаны или поле не того вида."""
    losses = series.get("camera_lost_frames")
    if not isinstance(losses, dict):
        return None
    counted = losses.get("counted")
    return counted if _is_number(counted) else None


def _camera_losses_text(series: dict) -> str:
    """Потери камеры словами: число, если посчитаны, иначе прямо «не считались» (не ноль)."""
    counted = _counted_camera_losses(series)
    return f"потерь камеры {counted}" if counted is not None else "потери камеры не считались"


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
        f"исчерпаний пула {series.get('reader_pool_exhaustions')}, {_camera_losses_text(series)}{fps_text}; "
        f"каталог {series.get('directory')}"
    ]
