"""Команда ``summary``: короткая сводка журнала (что за запись, сколько чего, были ли потери и обрыв)."""

from __future__ import annotations

from datetime import datetime, timezone

from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_pace import pace_section, render_pace_lines
from flight_recorder_scene_switch import render_scene_with_streams_lines, scene_summary_with_streams
from flight_recorder_battery_current import battery_current_summary, render_battery_current_lines
from flight_recorder_config import Thresholds
from flight_recorder_denoise_summary import denoise_summary, render_denoise_lines
from flight_recorder_discard import discard_summary, render_discard_lines
from flight_recorder_exposure_summary import render_three_a_lines, three_a_summary
from flight_recorder_input_kinds import input_kind_of
from flight_recorder_lan_share import lan_share_summary, render_lan_share_lines
from flight_recorder_losses import HOLE_RANGES_SHOWN, loss_events, loss_text, ordinals_report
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


def _simulator_run(header: dict) -> dict | None:
    """``header.simulator``: прогон симулятора на ПК (кадры из записи, а не с камеры). У журналов телефона блока нет."""
    run = header.get("simulator")
    if not isinstance(run, dict):
        return None
    details = run.get("details")
    return {
        "source": str_field(run, "source") or "?",
        "scene": str_field(run, "scene") or "?",
        "details": [line for line in details if isinstance(line, str)] if isinstance(details, list) else [],
    }


def _simulator_lines(run: dict | None) -> list[str]:
    """Строка сводки о прогоне симулятора; у журнала телефона строк нет."""
    if run is None:
        return []
    details = f": {'; '.join(run['details'])}" if run["details"] else ""
    return [f"прогон симулятора: {run['source']}, сцена {run['scene']}{details}"]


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
        "revision": str_field(app, "revision"),  # ревизия сборки (схема 3, E138); у старых журналов поля нет
        "device": device.get("model", "?"),
        "simulator": _simulator_run(header),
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
    # ``events`` — те же события по одному: со схемы 3 они называют номера ``n`` и кадры потерянных записей (E139).
    return {"footer": footer_value, "by_events": reported_by_events, "events": loss_events(journal)}


def _inputs_summary(journal: Journal) -> dict | None:
    """Сколько записей-входов в журнале по видам (схема 3); у схем 1–2 входов нет — ``None``."""
    if not journal.has_ordinals_and_inputs:
        return None
    counts: dict[str, int] = {}
    for record in journal.records:
        name = input_kind_of(record)
        if name is not None:
            counts[name.text] = counts.get(name.text, 0) + 1
    return {"total": sum(counts.values()), "by_kind": dict(sorted(counts.items()))}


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
        "schema": journal.schema,
        "header": _brief_header(journal.header),
        "duration_s": _duration_seconds(journal),
        "complete": journal.is_complete,
        "warnings": list(journal.warnings),
        "records": sum(journal.kind_counts().values()),
        "prehistory_records": prehistory,
        "counts": dict(sorted(journal.kind_counts().items())),
        "unknown_kinds": dict(journal.unknown_kinds()),
        "records_lost": _records_lost(journal),
        "ordinals": ordinals_report(journal),  # сквозные номера n и их дыры (схема 3); у схем 1–2 — applicable = False
        "inputs": _inputs_summary(journal),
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
        "pace": pace_section(journal),  # «время железа» (sim-11): опоздание и судьба ответов, пропуски; у старых сборок None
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
    """Строка «Запись»: у видео — формат и файл; у сцены (``mode = scene``) и прогона сцены на ПК без записи видео
    (``mode = run``) видеофайла нет, поэтому только вид и слои."""
    header = summary["header"]
    layers = ",".join(header["layers"]) or "только основа"
    if header["mode"] == "scene":
        return f"Запись: сцена (RAW, без видеофайла), слои {layers}"
    if header["mode"] == "run":
        return f"Запись: прогон сцены на ПК (без видеофайла), слои {layers}"
    return (
        f"Запись: {header['format']} ({header['video_file']}, {header['container']}/{header['muxer_backend']}), "
        f"стаб {header['stabilization']}, слои {layers}"
    )


def _render_ordinals_lines(ordinals: dict) -> list[str]:
    """Строки про сквозные номера ``n``: диапазон и дыры (каждая дыра — потерянная запись)."""
    if not ordinals["applicable"]:
        return []
    holes = ordinals["holes"]
    shown = ", ".join(f"{first}..{last}" if first != last else str(first) for first, last in ordinals["hole_ranges"])
    more = "" if ordinals["hole_range_count"] <= HOLE_RANGES_SHOWN else f" и ещё {ordinals['hole_range_count'] - HOLE_RANGES_SHOWN} отрезков"
    holes_text = "дыр нет" if not holes else f"дыр {holes} (потерянные записи; номера {shown}{more})"
    lines = [f"Сквозные номера n: {ordinals['first_n']}..{ordinals['last_n']}, записей с n {ordinals['records_with_n']}; {holes_text}"]
    if ordinals["duplicates"]:
        lines.append(f"ВНИМАНИЕ: повторяющихся номеров n: {ordinals['duplicates']} (склейка или порча журнала)")
    if ordinals["records_without_n"]:
        lines.append(f"ВНИМАНИЕ: записей без номера n в журнале схемы 3: {ordinals['records_without_n']}")
    return lines


def _schema_text(summary: dict) -> str:
    """Схема журнала; у схем 1–2 сразу сказано, чего в них нет (сквозных номеров и записей-входов)."""
    schema = summary["schema"]
    suffix = "" if summary["inputs"] is not None else " (без номеров n и входов)"
    return f"схема журнала {'н/д' if schema is None else schema}{suffix}"


def _render_inputs_lines(inputs: dict | None) -> list[str]:
    if inputs is None:
        return []
    return [f"Входы: {inputs['total']} ({_format_counts(inputs['by_kind'])})"]


def render_summary_text(summary: dict) -> str:
    header = summary["header"]
    duration = summary["duration_s"]
    lost = summary["records_lost"]
    revision_text = "" if header["revision"] is None else f" ревизия {header['revision']}"
    lines = [
        f"Журнал: {summary['file']}",
        _recording_line(summary),
        f"Приложение {header['app']}{revision_text}, {header['device']}, {_schema_text(summary)}, "
        f"начало {header['started_at'] or 'н/д'}",
        *_simulator_lines(header["simulator"]),
        f"Длительность: {'н/д' if duration is None else f'{duration:.2f} с'}; "
        f"{'завершён штатно' if summary['complete'] else 'ОБОРВАН'}; записей {summary['records']}"
        f" (предыстория {summary['prehistory_records']})",
        f"Записи по видам: {_format_counts(summary['counts'])}",
        f"Потеряно записей журнала: итог={'н/д' if lost['footer'] is None else lost['footer']}, "
        f"по событиям={lost['by_events']}",
        *[f"  потеря: {loss_text(loss)}" for loss in lost["events"]],
        *_render_ordinals_lines(summary["ordinals"]),
        *_render_inputs_lines(summary["inputs"]),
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
        *render_pace_lines(summary["pace"]),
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
