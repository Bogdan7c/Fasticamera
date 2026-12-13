"""Текст команды ``focus``: из словаря отчёта (``flight_recorder_focus``) — короткие строки для человека."""

from __future__ import annotations


def _num(value: float | None, digits: int = 2) -> str:
    return "н/д" if value is None else f"{value:.{digits}f}"


def _fmt_counts(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def _file_part(seconds: float | None) -> str:
    return "файл ?" if seconds is None else f"файл {seconds:.3f} с"


def _trigger_line(trigger: dict) -> str:
    outcome = trigger["outcome"] or "исхода в записях движка нет"
    failed = f"; событие основы focus_failed: {trigger['failed_event']}" if trigger["failed_event"] else ""
    duration = "" if trigger["duration_ms"] is None else f", {trigger['duration_ms']:.0f} мс от начала сканирования до исхода"
    first = "" if trigger["first_frame_seq"] is None else f", первый кадр с номером seq={trigger['first_frame_seq']}"
    return f"  {_file_part(trigger['file_time_s'])} | запрос тапа #{trigger['request']}: {outcome}{duration}{first}{failed}"


def _row_line(row: dict, per: str) -> str:
    if per == "frame":
        trigger = "" if row["trigger_request"] is None else f" триггер #{row['trigger_request']}"
        return f"  {_file_part(row['file_time_s'])} seq={row['seq']} AF {row['af_state'] or '-'} линза {row['lens_state'] or '-'} дистанция {_num(row['distance_diopters'])} дптр{trigger}"
    triggers = "" if not row["triggers"] else f"; триггеры {', '.join(f'#{request}' for request in row['triggers'])}"
    return (
        f"  {row['label']}: кадров {row['frames']} (записей {row['records']}); AF: {_fmt_counts(row['af_state'])}; линза движется на {row['lens_moving_frames']} кадрах; "
        f"дистанция {_num(row['distance_min'])}..{_num(row['distance_max'])} дптр{triggers}"
    )


def render_focus_text(report: dict, row_limit: int) -> str:
    """Текст отчёта ``focus``; ``row_limit`` — сколько строк списков печатать (``exposure_report_row_limit``)."""
    lines = [f"Фокус (слой Focus), отрезок: {report['selection']}; кадров камеры {report['frames']}"]
    lines.extend(f"Примечание: {note}" for note in report["notes"])
    lines.extend(f"ПРОБЛЕМА: {problem}" for problem in report["problems"])
    if report["problems"]:
        lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
        return "\n".join(lines)
    lines.append(f"Состояния AF: {_fmt_counts(report['af_states'])}; линза: {_fmt_counts(report['lens_states'])}; планы фокуса (смены): {_fmt_counts(report['plans'])}")
    lines.append(f"Тапы на отрезке: {len(report['taps'])}; триггеры фокуса: {len(report['triggers'])}; исходы: {_fmt_counts(report['outcomes'])}")
    lines.extend(_trigger_line(trigger) for trigger in report["triggers"][:row_limit])
    lines.append(f"По {'кадрам' if report['per'] == 'frame' else 'секундам файла'}:")
    lines.extend(_row_line(row, report["per"]) for row in report["rows"][:row_limit])
    if len(report["rows"]) > row_limit:
        lines.append(f"  ... показано {row_limit} из {len(report['rows'])} (--json — все)")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)
