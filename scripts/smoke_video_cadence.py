"""Частота и ровность кадров ФАЙЛА по меткам времени пакетов видеодорожки (для сценария ``video-budget``).

Зачем отдельно от ``avg_frame_rate`` ``ffprobe``: средняя частота контейнера скрывает дыры. Файл, потерявший 30 кадров
подряд посреди минуты, и файл с ровными 59,5 к/с дают почти одну среднюю, а для видеопути это разные поломки. Здесь
считается: частота ``(кадров − 1) / (последняя метка − первая)``, гистограмма промежутков между соседними кадрами в
периодах кадра, число пропавших кадров и самый длинный промежуток.

Модуль чистый (только числа), поэтому проверяется синтетическими рядами меток без телефона и ``ffprobe``.
"""

from __future__ import annotations

from dataclasses import dataclass, field

GAP_BINS = ("<0.5", "1", "2", "3", "4", "5+")
"""Корзины промежутка в периодах кадра: ``<0.5`` — кадры почти слиплись (дубль), ``1`` — норма, дальше пропуски."""

PAUSE_GAP_MIN_SECONDS = 0.2
"""Короче этого промежуток не считается следом паузы записи: так выглядит обычный сбой, а не пауза."""

PAUSE_GAP_SLACK_SECONDS = 1.0
"""Промежуток-пауза не должен быть длиннее самого действия паузы больше чем на это (иначе это ещё и сбой)."""


@dataclass(frozen=True)
class PauseAllowance:
    """Сколько времени записи законно «пустое»: действие паузы в плане. ``None`` вместо него — паузы не было."""

    action_seconds: float


@dataclass(frozen=True)
class Cadence:
    """Ровность кадров файла."""

    frames: int
    target_fps: int
    fps: float | None
    ratio: float | None
    missing_frames: int
    longest_gap_ms: float
    longest_gap_periods: float
    gap_histogram: dict[str, int] = field(default_factory=dict)
    pause_gap_ms: float | None = None

    def as_json(self) -> dict:
        """Поля для строки ``VIDEO_BUDGET_ROW`` (пустые и нулевые не пишутся)."""
        data: dict = {"frames": self.frames, "target_fps": self.target_fps, "missing_frames": self.missing_frames}
        if self.fps is not None:
            data["fps"] = round(self.fps, 3)
        if self.ratio is not None:
            data["fps_ratio"] = round(self.ratio, 4)
        if self.frames >= 2:
            data["longest_gap_ms"] = round(self.longest_gap_ms, 2)
            data["longest_gap_periods"] = round(self.longest_gap_periods, 2)
            data["gap_histogram"] = {name: count for name, count in self.gap_histogram.items() if count}
        if self.pause_gap_ms is not None:
            data["pause_gap_ms"] = round(self.pause_gap_ms, 1)
        return data


def video_timestamps(probe: dict) -> list[float]:
    """Метки показа (``pts``) пакетов ПЕРВОЙ видеодорожки, по возрастанию.

    Метки сортируются: у кадров с B-кадрами порядок пакетов в файле — порядок декодирования, а не показа.
    Пакеты без метки пропускаются (их число в частоту не входит: кадра без времени не существует).
    """
    streams = [item for item in probe.get("streams") or [] if isinstance(item, dict)]
    video = next((item for item in streams if item.get("codec_type") == "video"), None)
    if video is None:
        return []
    index = video.get("index")
    stamps: list[float] = []
    for packet in probe.get("packets") or []:
        if not isinstance(packet, dict) or packet.get("stream_index") != index:
            continue
        try:
            stamps.append(float(packet["pts_time"]))
        except (KeyError, TypeError, ValueError):
            continue
    return sorted(stamps)


def _bin_of(ratio: float) -> str:
    if ratio < 0.5:
        return GAP_BINS[0]
    rounded = int(ratio + 0.5)
    return str(rounded) if rounded <= 4 else GAP_BINS[5]


def measure_cadence(stamps: list[float], target_fps: int, pause: PauseAllowance | None = None) -> Cadence:
    """Частота и промежутки по меткам ``stamps`` (секунды, в любом порядке: сортируются здесь) против частоты плана ``target_fps``.

    Пропавшие кадры: промежуток в ``r`` периодов (округлено) прячет ``r − 1`` кадров. Если в плане была пауза записи,
    ОДИН самый длинный промежуток законно пуст, когда он не короче ``PAUSE_GAP_MIN_SECONDS`` и не длиннее действия
    паузы больше чем на ``PAUSE_GAP_SLACK_SECONDS``: он вынимается и из времени, и из пропавших кадров и печатается
    отдельно как ``pause_gap_ms``. Всё, что длиннее, остаётся сбоем.
    """
    stamps = sorted(stamps)
    frames = len(stamps)
    if frames < 2 or target_fps <= 0:
        return Cadence(frames, target_fps, None, None, 0, 0.0, 0.0, {name: 0 for name in GAP_BINS})
    period = 1.0 / target_fps
    gaps = [later - earlier for earlier, later in zip(stamps, stamps[1:])]
    excused_index = None
    if pause is not None:
        longest = max(range(len(gaps)), key=gaps.__getitem__)
        if PAUSE_GAP_MIN_SECONDS <= gaps[longest] <= pause.action_seconds + PAUSE_GAP_SLACK_SECONDS:
            excused_index = longest
    histogram = {name: 0 for name in GAP_BINS}
    missing = 0
    for index, gap in enumerate(gaps):
        if index == excused_index:
            continue
        histogram[_bin_of(gap / period)] += 1
        periods = int(gap / period + 0.5)
        if periods >= 2:
            missing += periods - 1
    counted_gaps = [gap for index, gap in enumerate(gaps) if index != excused_index]
    span = sum(counted_gaps)
    fps = (len(counted_gaps)) / span if span > 0 else None
    longest_gap = max(counted_gaps) if counted_gaps else 0.0
    return Cadence(
        frames=frames,
        target_fps=target_fps,
        fps=fps,
        ratio=fps / target_fps if fps is not None else None,
        missing_frames=missing,
        longest_gap_ms=longest_gap * 1000.0,
        longest_gap_periods=longest_gap / period,
        gap_histogram=histogram,
        pause_gap_ms=gaps[excused_index] * 1000.0 if excused_index is not None else None,
    )
