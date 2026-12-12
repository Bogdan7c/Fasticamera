"""Команда ``time`` («куда ушло время»): за отрезок записи — по каждой стадии число, p50/p95/max и средняя доля периода кадра.

Отрезок: ``--from/--to`` в секундах ВИДЕОФАЙЛА (кадры, чей пакет по явной записи журнала попал в этот отрезок),
``--seq-from/--seq-to`` по номерам кадров камеры, по умолчанию вся запись (без предыстории). Показатели: стадии
процессора и видеокарты, показ кодеру, задержка кодера, очередь записи, замок, запись (видео и звук). Дальше —
потерянные кадры отрезка по причинам и нагрев/зарядка за отрезок. Показатель без данных не печатается (слой
выключен — только процессор/видеокарта основы, и это сказано в ``notes``).
"""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass

from flight_recorder_config import Thresholds
from flight_recorder_log import Journal, int_field
from flight_recorder_lost import LAYER_OFF_NOTE, collect_lost_frames
from flight_recorder_power import power_range, render_power_lines
from flight_recorder_speed import SpeedIndex
from flight_recorder_speed_frames import (
    METRIC_LABELS,
    FrameSpeed,
    audio_metrics_of_write,
    build_frame_speeds,
    format_ms,
    frame_period_ns,
    metric_stats,
    pipeline_lag_ns,
)
from flight_recorder_timeline import Timeline

MICROSECONDS_PER_SECOND = 1_000_000


@dataclass(frozen=True)
class TimeSelection:
    """Отрезок записи. Все поля ``None`` — вся запись. Секунды — время видеофайла, ``seq`` — номера кадров камеры."""

    file_from_s: float | None = None
    file_to_s: float | None = None
    seq_from: int | None = None
    seq_to: int | None = None

    def describe(self) -> str:
        if self.file_from_s is not None or self.file_to_s is not None:
            return f"время файла {'начало' if self.file_from_s is None else f'{self.file_from_s:g} с'} .. {'конец' if self.file_to_s is None else f'{self.file_to_s:g} с'}"
        if self.seq_from is not None or self.seq_to is not None:
            return f"кадры seq {'начало' if self.seq_from is None else self.seq_from} .. {'конец' if self.seq_to is None else self.seq_to}"
        return "вся запись (без предыстории)"


def _in_selection(row: FrameSpeed, selection: TimeSelection, timeline: Timeline) -> bool:
    if row.prehistory:
        return False
    if selection.file_from_s is not None or selection.file_to_s is not None:
        file_time_us = timeline.file_time_us_of_frame(row.sensor_ns)  # кадр без пакета в файле в отрезок «по файлу» не входит
        if file_time_us is None:
            return False
        low = -float("inf") if selection.file_from_s is None else selection.file_from_s * MICROSECONDS_PER_SECOND
        high = float("inf") if selection.file_to_s is None else selection.file_to_s * MICROSECONDS_PER_SECOND
        return low <= file_time_us <= high
    if selection.seq_from is not None or selection.seq_to is not None:
        if row.seq is None:
            return False
        return (selection.seq_from is None or row.seq >= selection.seq_from) and (selection.seq_to is None or row.seq <= selection.seq_to)
    return True


def build_time_report(journal: Journal, timeline: Timeline, thresholds: Thresholds, selection: TimeSelection) -> dict:
    """Отчёт ``time`` словарём (из него делается и текст, и ``--json``)."""
    index = SpeedIndex(journal, timeline, thresholds)
    all_rows = build_frame_speeds(index)
    rows = [row for row in all_rows if _in_selection(row, selection, timeline)]
    period_ns = frame_period_ns(journal, timeline)
    notes, warnings, problems = [], list(journal.warnings), []
    if not index.layer_enabled:
        notes.append(LAYER_OFF_NOTE)
    if period_ns is None:
        warnings.append("период кадра неизвестен (мало кадров и нет video.fps): доли периода не считаются")
    if index.unreadable_records:
        warnings.append(f"записей слоя без ключей связи: {index.unreadable_records}, пропущены")
    report: dict = {
        "file": str(journal.path), "layer_enabled": index.layer_enabled, "selection": selection.describe(),
        "period_ns": period_ns, "frames": len(rows), "notes": notes, "warnings": warnings, "problems": problems,
        "stats": {}, "lost": {"frames": 0, "by_reason": {}, "entries": []}, "power": power_range([]),
        "ambiguous_links": sum(1 for row in rows if "link_ambiguous" in row.flags),
    }
    if not rows:
        problems.append(f"в отрезке ({selection.describe()}) нет кадров")
        return report
    start_ns, end_ns = rows[0].sensor_ns, rows[-1].sensor_ns
    samples: dict[str, list[int]] = {}
    for row in rows:
        for name, value in row.metrics.items():
            samples.setdefault(name, []).append(value)
    audio_end_ns = end_ns + pipeline_lag_ns(rows)  # пакет кадра пишется позже его съёмки
    claimed = {id(row.write) for row in all_rows if row.write is not None}
    for write in index.writes_of_track("video"):  # записи видео без кадра (нет подачи/пакета): по времени записи, как звук
        in_segment = selection == TimeSelection() or start_ns <= write["write_start_ns"] <= audio_end_ns  # вся запись — без границ по времени
        if id(write) not in claimed and in_segment and not journal.is_prehistory(write):
            for name, key in (("muxer_lock_wait", "lock_wait_ns"), ("muxer_write", "write_ns")):
                if (value := int_field(write, key)) is not None:
                    samples.setdefault(name, []).append(value)
    for write in index.writes_of_track("audio"):  # звук: у него нет кадра, он относится к отрезку по времени записи
        if start_ns <= write["write_start_ns"] <= audio_end_ns:
            for name, value in audio_metrics_of_write(write).items():
                samples.setdefault(name, []).append(value)
    for name, label in METRIC_LABELS.items():
        if name in samples:
            report["stats"][name] = {"label": label.strip(), **metric_stats(samples[name], period_ns)}
    _add_lost(report, journal, timeline, start_ns, end_ns)
    _add_power(report, index, start_ns, end_ns)
    return report


def _add_lost(report: dict, journal: Journal, timeline: Timeline, start_ns: int, end_ns: int) -> None:
    """Потерянные кадры отрезка: по времени сенсора кадра (потеря камеры без ключей — по ``t`` записи события)."""
    entries = [e for e in collect_lost_frames(journal, timeline) if start_ns <= (e.sensor_ns if e.sensor_ns is not None else e.t) <= end_ns]
    primary = Counter(entry.primary_reason for entry in entries)
    report["lost"] = {
        "frames": sum(entry.lost_frames or 1 for entry in entries),
        "by_reason": dict(sorted(primary.items())),
        "entries": [entry.to_json() for entry in entries],
    }


def _add_power(report: dict, index: SpeedIndex, start_ns: int, end_ns: int) -> None:
    """Нагрев и зарядка за отрезок; отрезок короче опроса (≈ 2 с) — ближайшее показание, с пометкой."""
    inside = [sample for sample in index.power_samples if start_ns <= sample["t"] <= end_ns]
    if not inside:
        nearest = index.nearest_power_sample((start_ns + end_ns) // 2)
        inside = [] if nearest is None else [nearest]
        if inside:
            report["notes"].append("в отрезке нет показаний нагрева (опрос раз в ~2 с): взято ближайшее по времени")
    report["power"] = power_range(inside)


def render_time_text(report: dict) -> str:
    lines = [f"Куда ушло время: {report['selection']}; кадров {report['frames']}; период кадра {format_ms(report['period_ns'])} мс"]
    lines.extend(f"ВАЖНО: {note}" for note in report["notes"])
    if report["stats"]:
        lines.append(f"{'показатель':<48} {'число':>6} {'p50':>8} {'p95':>8} {'max':>8}  доля периода (среднее)")
        for stats in report["stats"].values():
            share = stats["mean_period_share"]
            lines.append(
                f"{stats['label']:<48} {stats['count']:>6} {format_ms(stats['p50_ns']):>8} {format_ms(stats['p95_ns']):>8} "
                f"{format_ms(stats['max_ns']):>8}  {'н/д' if share is None else f'{share * 100:.1f}%'}"
            )
    lost = report["lost"]
    reasons = ", ".join(f"{name}={count}" for name, count in lost["by_reason"].items()) or "нет"
    lines.append(f"Потери в отрезке: кадров {lost['frames']} ({reasons})")
    lines.extend(render_power_lines(report["power"]))
    if report["ambiguous_links"]:
        lines.append(f"НЕОДНОЗНАЧНО: у {report['ambiguous_links']} кадров связь показ <-> пакет спорная, их числа кодера не вошли в статистику")
    lines.extend(f"ПРОБЛЕМА: {problem}" for problem in report["problems"])
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)
