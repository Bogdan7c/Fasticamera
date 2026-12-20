"""Команда ``summary``: короткая сводка журнала (что за запись, сколько чего, были ли потери и обрыв)."""

from __future__ import annotations

from datetime import datetime, timezone

from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_scene_switch import render_scene_with_streams_lines, scene_summary_with_streams
from flight_recorder_battery_current import battery_current_summary, render_battery_current_lines
from flight_recorder_config import Thresholds
from flight_recorder_denoise_summary import denoise_summary, render_denoise_lines
from flight_recorder_discard import discard_summary, render_discard_lines
from flight_recorder_exposure_summary import render_three_a_lines, three_a_summary
from flight_recorder_lan_share import lan_share_summary, render_lan_share_lines
from flight_recorder_speed_summary import render_speed_power_lines, speed_power_summary
from flight_recorder_stab_summary import render_stab_lines, stab_summary
from flight_recorder_timeline import census_untimed_presents


def _rate_per_second(journal: Journal, records: list[dict]) -> float | None:
    """Частота по записям: (n-1) интервалов на размах времени ``t``; меньше двух записей — частоты нет."""
    times = sorted(r["t"] for r in records)
    if len(times) < 2 or times[-1] == times[0]:
        return None
    return (len(times) - 1) / ((times[-1] - times[0]) / 1e9)


def _recording_records(journal: Journal, kind: str, **match: str) -> list[dict]:
    """Записи вида ``kind`` после начала записи видео (предыстория в частоты не входит)."""
    return [
        r
        for r in journal.records
        if r.get("k") == kind and not journal.is_prehistory(r) and all(r.get(k) == v for k, v in match.items())
    ]


def _duration_seconds(journal: Journal) -> float | None:
    started = journal.started_ns
    if started is None:
        return None
    ended = int_field(journal.footer or {}, "ended_ns")
    if ended is None and journal.records:
        ended = max(r["t"] for r in journal.records)
    return None if ended is None else (ended - started) / 1e9


def _brief_header(header: dict) -> dict:
    video = header.get("video") if isinstance(header.get("video"), dict) else {}
    app = header.get("app") if isinstance(header.get("app"), dict) else {}
    device = header.get("device") if isinstance(header.get("device"), dict) else {}
    started_unix_ms = int_field(header, "started_unix_ms")
    started_at = None
    if started_unix_ms is not None:
        started_at = datetime.fromtimestamp(started_unix_ms / 1000, tz=timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")
    return {
        "app": f"{app.get('version', '?')} ({app.get('build_type', '?')})",
        "device": device.get("model", "?"),
        "mode": header.get("mode", "?"),
        "video_file": video.get("file_name", "?"),
        "container": video.get("container", "?"),
        "muxer_backend": video.get("muxer_backend", "?"),
        "format": f"{video.get('width', '?')}x{video.get('height', '?')}@{video.get('fps', '?')} "
        f"{video.get('codec', '?')} {video.get('dynamic_range', '?')}",
        "stabilization": video.get("stabilization", "?"),
        "layers": header.get("layers", []),
        "summary_grid": _summary_grid(header),
        "started_at": started_at,
        "prehistory_records": header.get("prehistory_records"),
    }


def _summary_grid(header: dict) -> str | None:
    """Сетка зон сводок шейдеров из заголовка ("4x4"); у журналов до сессии 01a поля нет — ``None``."""
    grid = header.get("summary_grid")
    if not isinstance(grid, dict):
        return None
    columns, rows = int_field(grid, "columns"), int_field(grid, "rows")
    return None if columns is None or rows is None else f"{columns}x{rows}"


def _summaries_by_stage(journal: Journal) -> dict[str, int]:
    """Сколько сводок шейдеров у каждой стадии (стадии и поля могут быть неизвестны инструменту — считаем все)."""
    return _name_counts(journal, "shader_summary", "stage")


def _name_counts(journal: Journal, kind: str, name_field: str) -> dict[str, int]:
    counts: dict[str, int] = {}
    for record in journal.records:
        if record.get("k") == kind:
            name = str_field(record, name_field) or "?"
            counts[name] = counts.get(name, 0) + 1
    return dict(sorted(counts.items(), key=lambda item: (-item[1], item[0])))


def _records_lost(journal: Journal) -> dict:
    footer_value = int_field(journal.footer or {}, "records_lost")
    reported_by_events = sum(
        int_field(r, "count") or 0 for r in journal.records if r.get("k") == "event" and r.get("event") == "journal_records_lost"
    )
    return {"footer": footer_value, "by_events": reported_by_events}


def _present_timing_summary(journal: Journal) -> dict:
    """Показы без времени от драйвера: сколько из скольких, сколько отброшено композитором, сколько хвоста не считано."""
    census = census_untimed_presents(journal)
    return {
        "shown_total": census.shown_total,
        "unknown": len(census.unknown),
        "dropped_by_compositor": len(census.dropped),
        "not_yet_drained": census.not_yet_drained,
    }


def build_summary(
    journal: Journal, thresholds: Thresholds, denoiser_report: dict | None = None, three_a_report: dict | None = None, *, compare_three_a: bool = False
) -> dict:
    """Сводка в виде словаря (из него делается и текст, и ``--json``).

    ``denoiser_report`` — раздел ``denoiser`` отчёта ``video-budget`` (``--video-budget``): по нему сверяются счётчики шумодава.
    ``three_a_report`` — его раздел ``three_a`` (счётчики автоматики экспозиции, белого и фокуса); ``compare_three_a`` — задан ли отчёт
    вообще: без раздела в заданном отчёте сверка называет причину (``not_compared``), без отчёта её нет.
    """
    submits = _recording_records(journal, "encoder_submit")
    packets = _recording_records(journal, "muxer_packet", track="video", outcome="written")
    frames = _recording_records(journal, "camera_frame")
    ticks = _recording_records(journal, "screen_tick")
    prehistory = sum(1 for r in journal.records if journal.is_prehistory(r))
    return {
        "file": str(journal.path),
        "header": _brief_header(journal.header),
        "duration_s": _duration_seconds(journal),
        "complete": journal.is_complete,
        "warnings": list(journal.warnings),
        "records": sum(journal.kind_counts().values()),
        "prehistory_records": prehistory,
        "counts": dict(sorted(journal.kind_counts().items())),
        "unknown_kinds": dict(journal.unknown_kinds()),
        "records_lost": _records_lost(journal),
        "rates_per_s": {
            "camera_frame": _rate_per_second(journal, frames),
            "encoder_submit": _rate_per_second(journal, submits),
            "muxer_packet_video": _rate_per_second(journal, packets),
        },
        "submit_outcomes": _count_values(submits, "outcome"),
        "screen_tick_outcomes": _count_values(ticks, "outcome"),
        "present_timing": _present_timing_summary(journal),
        "shader_summaries": _summaries_by_stage(journal),
        "speed_encoder": speed_power_summary(journal),
        "stabilization": stab_summary(journal),
        "denoise": denoise_summary(journal, thresholds, denoiser_report),
        "three_a": three_a_summary(journal, thresholds, three_a_report, compare=compare_three_a),
        "events": _name_counts(journal, "event", "event"),
        "frame_discarded": discard_summary(journal),
        "lan_share": lan_share_summary(journal),  # раздача сцен по Wi-Fi (sim-05); без событий — None
        "battery_current": battery_current_summary(journal),  # ток и напряжение батареи (доприёмка sim-04); без отсчётов — None
        "actions": _name_counts(journal, "action", "action"),
        "scene": scene_summary_with_streams(journal),  # только у журнала сцены (схема 2); у видео — None
    }


def _count_values(records: list[dict], name: str) -> dict[str, int]:
    counts: dict[str, int] = {}
    for record in records:
        value = str(record.get(name, "?"))
        counts[value] = counts.get(value, 0) + 1
    return dict(sorted(counts.items(), key=lambda item: (-item[1], item[0])))


def _format_counts(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def _format_rate(value: float | None) -> str:
    return "н/д" if value is None else f"{value:.2f}/с"


def _format_present_timing(timing: dict) -> str:
    return (
        f"Показы без времени от драйвера: {timing['unknown']} из {timing['shown_total']} (показан ли кадр — неизвестно); "
        f"отброшено композитором {timing['dropped_by_compositor']}, хвост не считан {timing['not_yet_drained']}"
    )


def _recording_line(summary: dict) -> str:
    """Строка «Запись»: у видео — формат и файл, у сцены видеофайла нет (``mode = scene``), поэтому только вид и слои."""
    header = summary["header"]
    layers = ",".join(header["layers"]) or "только основа"
    if header["mode"] == "scene":
        return f"Запись: сцена (RAW, без видеофайла), слои {layers}"
    return (
        f"Запись: {header['format']} ({header['video_file']}, {header['container']}/{header['muxer_backend']}), "
        f"стаб {header['stabilization']}, слои {layers}"
    )


def render_summary_text(summary: dict) -> str:
    header = summary["header"]
    duration = summary["duration_s"]
    lost = summary["records_lost"]
    lines = [
        f"Журнал: {summary['file']}",
        _recording_line(summary),
        f"Приложение {header['app']}, {header['device']}, начало {header['started_at'] or 'н/д'}",
        f"Длительность: {'н/д' if duration is None else f'{duration:.2f} с'}; "
        f"{'завершён штатно' if summary['complete'] else 'ОБОРВАН'}; записей {summary['records']}"
        f" (предыстория {summary['prehistory_records']})",
        f"Записи по видам: {_format_counts(summary['counts'])}",
        f"Потеряно записей журнала: итог={'н/д' if lost['footer'] is None else lost['footer']}, "
        f"по событиям={lost['by_events']}",
        f"Частоты: камера {_format_rate(summary['rates_per_s']['camera_frame'])}, "
        f"подачи в кодер {_format_rate(summary['rates_per_s']['encoder_submit'])}, "
        f"пакеты видео {_format_rate(summary['rates_per_s']['muxer_packet_video'])}",
        f"Подачи: {_format_counts(summary['submit_outcomes'])}",
        f"Тики экрана: {_format_counts(summary['screen_tick_outcomes'])}",
        _format_present_timing(summary["present_timing"]),
        f"Сетка зон сводок: {header['summary_grid'] or 'н/д (в заголовке нет)'}; "
        f"сводки шейдеров по стадиям: {_format_counts(summary['shader_summaries'])}",
        f"События: {_format_counts(summary['events'])}",
        *render_discard_lines(summary["frame_discarded"]),
        *render_lan_share_lines(summary["lan_share"]),
        *render_battery_current_lines(summary["battery_current"]),
        f"Действия: {_format_counts(summary['actions'])}",
    ]
    lines.extend(render_scene_with_streams_lines(summary["scene"]))
    lines.extend(render_speed_power_lines(summary["speed_encoder"]))
    lines.extend(render_stab_lines(summary["stabilization"]))
    lines.extend(render_denoise_lines(summary["denoise"]))
    lines.extend(render_three_a_lines(summary["three_a"]))
    if summary["unknown_kinds"]:
        lines.append(f"Неизвестные виды записей (посчитаны, разбор не сломан): {_format_counts(summary['unknown_kinds'])}")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in summary["warnings"])
    return "\n".join(lines)
