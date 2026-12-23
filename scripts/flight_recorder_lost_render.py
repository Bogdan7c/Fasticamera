"""Текст команды ``lost``: по потерянному кадру — таблица окна (значения, выбивающиеся из медианы, со звёздочкой) и подозреваемый."""

from __future__ import annotations

from flight_recorder_discard import place_text, render_discard_lost_line
from flight_recorder_pace import render_skipped_lost_line
from flight_recorder_speed_frames import METRIC_LABELS, format_ms

STAGE_PREFIXES = ("cpu_", "gpu_")
# Колонки таблицы окна: (заголовок, показатель, ширина). «очередь видео» печатается отдельно (три счётчика).
COLUMNS = (
    ("CPU", "cpu_total", 7), ("GPU", "gpu_total", 7), ("показ", "encoder_present_delay", 7), ("кодер", "encoder_latency", 7),
    ("оч.зап", "writer_queue_wait", 7), ("замок", "muxer_lock_wait", 7), ("запись", "muxer_write", 7),
)


def _cell(row: dict, metric: str, width: int) -> str:
    text = format_ms(row["metrics"].get(metric))
    if metric in row["outliers"]:
        text += "*"
    return text.rjust(width)


def _queue_cell(row: dict) -> str:
    counters = row["counters"]
    parts = [counters.get(name) for name in ("queued_frames", "encoder_images_in_flight", "encoder_images_held")]
    return "/".join("-" if part is None else str(part) for part in parts)


def _row_line(row: dict) -> str:
    seq = "?" if row["seq"] is None else str(row["seq"])
    mark = "ПОТЕРЯН" if row["is_lost"] else ""
    cells = " ".join(_cell(row, metric, width) for _, metric, width in COLUMNS)
    depth = row["counters"].get("queue_depth")
    return f"{row['offset']:+4d} {seq:>6} {cells} {_queue_cell(row):>7} {'-' if depth is None else depth:>4}  {mark}".rstrip()


def _stage_line(row: dict) -> str | None:
    """Стадии процессора и видеокарты кадра (одной строкой), если у кадра они есть."""
    parts = [
        f"{METRIC_LABELS[name].strip().split(': ')[-1]}={format_ms(value)}"
        for name, value in row["metrics"].items()
        if name.startswith(STAGE_PREFIXES) and name not in ("cpu_total", "gpu_total")
    ]
    return None if not parts else "       стадии: " + ", ".join(parts)


def _moment_text(entry: dict) -> str:
    """Где активность относительно момента потери: идёт в этот момент, закончилась до него или началась после."""
    start_ms, end_ms = entry["start_from_loss_ns"] / 1e6, entry["end_from_loss_ns"] / 1e6
    if entry["running_at_loss"]:
        return f"[{start_ms:+.1f}..{end_ms:+.1f} мс от потери] идёт в момент потери"
    if entry["end_from_loss_ns"] < 0:
        return f"[{start_ms:+.1f}..{end_ms:+.1f} мс от потери] закончилась за {-end_ms:.1f} мс до потери"
    return f"[{start_ms:+.1f}..{end_ms:+.1f} мс от потери] началась через {start_ms:.1f} мс после потери"


def _owner_text(entry: dict) -> str:
    """Чья это активность: кадр (``seq``, по связи пакет -> показ -> подача), пакет звука или пакет без кадра."""
    if entry.get("seq") is not None:
        return f"кадра seq={entry['seq']}"
    if entry.get("raw_pts_us") is not None:
        return f"пакета raw_pts_us={entry['raw_pts_us']}"
    return f"кадра sensor_ns={entry.get('sensor_ns')}"


def _metric_name(entry: dict) -> str:
    """Название показателя; запись сброса пакетов, ждавших старта муксера, называется понятным текстом."""
    if entry.get("buffered_before_start") and entry["metric"] in BUFFERED_FLUSH_NAMES:
        return BUFFERED_FLUSH_NAMES[entry["metric"]]
    return METRIC_LABELS[entry["metric"]].strip()


def _seqs_text(seqs: list[int]) -> str:
    return "-" if not seqs else (", ".join(map(str, seqs)) if len(seqs) <= 3 else f"{seqs[0]}..{seqs[-1]} ({len(seqs)} шт.)")


def _consequence_line(consequences: dict) -> str:
    """Следствие: задержка кодера копит остановку слива; ожидание слива у этих пакетов мало — кодек их уже отдал."""
    wait = consequences["max_dequeue_wait_ns"]
    ready = "" if wait is None else f": слив не ждал кодек (ожидание пакета не больше {format_ms(wait)} мс), пакеты лежали готовыми"
    return (
        f"    следствие: {'+'.join(METRIC_LABELS[m].strip() for m in consequences['metrics'])} у кадров seq={_seqs_text(consequences['seqs'])}, "
        f"до {format_ms(consequences['max_value_ns'])} мс — кодер не сливался{ready}"
    )


def _clock_lines(clock: dict) -> list[str]:
    """Раздел «в момент потери (по часам)»: сколько активностей в окне, причины, следствие и глубина очереди записи."""
    window = clock["window_from_loss_ns"]
    if window is None:
        return ["  В момент потери (по часам): окно не определено (период кадра неизвестен)"]
    depth = clock["queue_depth_max"]
    lines = [
        f"  В момент потери (по часам): окно {window[0] / 1e6:+.1f}..{window[1] / 1e6:+.1f} мс от потери, активностей {clock['activities']}, "
        f"глубина очереди записи max {'-' if depth is None else depth}"
    ]
    if clock.get("note") == "camera_side_loss":
        source = "оценённый по времени сенсора кадра после дыры" if clock.get("t_source") == "estimated_from_sensor_time" else "момент обнаружения (кадра после дыры в журнале нет)"
        lines.append(f"    момент потери: {source}")
    causes = [o for o in clock["outliers"] if o["role"] == "cause"]
    for entry in causes[:CLOCK_OUTLIERS_SHOWN]:  # на настоящих записях выбросов десятки: в тексте самые сильные, в --json все
        lines.append(f"    выбивается: {_metric_name(entry)} {_activity_text(entry)} {_moment_text(entry)}")
    if len(causes) > CLOCK_OUTLIERS_SHOWN:
        lines.append(f"    ... и ещё {len(causes) - CLOCK_OUTLIERS_SHOWN} (все — в --json: clock.outliers)")
    if clock.get("consequences"):
        lines.append(_consequence_line(clock["consequences"]))
    if not clock["outliers"]:
        lines.append("    ничего не выбивается из медианы журнала")
    elif not causes:
        lines.append("    причина не найдена: слив не ждал кодек и других выбросов в окне нет")
    return lines


def _activity_text(entry: dict) -> str:
    return f"{_owner_text(entry)}: {format_ms(entry['value_ns'])} мс при медиане {format_ms(entry['median_ns'])} мс (+{format_ms(entry['excess_ns'])} мс)"


BUFFERED_FLUSH_NAMES = {
    "muxer_write": "сброс пакетов, ждавших старта муксера (видео)",
    "audio_muxer_write": "сброс пакетов, ждавших старта муксера (звук)",
    "muxer_lock_wait": "замок при сбросе пакетов, ждавших старта муксера (видео)",
    "audio_muxer_lock_wait": "замок при сбросе пакетов, ждавших старта муксера (звук)",
}
CLOCK_OUTLIERS_SHOWN = 6  # сколько выбросов окна «по часам» печатать в тексте
CAMERA_SIDE_TEXT = "потеря на стороне камеры (camera_lost): виновник в видеопути не обязателен; активность в момент потери — для справки"


def _suspect_line(suspect: dict | None, has_period: bool, camera_side: bool) -> str:
    if camera_side:
        return f"Главный подозреваемый: не называется — {CAMERA_SIDE_TEXT}"
    if suspect is None:
        reason = "в окне потери по часам ничего не выбивается из медианы журнала" if has_period else "период кадра неизвестен, выбросы не определялись"
        return f"Главный подозреваемый: нет ({reason})"
    return (
        f"Главный подозреваемый: {suspect['cause']} — {_metric_name(suspect)} {_owner_text(suspect)}: "
        f"{format_ms(suspect['value_ns'])} мс при медиане {format_ms(suspect['median_ns'])} мс "
        f"(+{format_ms(suspect['excess_ns'])} мс = {suspect['period_share']:.2f} периода кадра); {_moment_text(suspect)}"
    )


def _audio_line(audio: dict) -> str:
    if audio["count"] == 0:
        return "Запись звука в окне: пакетов нет"
    text = (
        f"Запись звука в окне: {audio['count']} пакетов, самая долгая запись {format_ms(audio['max_write_ns'])} мс, "
        f"самый долгий замок {format_ms(audio['max_lock_wait_ns'])} мс"
    )
    if audio["outliers"]:
        text += "; выбиваются: " + ", ".join(f"{METRIC_LABELS[o['metric']].strip()} {format_ms(o['value_ns'])} мс (raw_pts_us={o['raw_pts_us']})" for o in audio["outliers"])
    return text


def render_lost_text(report: dict) -> str:
    lines = [f"Потерянных кадров: {report['lost_total']}"]
    outside = report["outside_recording"]
    if outside["total"]:
        reasons = ", ".join(f"{reason}={count}" for reason, count in outside["by_reason"].items())
        lines.append(f"Вне записи видео (в файле их и не должно быть): {outside['total']} ({reasons})")
    lines.extend(render_discard_lost_line(report["frame_discarded"]))
    lines.extend(render_skipped_lost_line(report["frame_skipped"]))
    lines.extend(f"ВАЖНО: {note}" for note in report["notes"])
    period_ns = report["period_ns"]
    for position, item in enumerate(report["items"], start=1):
        lost = item["lost"]
        journal_s = item["journal_s"]
        lines.append("")
        place = "" if lost["overflow_place"] is None else f", место: {place_text(lost['overflow_place'])}"
        lines.append(
            f"[{position}/{report['lost_total']}] {lost['name']} ({', '.join(lost['reasons'])}{place}); "
            f"j{'?' if journal_s is None else f'{journal_s:+.3f}'}с; в файле: {'да' if item['in_file'] else 'нет'}"
        )
        if not item["rows"]:
            lines.append("  окно пусто: рядом нет кадров камеры в журнале")
        else:
            limit = "" if period_ns is None else f"; * = выше медианы журнала больше чем на порог (период кадра {format_ms(period_ns)} мс)"
            lines.append(f"  окно ±{report['window_frames_each_side']} кадров, мс{limit}")
            lines.append("  смещ    seq     CPU     GPU   показ   кодер  оч.зап   замок  запись  очередь глуб")
            for row in item["rows"]:
                lines.append("  " + _row_line(row))
                stages = _stage_line(row) if row["is_lost"] or row["outliers"] else None
                if stages:
                    lines.append("  " + stages)
                if row["flags"]:
                    lines.append(f"         флаги: {', '.join(row['flags'])}")
        lines.append("  " + _audio_line(item["audio_writes"]))
        lines.extend(_clock_lines(item["clock"]))
        if item["ambiguous_links"]:
            lines.append(f"  НЕОДНОЗНАЧНО: связь показ <-> пакет у кадров sensor_ns={item['ambiguous_links']}: числа кодера этих кадров не назначены")
        lines.append("  " + _suspect_line(item["suspect"], period_ns is not None, item["clock"].get("note") == "camera_side_loss"))
    lines.append("")
    lines.append("очередь = кадров камеры в очереди видео / картинок кодера в полёте / удержано; глуб = пакетов в очереди записи")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)
