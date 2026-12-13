"""Текст команды ``exposure``: из словаря отчёта (``flight_recorder_exposure_report``) — короткие строки для человека.

Длинные списки (цепочки запросов, расхождения, строки ряда) режутся по ``exposure_report_row_limit``; в ``--json`` — всё.
"""

from __future__ import annotations


def _num(value: float | None, digits: int = 2) -> str:
    return "н/д" if value is None else f"{value:.{digits}f}"


def _fmt_counts(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def _file_part(seconds: float | None) -> str:
    return "файл ?" if seconds is None else f"файл {seconds:.3f} с"


def _chain_line(entry: dict) -> str:
    latency = "задержка н/д" if entry["latency_frames"] is None else f"задержка {entry['latency_frames']} кадров"
    basis = f" ({entry['latency_basis']})" if entry["latency_frames"] is None else ""
    first = "ни один кадр не нёс номер" if entry["first_frame_seq"] is None else f"первый кадр seq={entry['first_frame_seq']}"
    request = "вендорский AE" if entry["exposure_ns"] is None else f"выдержка {entry['exposure_ns'] / 1e6:.3f} мс, ISO {entry['iso']}"
    links = ""
    if entry["chain_role"] == "resend":
        links = f"; повторная отправка прежнего замера, причина: {', '.join(entry['resend_causes']) or 'не найдена'}"
    elif entry["chain_role"] == "unreviewed":
        links = f"; первый запрос с этим замером, вердикта ворот о нём в журнале нет"
    elif entry["measured_sensor_ns"] is not None:
        links = f"; замер {entry['metering_verdict'] or 'нет'}, ворота {entry['review_verdict'] or 'нет'}, предложение на кадре {entry['proposal_seq'] or 'нет'}"
    kind = ("" if entry["submitted"] else " [только повтор FR36]") + ("" if entry["line"] == "primary" else f" [линия {entry['line']}]")
    return f"  запрос #{entry['ticket']}{kind}: {request}, источник {entry['source'] or 'н/д'}{links}; {first}, кадров {entry['frames']}, {latency}{basis}"


def _mismatch_line(item: dict) -> str:
    def part(label: str, requested: int | None, applied: int | None, error: float | None, unit: float = 1.0) -> str:
        scale = lambda value: "н/д" if value is None else f"{value / unit:.3f}"  # noqa: E731
        return f"{label} запрошено {scale(requested)}, применено {scale(applied)}" + ("" if error is None else f" (отличие {error:.1%})")

    return (
        f"  запрос #{item['ticket']}, кадр seq={item['seq']}: "
        + part("выдержка, мс:", item["requested_exposure_ns"], item["applied_exposure_ns"], item["shutter_error"], 1e6)
        + "; " + part("ISO:", item["requested_iso"], item["applied_iso"], item["iso_error"])
        + f"; кадров с расхождением {item['frames_mismatching']} из {item['frames_checked']}"
    )


def _action_line(entry: dict) -> str:
    details = " ".join(f"{key}={value}" for key, value in entry["details"].items())
    return f"  {_file_part(entry['file_time_s'])} | ближайший seq={entry['nearest_seq']} | {entry['action']} {details}".rstrip()


def _row_line(row: dict, per: str) -> str:
    if per == "frame":
        shutter = "н/д" if row["exposure_ns"] is None else f"{row['exposure_ns'] / 1e6:.3f} мс"
        return (
            f"  {_file_part(row['file_time_s'])} seq={row['seq']} выдержка {shutter} ISO {row['iso']} применено {_num(row['applied_log2_s_iso'])} "
            f"подтяжка {_num(row['display_gain_ev'])} эфф. {_num(row['effective_log2_s_iso'])} цель {_num(row['target_log2_s_iso'])} "
            f"сходимость {row['convergence'] or '-'} власть {row['authority'] or '-'} замок {row['lock'] or '-'} точка {row['area'] or '-'} "
            f"расписание {row['stats_verdict'] or '-'} номер {row['ticket'] if row['ticket'] is not None else '-'} метка {row['stamp'] or '-'}"
        )
    return (
        f"  {row['label']}: кадров {row['frames']}, запросов {row['tickets']}; выдержка {_num(row['shutter_ms_median'], 3)} мс, ISO {_num(row['iso_median'], 0)}; "
        f"применено {_num(row['applied_ev_min'])}..{_num(row['applied_ev_max'])} (эфф. {_num(row['effective_ev_min'])}..{_num(row['effective_ev_max'])}) с·ISO; "
        f"цель {_num(row['target_last'])}, наибольший разрыв до цели {_num(row['gap_to_target_max_ev'])} EV; яркость кадра в области замера (log2) {_num(row['frame_luminance_log2_median'])}, потребность сцены {_num(row['required_log2_s_iso_median'])} "
        f"(замеров {row['metering_records']}); сходимость: {_fmt_counts(row['convergence'])}; власть: {_fmt_counts(row['authority'])}; "
        f"период замера {row['stats_period_last'] if row['stats_period_last'] is not None else 'н/д'} кадров; "
        f"замок {row['locked_frames']}, пауза {row['paused_frames']}, точка: {_fmt_counts(row['areas'])}, EV {_num(row['bias_ev_last'])}; "
        f"расписание: {_fmt_counts(row['stats'])}; предложений {row['proposals']}; потерянных меток {row['lost_stamps']}"
    )


def render_exposure_text(report: dict, row_limit: int) -> str:
    """Текст отчёта ``exposure``; ``row_limit`` — сколько строк списков печатать (``exposure_report_row_limit``)."""
    lines = [f"Экспозиция (слой Exposure), отрезок: {report['selection']}; кадров камеры {report['frames']}"]
    lines.extend(f"Примечание: {note}" for note in report["notes"])
    lines.extend(f"ПРОБЛЕМА: {problem}" for problem in report["problems"])
    if not report["rows"]:
        lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
        return "\n".join(lines)
    metering, schedule, chains, stamps = report["metering"], report["schedule"], report["chains"], report["stamps"]
    if metering is not None:
        lines.append(f"Замеры: {metering['records']}; исходы {_fmt_counts(metering['verdicts'])}; качество {_fmt_counts(metering['quality'])}")
    if schedule is not None:
        lines.append(
            f"Расписание статистики: кадров обработки {schedule['ae_frames']}; вердикты {_fmt_counts(schedule['verdicts'])}; причины расчёта "
            f"{_fmt_counts(schedule['reasons'])}; период {_fmt_counts(schedule['periods'])}; предложений опубликовано {schedule['proposals_published']}"
        )
    if chains is not None:
        latency = chains["latency"]
        lines.append(
            f"Запросы: {chains['requests']} (отправок {chains['submitted']}, с кадрами {chains['with_frames']}, авто {chains['auto_requests']}, "
            f"полных цепочек замер→предложение→ворота→запрос→кадр {chains['complete_auto_chains']}; роли {_fmt_counts(chains['roles'])}); "
            f"ворота (засчитаны запросам): {_fmt_counts(chains['review_verdicts'])}; вердикты без запроса: {_fmt_counts(chains['reviews_without_request'])}"
        )
        lines.append(
            f"Задержка запроса до первого кадра с номером, кадров: наименьшая {latency['min']}, медиана {latency['median']}, p95 {latency['p95']}, "
            f"наибольшая {latency['max']} (по {latency['count']} запросам); распределение {_fmt_counts({str(key): value for key, value in latency['histogram'].items()})}; "
            f"ни один кадр не нёс номер: {latency['not_observed']}; запросов тёплой/вторичной линий (без якоря): {latency['non_primary_line']}; задержка неизвестна: {latency['unknown']} ({_fmt_counts(latency['unknown_by_basis'])})"
        )
        if chains["late"]:
            lines.append(f"  запросы позже порога {chains['late_threshold_frames']} кадров: {', '.join(f'#{ticket}' for ticket in chains['late'][:row_limit])}")
        lines.append(f"Применённое против запрошенного: запросов с расхождением {len(chains['mismatches'])}")
        lines.extend(_mismatch_line(item) for item in chains["mismatches"][:row_limit])
        if len(chains["mismatches"]) > row_limit:
            lines.append(f"  ... показано {row_limit} из {len(chains['mismatches'])} (--json — все)")
        lines.append("Цепочки запросов:")
        lines.extend(_chain_line(entry) for entry in chains["entries"][:row_limit])
        if len(chains["entries"]) > row_limit:
            lines.append(f"  ... показано {row_limit} из {len(chains['entries'])} (--json — все; порог exposure_report_row_limit)")
    if stamps is not None:
        lines.append(f"Метки экспозиции на кадрах: {_fmt_counts(stamps['states'])}; происхождение результатов {_fmt_counts(stamps['origins'])}; потеряны на кадрах {stamps['lost_frames'][:row_limit]}")
    lines.append(f"Действия человека на отрезке: {len(report['actions'])}")
    lines.extend(_action_line(entry) for entry in report["actions"][:row_limit])
    lines.append(f"По {'кадрам' if report['per'] == 'frame' else 'секундам файла'}:")
    lines.extend(_row_line(row, report["per"]) for row in report["rows"][:row_limit])
    if len(report["rows"]) > row_limit:
        lines.append(f"  ... показано {row_limit} из {len(report['rows'])} (--json — все)")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)
