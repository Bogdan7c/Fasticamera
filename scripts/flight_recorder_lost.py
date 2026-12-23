"""Команда ``lost`` (критерий выхода 2 плана): по КАЖДОМУ потерянному кадру — что в ближайшие кадры делали
видеокарта, процессор, очередь, кодер и запись в файл, и кто главный подозреваемый.

Потерянный кадр — это ``event frame_lost`` любой причины и ``encoder_submit`` с ``outcome=dropped``; запись одного
и того же кадра из двух источников склеивается в один пункт. Кадр, которого нет в файле, называется по тому, что
известно: ``seq``, ``sensor_ns``, ``frame_number`` (у потерь камеры ``seq`` нет). Окно — ``--frames N`` кадров камеры
по обе стороны (по времени сенсора). «Выбивается» — значение выше медианы своего журнала больше чем на
``lost_outlier_period_fraction`` периода кадра. Таблица соседей по сенсору — «что было с соседними кадрами»; главный
подозреваемый выбирается НЕ из неё, а из активности по ЧАСАМ в момент потери (``flight_recorder_lost_clock``): виновная
запись принадлежит кадру, снятому на 6-8 кадров раньше, и в окне соседей её нет.
Слой выключен — честно говорим об этом и показываем процессор/видеокарту основы.
"""

from __future__ import annotations

from bisect import bisect_left
from collections import Counter
from dataclasses import dataclass, field

from flight_recorder_config import Thresholds
from flight_recorder_discard import discard_summary, overflow_place_of
from flight_recorder_frame_fate import required_windows
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_lost_clock import ClockActivities
from flight_recorder_pace import skipped_counts
from flight_recorder_speed import SpeedIndex
from flight_recorder_speed_frames import (
    FrameSpeed,
    audio_metrics_of_write,
    build_frame_speeds,
    frame_period_ns,
    journal_medians,
    pipeline_lag_ns,
)
from flight_recorder_timeline import Timeline

LAYER_OFF_NOTE = "слой Speed & Encoder выключен на этой записи (header.layers): кодера и записи в файл в журнале нет; показаны процессор и видеокарта основы"


@dataclass
class LostFrame:
    """Один потерянный кадр: чем и откуда известен. Ключей может не быть — тогда называем по тем, что есть."""

    t: int
    reasons: list[str] = field(default_factory=list)
    seq: int | None = None
    sensor_ns: int | None = None
    frame_number: int | None = None
    pts_ns: int | None = None
    lost_frames: int | None = None
    overflow_place: str | None = None  # где вытеснило переполнение; только у queue_overflow
    is_camera_gap: bool = False  # потеря пачкой на камере: кадров нет в журнале, ключей нет

    @property
    def primary_reason(self) -> str:
        """Главная причина для счёта по причинам: событие ``frame_lost`` (оно называет причину), иначе первый источник."""
        return next((reason for reason in self.reasons if reason.startswith("frame_lost:")), self.reasons[0])

    def name(self) -> str:
        parts = []
        for label, value in (("seq", self.seq), ("sensor_ns", self.sensor_ns), ("frame_number", self.frame_number), ("pts_ns", self.pts_ns)):
            if value is not None:
                parts.append(f"{label}={value}")
        if self.lost_frames is not None:
            parts.append(f"потеряно кадров: {self.lost_frames}")
        return " ".join(parts) or "кадр без ключей"

    def to_json(self) -> dict:
        return {"t": self.t, "reasons": self.reasons, "seq": self.seq, "sensor_ns": self.sensor_ns, "frame_number": self.frame_number,
                "overflow_place": self.overflow_place, "pts_ns": self.pts_ns, "lost_frames": self.lost_frames, "name": self.name()}


def _sensor_ns_of_loss(record: dict, timeline: Timeline) -> int | None:
    """Кадр потери: прямой ``sensor_ns``, иначе по ``seq``/``pts_ns`` через подачи; у потерь камеры ключа нет — ``None``."""
    direct = int_field(record, "sensor_ns")
    return direct if direct is not None else timeline.sensor_ns_of(record)


def collect_lost_frames(journal: Journal, timeline: Timeline) -> list[LostFrame]:
    """Потерянные кадры журнала по возрастанию времени записи; один кадр из двух источников — один пункт."""
    by_sensor: dict[int, LostFrame] = {}
    lost: list[LostFrame] = []
    for record in journal.records:
        kind = record.get("k")
        is_event = kind == "event" and record.get("event") == "frame_lost"
        is_drop = kind == "encoder_submit" and record.get("outcome") == "dropped"
        if not (is_event or is_drop):
            continue
        sensor_ns = _sensor_ns_of_loss(record, timeline)
        entry = by_sensor.get(sensor_ns) if sensor_ns is not None else None
        if entry is None:
            entry = LostFrame(t=record["t"], sensor_ns=sensor_ns)
            lost.append(entry)
            if sensor_ns is not None:
                by_sensor[sensor_ns] = entry
        reason = str_field(record, "reason") or "причина не указана"
        entry.reasons.append(f"frame_lost:{reason}" if is_event else f"encoder_submit dropped:{str_field(record, 'drop_reason') or 'причина не указана'}")
        entry.seq = entry.seq if entry.seq is not None else int_field(record, "seq")
        if is_event:
            entry.overflow_place = entry.overflow_place or overflow_place_of(record)
        entry.frame_number = entry.frame_number if entry.frame_number is not None else int_field(record, "frame_number")
        entry.pts_ns = entry.pts_ns if entry.pts_ns is not None else int_field(record, "pts_ns")
        entry.lost_frames = entry.lost_frames if entry.lost_frames is not None else int_field(record, "lost_frames")
        entry.is_camera_gap = entry.is_camera_gap or (is_event and reason == "camera_lost")
    for entry in lost:  # у вытесненного кадра в событии может не быть seq, а у его camera_frame (тот же sensor_ns) он есть
        frame = None if entry.sensor_ns is None else timeline.frame(entry.sensor_ns)
        if entry.seq is None and frame is not None:
            entry.seq = frame.seq
    return sorted(lost, key=lambda entry: entry.t)


def split_by_recording(journal: Journal, lost: list[LostFrame]) -> tuple[list[LostFrame], list[LostFrame]]:
    """Делит потери на потери файла и случившиеся вне записи видео (до старта, после стопа, на паузе).

    Окно неизвестно (записи в журнале нет) или это журнал сцены — судить не по чему, все потери остаются потерями.
    """
    windows = required_windows(journal)
    if journal.is_scene or not windows.is_known:
        return lost, []
    inside: list[LostFrame] = []
    outside: list[LostFrame] = []
    for entry in lost:
        moment = entry.sensor_ns if entry.sensor_ns is not None else entry.t  # у потери камеры ключа нет, ``t`` на той же оси
        (inside if windows.contains(entry.seq or 0, moment) else outside).append(entry)
    return inside, outside


def _outside_section(outside: list[LostFrame]) -> dict:
    """Раздел отчёта о потерях вне записи: всего, по причинам и сами кадры."""
    reasons = Counter(reason for entry in outside for reason in entry.reasons)
    return {"total": len(outside), "by_reason": dict(sorted(reasons.items())), "items": [entry.to_json() for entry in outside]}


@dataclass
class WindowRow:
    """Строка окна: кадр, его числа и то, что выбивается из медианы журнала."""

    frame: FrameSpeed
    offset: int  # положение относительно потерянного кадра (отрицательное — раньше)
    is_lost: bool
    outliers: dict[str, dict]

    def to_json(self, file_time_s: float | None) -> dict:
        frame = self.frame
        return {"offset": self.offset, "seq": frame.seq, "sensor_ns": frame.sensor_ns, "is_lost": self.is_lost,
                "file_time_s": file_time_s, "metrics": frame.metrics, "counters": frame.counters, "flags": frame.flags,
                "outliers": self.outliers}


def _outlier(name: str, value: int, medians: dict[str, float], period_ns: float | None, limit_ns: float | None) -> dict | None:
    """Описание выброса, если ``value`` выше медианы больше чем на ``limit_ns``; иначе ``None``."""
    median = medians.get(name)
    if median is None or limit_ns is None or period_ns is None:
        return None
    excess = value - median
    if excess <= limit_ns:
        return None
    return {"value_ns": value, "median_ns": median, "excess_ns": excess, "period_share": excess / period_ns}


class LostAnalyzer:
    """Готовит окно и подозреваемого для каждого потерянного кадра по одним и тем же медианам журнала."""

    def __init__(self, journal: Journal, timeline: Timeline, thresholds: Thresholds) -> None:
        self.journal = journal
        self.timeline = timeline
        self.index = SpeedIndex(journal, timeline, thresholds)
        self.rows = build_frame_speeds(self.index)
        self.period_ns = frame_period_ns(journal, timeline)
        self.medians = journal_medians(self.rows, self.index)
        self._limit_ns = None if self.period_ns is None else thresholds.lost_outlier_period_fraction * self.period_ns
        self._sensor_times = [row.sensor_ns for row in self.rows]
        self._pipeline_lag_ns = pipeline_lag_ns(self.rows)
        self._clock = ClockActivities(self.index, self.rows, self._limit_ns, self.period_ns)
        self._clock_before_ns = None if self.period_ns is None else int(thresholds.lost_clock_window_periods * self.period_ns)
        self._clock_after_ns = None if self.period_ns is None else int(thresholds.lost_clock_tail_periods * self.period_ns)

    def _split_point(self, lost: LostFrame) -> tuple[int, bool]:
        """Где потерянный кадр в строках: ``(индекс, есть_ли_строка_кадра)``; нет строки — индекс места, куда он встал бы."""
        if lost.sensor_ns is not None:
            index = bisect_left(self._sensor_times, lost.sensor_ns)
            return index, index < len(self._sensor_times) and self._sensor_times[index] == lost.sensor_ns
        if lost.frame_number is not None:  # потеря пачкой: дыра прямо ПЕРЕД кадром, на котором её заметили
            for index, row in enumerate(self.rows):
                frame = self.timeline.frame(row.sensor_ns)
                if frame and frame.camera_frame and int_field(frame.camera_frame, "frame_number") == lost.frame_number:
                    return index, False
        return bisect_left(self._sensor_times, lost.t), False

    def window_of(self, lost: LostFrame, frames_each_side: int, lost_sensor_ns: set[int]) -> list[WindowRow]:
        """Строки ``frames_each_side`` кадров по обе стороны; ``offset`` 0 — сам потерянный кадр, если у него есть строка.

        Без строки кадра (потерян до записи в журнал кадров или потеря пачкой) нуля нет: слева -1, -2.., справа +1, +2..
        """
        split, has_row = self._split_point(lost)
        low = max(split - frames_each_side, 0)
        high = min(split + frames_each_side + (1 if has_row else 0), len(self.rows))
        window = []
        for position in range(low, high):
            row = self.rows[position]
            outliers = {name: found for name, value in row.metrics.items() if (found := _outlier(name, value, self.medians, self.period_ns, self._limit_ns))}
            offset = position - split if has_row or position < split else position - split + 1
            window.append(WindowRow(row, offset, row.sensor_ns in lost_sensor_ns, outliers))
        return window

    def audio_writes_in(self, window: list[WindowRow]) -> dict:
        """Записи звука за время окна (со сдвигом конвейера): сколько, самые большие и те, что выбиваются."""
        if not window:
            return {"count": 0, "max_write_ns": None, "max_lock_wait_ns": None, "outliers": []}
        start_ns = window[0].frame.sensor_ns
        end_ns = window[-1].frame.sensor_ns + self._pipeline_lag_ns
        writes = [w for w in self.index.writes_of_track("audio") if start_ns <= w["write_start_ns"] <= end_ns]
        outliers = []
        for write in writes:
            for name, value in audio_metrics_of_write(write).items():
                found = _outlier(name, value, self.medians, self.period_ns, self._limit_ns)
                if found:
                    outliers.append({"metric": name, "raw_pts_us": write["raw_pts_us"], "write_start_ns": write["write_start_ns"], **found})
        return {
            "count": len(writes),
            "max_write_ns": max((int_field(w, "write_ns") or 0 for w in writes), default=None),
            "max_lock_wait_ns": max((int_field(w, "lock_wait_ns") or 0 for w in writes), default=None),
            "outliers": outliers,
        }

    def analyze(self, lost_frames: list[LostFrame], frames_each_side: int) -> list[dict]:
        lost_sensor_ns = {entry.sensor_ns for entry in lost_frames if entry.sensor_ns is not None}
        items = []
        for lost in lost_frames:
            window = self.window_of(lost, frames_each_side, lost_sensor_ns)
            audio = self.audio_writes_in(window)
            clock = self._clock_section(lost)
            items.append({
                "lost": lost.to_json(),
                "journal_s": self.journal.journal_seconds(lost.t),
                "in_file": lost.sensor_ns is not None and self.timeline.file_time_us_of_frame(lost.sensor_ns) is not None,
                "rows": [row.to_json(self._file_time_s(row.frame.sensor_ns)) for row in window],
                "audio_writes": audio,
                "clock": clock,
                "suspect": clock["suspect"],  # виновника ищем по ЧАСАМ момента потери, а не среди соседей по сенсору
                "ambiguous_links": [row.frame.sensor_ns for row in window if "link_ambiguous" in row.frame.flags],
            })
        return items

    def _camera_gap_moment_ns(self, lost: LostFrame) -> int | None:
        """Оценка момента потери камерой: время сенсора кадра ПОСЛЕ дыры минус (число потерянных × период).

        ``t`` события ``camera_lost`` — момент ОБНАРУЖЕНИЯ (пришёл кадр после дыры), а не потери; время сенсора лежит
        на той же оси BOOTTIME. Кадра после дыры в журнале нет или периода нет — ``None`` (останется ``t`` события).
        """
        if lost.frame_number is None or self.period_ns is None:
            return None
        split, _ = self._split_point(lost)
        if split >= len(self.rows):
            return None
        frame = self.timeline.frame(self.rows[split].sensor_ns)
        if frame is None or frame.camera_frame is None or int_field(frame.camera_frame, "frame_number") != lost.frame_number:
            return None
        return int(self.rows[split].sensor_ns - (lost.lost_frames or 1) * self.period_ns)

    def _clock_section(self, lost: LostFrame) -> dict:
        """Активность всех систем в окне вокруг момента потери по часам; период кадра неизвестен — окна нет.

        Потеря на стороне камеры (``camera_lost``): окно привязано к оценённому моменту потери, виновник в видеопути не
        называется (``suspect = None``, ``note = "camera_side_loss"``), выбросы окна остаются «для справки».
        """
        if self._clock_before_ns is None or self._clock_after_ns is None:
            return {"t": lost.t, "window_from_loss_ns": None, "activities": 0, "by_metric": {}, "queue_depth_max": None, "outliers": [], "consequences": None, "suspect": None}
        if not lost.is_camera_gap:
            return self._clock.report(lost.t, self._clock_before_ns, self._clock_after_ns)
        estimated = self._camera_gap_moment_ns(lost)
        report = self._clock.report(lost.t if estimated is None else estimated, self._clock_before_ns, self._clock_after_ns)
        report.update(suspect=None, note="camera_side_loss", t_source="event_t" if estimated is None else "estimated_from_sensor_time")
        return report

    def _file_time_s(self, sensor_ns: int) -> float | None:
        file_time_us = self.timeline.file_time_us_of_frame(sensor_ns)
        return None if file_time_us is None else file_time_us / 1e6


def build_lost_report(journal: Journal, timeline: Timeline, thresholds: Thresholds, frames_each_side: int | None) -> dict:
    """Отчёт ``lost`` словарём (из него делается и текст, и ``--json``)."""
    analyzer = LostAnalyzer(journal, timeline, thresholds)
    side = thresholds.lost_window_frames if frames_each_side is None else frames_each_side
    lost_frames, outside = split_by_recording(journal, collect_lost_frames(journal, timeline))
    index = analyzer.index
    notes, warnings = [], list(journal.warnings)
    if not index.layer_enabled:
        notes.append(LAYER_OFF_NOTE)
        if index.has_any_speed_records():
            warnings.append("в журнале есть записи слоя Speed & Encoder, хотя в header.layers его нет: использованы как есть")
    elif not index.has_any_speed_records():
        notes.append("слой Speed & Encoder включён, но записей слоя в журнале нет (запись оборвалась до первого пакета?)")
    if analyzer.period_ns is None:
        warnings.append("период кадра неизвестен (мало кадров и нет video.fps): выбросы и подозреваемые не определяются")
    if index.unreadable_records:
        warnings.append(f"записей слоя без ключей связи: {index.unreadable_records}, пропущены")
    return {
        "file": str(journal.path),
        "layer_enabled": index.layer_enabled,
        "period_ns": analyzer.period_ns,
        "window_frames_each_side": side,
        "lost_total": len(lost_frames),
        "outside_recording": _outside_section(outside),  # не потери файла: файл в это время не писался
        "frame_discarded": discard_summary(journal),  # выброшены сознательно: отдельно от потерь, виновник по часам не ищется
        "frame_skipped": skipped_counts(journal),  # намеренные пропуски (sim-11): не потери
        "items": analyzer.analyze(lost_frames, side),
        "notes": notes,
        "warnings": warnings,
    }
