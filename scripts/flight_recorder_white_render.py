"""Текст команды ``white``: из словаря отчёта (``flight_recorder_white``) — короткие строки для человека."""

from __future__ import annotations


def _num(value: float | None, digits: int = 2) -> str:
    return "н/д" if value is None else f"{value:.{digits}f}"


def _fmt_counts(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def _file_part(seconds: float | None) -> str:
    return "файл ?" if seconds is None else f"файл {seconds:.3f} с"


def _state_line(entry: dict) -> str:
    source = f" ({entry['source']})" if entry["source"] else ""
    return (
        f"  {_file_part(entry['file_time_s'])} | ближайший seq={entry['nearest_seq']} | причина {entry['cause']}, поколение {entry['state_generation']}: "
        f"происхождение {entry['origin']}{source}, слежение {entry['follow']}, значение {_num(entry['kelvin'], 0)} K ({_num(entry['held_mired'])} mired) "
        f"duv {_num(entry['duv'], 4)}, переход {entry['transition'] or 'н/д'}, заявка {entry['request'] if entry['request'] is not None else '-'}, правило {entry['resume_rule']}"
    )


def _row_line(row: dict, per: str) -> str:
    if per == "frame":
        gains = "н/д" if row["color_gains"] is None else "[" + ", ".join(f"{value:.3f}" for value in row["color_gains"]) + "]"
        ramp = row["transition"] or "-" if row["progress"] is None else f"{row['transition']} {row['progress']:.2f}"
        return (
            f"  {_file_part(row['file_time_s'])} seq={row['seq']} применено {_num(row['mired'])} mired duv {_num(row['duv'], 4)} ({row['applied_from'] or '-'}) "
            f"цель {_num(row['target_mired'])}/{_num(row['target_duv'], 4)} переход {ramp} поколение {row['directive_generation']} "
            f"происхождение {row['origin'] or '-'} слежение {row['follow'] or '-'} оценка HAL: усиления {gains}"
        )
    return (
        f"  {row['label']}: кадров {row['frames']} (записей {row['records']}); mired {_num(row['mired_min'])}..{_num(row['mired_max'])}, "
        f"duv {_num(row['duv_min'], 4)}..{_num(row['duv_max'], 4)}; переход идёт на {row['ramping_frames']} кадрах; без указания движка {row['no_directive_frames']}; "
        f"происхождение: {_fmt_counts(row['origins'])}; слежение: {_fmt_counts(row['follow'])}; поколения {row['generation_first']}..{row['generation_last']}; оценок HAL {row['hints']}"
    )


def _action_line(entry: dict) -> str:
    details = " ".join(f"{key}={value}" for key, value in entry["details"].items())
    return f"  {_file_part(entry['file_time_s'])} | ближайший seq={entry['nearest_seq']} | {entry['action']} {details}".rstrip()


def render_white_text(report: dict, row_limit: int) -> str:
    """Текст отчёта ``white``; ``row_limit`` — сколько строк списков печатать (``exposure_report_row_limit``)."""
    lines = [f"Белое (слой White Balance), отрезок: {report['selection']}; кадров камеры {report['frames']}"]
    lines.extend(f"Примечание: {note}" for note in report["notes"])
    lines.extend(f"ПРОБЛЕМА: {problem}" for problem in report["problems"])
    if not report["rows"] and report["problems"]:
        lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
        return "\n".join(lines)
    if report["refusals"]:
        lines.append(f"Отказы взять белое: {_fmt_counts(report['refusals'])}")
    lines.append(f"Происхождение на кадрах: {_fmt_counts(report['origins'])}; слежение: {_fmt_counts(report['follow'])}; кадров с оценкой HAL: {report['hint_frames']}")
    lines.append(f"Смены состояния белого на отрезке: {len(report['states'])}")
    lines.extend(_state_line(entry) for entry in report["states"][:row_limit])
    lines.append(f"Действия человека (белое) на отрезке: {len(report['actions'])}")
    lines.extend(_action_line(entry) for entry in report["actions"][:row_limit])
    lines.append(f"По {'кадрам' if report['per'] == 'frame' else 'секундам файла'}:")
    lines.extend(_row_line(row, report["per"]) for row in report["rows"][:row_limit])
    if len(report["rows"]) > row_limit:
        lines.append(f"  ... показано {row_limit} из {len(report['rows'])} (--json — все)")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)
