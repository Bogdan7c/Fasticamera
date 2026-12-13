"""Текст команды ``denoise``: из словаря отчёта (``flight_recorder_denoise_report``) — короткие строки для человека.

Длинные списки (сбросы, диапазоны коротких историй) режутся по ``denoise_report_row_limit``; в ``--json`` — всё.
"""

from __future__ import annotations


def _num(value: float | None, digits: int = 2) -> str:
    return "н/д" if value is None else f"{value:.{digits}f}"


def _fmt_counts(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def _file_part(seconds: float | None) -> str:
    return "файл ?" if seconds is None else f"файл {seconds:.3f} с"


def _episode_lines(entry: dict) -> list[str]:
    """Сброс одним блоком: реальный кадр, причины, видеокарта, эхо, связи и объяснение."""
    cpu, gpu, links = entry["cpu"], entry["gpu"], entry["links"]
    title = f"  {_file_part(entry['file_time_s'])} | seq={entry['seq']} | {entry['kind']}: причина {entry['reason']}"
    if entry["cause"]:
        title += f", запрос {entry['cause']}"
    if not entry["counts_toward_frequency"]:
        title += " [не считается в частоте: первый кадр или предыстория]"
    lines = [title]
    if gpu is not None:
        lines.append(
            f"      видеокарта: запасной сброс, плиток годных {gpu['usable_tiles']}, согласных {gpu['inlier_tiles']}, нужно {gpu['required_inliers']} "
            f"(запись: {gpu['source']})"
        )
    follow_ups = entry.get("pipeline_follow_ups") or []
    if follow_ups:
        lines.append(
            f"      хвост гонки конвейера: ещё вердикты «сброс» на кадрах {', '.join(map(str, follow_ups))} (слоты в полёте после сброса: опоры уже нет, "
            "решатель не запускался, это тот же сброс, а не новый)"
        )
    if cpu is not None and gpu is not None:
        lines.append(
            f"      эхо на процессоре: seq={cpu['seq']} через {entry['delay_frames']} кадров, причина {cpu['reason']}, "
            f"опоры нет: {cpu['anchor_missing'] or 'н/д'}, склейка по {entry['join_basis']}"
        )
    elif cpu is not None:
        details = [f"{name}={cpu[name]}" for name in ("motion", "anchor_missing", "no_model") if cpu[name]]
        for name in ("expected_error_px", "tolerance_px"):
            if cpu[name] is not None:
                details.append(f"{name}={cpu[name]:.2f}")
        lines.append(f"      процессор: причина {cpu['reason']}" + (f" ({', '.join(details)})" if details else ""))
    nearby = [
        f"{name} {len(links[name])}" for name in ("zoom_plan_changed", "stream_change", "lens_switched") if links[name]
    ]
    lines.append(
        "      рядом: " + (", ".join(nearby) if nearby else "ни смены зума, ни потока, ни объектива")
        + "; объяснён: " + (", ".join(links["explained_by"]) if links["explained_by"] else "НЕТ")
    )
    if links["motion"]:
        motion = "; ".join(
            f"seq={item['seq']} {item['status']}/{item['model']} плиток {item['inlier_tiles']}/{item['usable_tiles']} (нужно {item['required_inliers']})"
            for item in links["motion"]
        )
        lines.append(f"      движение (совмещение кадров окна): {motion}")
    lines.extend(f"      примечание: {note}" for note in entry["notes"])
    return lines


def _ranges_text(ranges: list[dict], limit: int) -> str:
    shown = ", ".join(f"{item['seq_from']}..{item['seq_to']} ({item['frames']})" for item in ranges[:limit])
    return shown + (f", ещё {len(ranges) - limit}" if len(ranges) > limit else "") if ranges else "нет"


def _row_line(row: dict, per: str) -> str:
    if per == "frame":
        held = "н/д" if row["frames_held"] is None else f"{row['frames_held']}/{row['limit']}"
        episode = f" сброс={row['reset_episode']}" if row["reset_episode"] else ""
        reason = f"({row['restart_reason']})" if row["restart_reason"] else ""
        return (
            f"  {_file_part(row['file_time_s'])} seq={row['seq']} {row['outcome']}{reason} история {held} режим {row['planned_gpu_mode']} "
            f"совмещение {row['align_status'] or '-'}{episode}"
        )
    return (
        f"  {row['label']}: кадров {row['frames']} ({_fmt_counts(row['outcomes'])}); сбросов {row['resets']} (видеокарта {row['gpu_resets']}); "
        f"наименьшая история {'н/д' if row['frames_held_min'] is None else row['frames_held_min']}, коротких кадров {row['short_history_frames']}; "
        f"совмещение: {_fmt_counts(row['align_status'])}"
    )


def render_denoise_text(report: dict, row_limit: int) -> str:
    """Текст отчёта ``denoise``; ``row_limit`` — сколько строк списков печатать (``denoise_report_row_limit``)."""
    lines = [f"Шумодав (Denoise & Motion), отрезок: {report['selection']}; кадров шумодава {report['frames']}"]
    lines.extend(f"Примечание: {note}" for note in report["notes"])
    lines.extend(f"ПРОБЛЕМА: {problem}" for problem in report["problems"])
    resets = report["resets"]
    if resets is None:
        lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
        return "\n".join(lines)
    lines.append(f"Исходы: {_fmt_counts(report['outcomes'])}; отказы по меткам: {_fmt_counts(report['refusals'])}")
    policy = report["policy"]
    if policy:
        lines.append("Политика: " + "; ".join(f"{name} {_fmt_counts(counts)}" for name, counts in policy.items()))
    lines.append(
        f"Сбросы памяти: эпизодов {resets['episodes']} (в частоте {resets['counted']}; по видам {_fmt_counts(resets['by_kind'])}), "
        f"в среднем {_num(resets['per_second_mean'])}/с, пик {resets['per_second_peak']}/с; по причинам {_fmt_counts(resets['by_reason'])}; "
        f"запросы {_fmt_counts(resets['by_cause'])}; объяснено событиями {resets['explained']} из {resets['counted']}"
    )
    lines.extend(line for entry in resets["list"][:row_limit] for line in _episode_lines(entry))
    if len(resets["list"]) > row_limit:
        lines.append(f"  ... показано {row_limit} из {len(resets['list'])} (--json — все; порог denoise_report_row_limit)")
    bursts = report.get("history_bursts")
    if bursts is not None:
        lines.append(f"Провалы истории (отвергнуто не меньше {bursts['threshold']:.0%} оценённых ячеек на кадре): {bursts['count']}")
        for entry in bursts["list"][:row_limit]:
            reset = f" [кадр объявлен сбросом: {entry['reset_on_first_frame']}, он же назван в сбросах]" if entry["reset_on_first_frame"] else ""
            lines.append(f"  {_file_part(entry['file_time_s'])} | seq={entry['seq']} | {entry['description']}{reset}")
        if bursts["count"] > row_limit:
            lines.append(f"  ... показано {row_limit} из {bursts['count']} (--json — все)")
    align = report["alignment"]
    if align is not None and align["records"]:
        lines.append(
            f"Совмещение на видеокарте: записей {align['records']}; статусы {_fmt_counts(align['status'])}; модели {_fmt_counts(align['model'])}; "
            f"мягких перевязок {align['soft_rebases']}, повышений опорного {align['promoted_keyframes']}; наибольшая ожидаемая ошибка {_num(align['expected_error_px_max'])} px"
        )
        lines.append(
            f"  плитки (записей с плитками {align['records_with_tiles']} из {align['records']}, сетка {align['tile_grids'] or 'н/д'}): {_fmt_counts(align['tile_status'])}"
        )
    history = report["history"]
    if history is not None:
        readout = history["readout"]
        lines.append(
            f"История короче {history['min_history']} кадров: {history['short_frames']} из {history['frames_with_history']} кадров с памятью "
            f"(наименьшая {history['frames_held_min']}, медиана {history['frames_held_median']}); диапазоны seq: {_ranges_text(history['short_ranges'], row_limit)}"
        )
        lines.append(
            f"  по сводке denoise_readout: кадров со сводкой {readout['frames_with_summary']}, медиана средней по кадру n_eff {_num(readout['mean_n_eff_median'])}; "
            f"кадров, где хотя бы одна зона короче {history['min_history']}: {readout['short_frames']} ({_ranges_text(readout['short_ranges'], row_limit)}), "
            f"таких зон {readout['short_zones_total']}, наименьшая средняя зоны {_num(readout['min_zone_mean_n_eff'])}; по средней кадра короче: {readout['frame_mean_short_frames']}"
        )
    lines.append(f"По {'кадрам' if report['per'] == 'frame' else 'секундам файла'}:")
    lines.extend(_row_line(row, report["per"]) for row in report["rows"][:row_limit])
    if len(report["rows"]) > row_limit:
        lines.append(f"  ... показано {row_limit} из {len(report['rows'])} (--json — все)")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)
