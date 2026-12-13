"""Провал истории шумодава: кадры, на которых временной слой отверг большую часть накопленной истории (сессия 04).

Провал «шум вспыхнул» не всегда сопровождается сбросом памяти. Резкий сдвиг сцены, которого гироскоп не видел, даёт на
кадре ``denoise_align{fallback_gyro}``, процессор ПРОДОЛЖАЕТ складывать кадр (``denoise_frame{outcome: folded}``, сброса нет),
а шейдер временного слоя отвергает почти всю историю: у ячеек отличие от прошлого не укладывается в шум. Единственный след
такого провала — сводка ``denoise_temporal``: доля отказов среди оценённых ячеек кадра.

Правило: на кадре ``(отказ + необъяснимое) / (полное доверие + частичное + отказ + необъяснимое) ≥ denoise_burst_rejected_share``
И оценённых ячеек не меньше ``denoise_burst_min_evaluated_share`` площади выхода (кадр без истории — первый кадр, сброс — не
судится: оценивать нечего). Подряд идущие такие кадры (разрыв не больше ``denoise_burst_gap_frames`` кадров) — один провал.

Почему «доля по кадру, а не по зонам»: нормальное движение занимает часть кадра (на стенде предмет в ~2 % кадра даёт 1–3 %
отказов, а провал сцены — 65–92 %); зоны нужны, чтобы назвать, ГДЕ именно, а не чтобы решать, был ли провал.

Провал, у которого первый кадр уже объявлен сбросом памяти (сброс на видеокарте или перезапуск процессора), НЕ повторяется
отдельной аномалией: его называют проверки сбросов; в отчёте ``denoise`` он остаётся с пометкой.
"""

from __future__ import annotations

from dataclasses import dataclass

from flight_recorder_config import Thresholds
from flight_recorder_denoise import DenoiseIndex, sub
from flight_recorder_denoise_join import motion_digest
from flight_recorder_denoise_zones import frame_counts
from flight_recorder_zones import ParsedSummary, zone_rects

TEMPORAL_STAGE = "denoise_temporal"
TOP_ZONES = 4  # сколько самых затронутых зон называть в находке
EVALUATED_FIELDS = ("full_trust_cells", "partial_trust_cells", "rejected_cells", "unexplained_cells")
REFUSED_FIELDS = ("rejected_cells", "unexplained_cells")


@dataclass(frozen=True)
class FrameRejection:
    """Итог проверки истории одного кадра по сводке ``denoise_temporal``."""

    seq: int
    sensor_ns: int
    t: int  # метка записи кадра процессора (отправка шага), а не сводки после fence
    evaluated_cells: int
    refused_cells: int
    total_cells: int
    summary: ParsedSummary

    @property
    def share(self) -> float:
        return self.refused_cells / self.evaluated_cells

    def key(self) -> dict:
        return {"t": self.t, "seq": self.seq, "sensor_ns": self.sensor_ns}


@dataclass(frozen=True)
class RejectedBurst:
    """Серия кадров с отвергнутой историей и всё, что нужно, чтобы её понять: совмещение, исход процессора, зоны."""

    frames: tuple[FrameRejection, ...]
    cpu_outcome: str | None
    cpu_restart_reason: str | None
    alignment: dict | None  # motion_digest кадра: статус, модель, плитки
    reset_on_first_frame: str | None  # «gpu_fallback_reset» / «cpu_restart»: первый кадр уже объявлен сбросом памяти
    zones: tuple[dict, ...]  # самые затронутые зоны первого кадра
    zones_over_threshold: int  # сколько зон первого кадра не ниже порога доли отказов

    @property
    def first(self) -> FrameRejection:
        return self.frames[0]

    @property
    def peak(self) -> FrameRejection:
        return max(self.frames, key=lambda frame: frame.share)

    def to_json(self) -> dict:
        peak = self.peak
        return {
            "seq": self.first.seq, "sensor_ns": self.first.sensor_ns, "seq_to": self.frames[-1].seq, "frames": len(self.frames),
            "rejected_share_first": self.first.share, "rejected_share_peak": peak.share, "peak_seq": peak.seq,
            "evaluated_cells": self.first.evaluated_cells, "refused_cells": self.first.refused_cells,
            "cpu_outcome": self.cpu_outcome, "cpu_restart_reason": self.cpu_restart_reason, "alignment": self.alignment,
            "reset_on_first_frame": self.reset_on_first_frame, "zones": list(self.zones),
            "zones_over_threshold": self.zones_over_threshold, "zones_total": self.first.summary.zone_count,
            "grid": [self.first.summary.columns, self.first.summary.rows],
        }


def _sum_fields(counts: dict[str, int], names: tuple[str, ...]) -> int | None:
    """Сумма полей кадра; нет хотя бы одного поля — ``None`` (сводка другой версии: кадр не судится, а не считается нулём)."""
    return None if any(name not in counts for name in names) else sum(counts[name] for name in names)


def frame_rejections(index: DenoiseIndex, thresholds: Thresholds) -> list[FrameRejection]:
    """Кадры, у которых есть что судить: временная сводка с достаточным числом оценённых ячеек (по возрастанию ``seq``)."""
    result: list[FrameRejection] = []
    for sensor_ns, summaries in index.summaries.get(TEMPORAL_STAGE, {}).items():
        summary = summaries[0]
        if summary.seq is None:
            continue
        counts = frame_counts(summary)
        evaluated, refused = _sum_fields(counts, EVALUATED_FIELDS), _sum_fields(counts, REFUSED_FIELDS)
        if evaluated is None or refused is None or evaluated < thresholds.denoise_burst_min_evaluated_share * summary.units:
            continue
        frame = index.frames_by_key.get((summary.seq, sensor_ns))
        t = frame["t"] if frame is not None else summary.record["t"]
        result.append(FrameRejection(summary.seq, sensor_ns, t, evaluated, refused, summary.units, summary))
    return sorted(result, key=lambda item: (item.sensor_ns, item.seq))


def _affected_zones(frame: FrameRejection, threshold: float) -> tuple[tuple[dict, ...], int]:
    """Самые затронутые зоны кадра (доля отказов среди оценённых ячеек зоны; сначала зоны не ниже порога, иначе просто худшие)
    и сколько зон не ниже порога."""
    summary = frame.summary
    entries = []
    for zone, rect in enumerate(zone_rects(summary)):
        evaluated = sum(summary.fields[name][zone] for name in EVALUATED_FIELDS)
        refused = sum(summary.fields[name][zone] for name in REFUSED_FIELDS)
        if evaluated > 0:
            column, row = zone % summary.columns, zone // summary.columns
            entries.append({"zone": f"c{column}r{row}", "column": column, "row": row, "rect": [rect.x0, rect.y0, rect.x1, rect.y1],
                            "rejected_share": refused / evaluated, "evaluated_cells": evaluated})
    entries.sort(key=lambda entry: (-entry["rejected_share"], entry["row"], entry["column"]))
    over = [entry for entry in entries if entry["rejected_share"] >= threshold]
    return tuple((over or entries)[:TOP_ZONES]), len(over)


def _reset_on(index: DenoiseIndex, frame: FrameRejection) -> str | None:
    """Объявлен ли кадр сбросом памяти: тогда провал истории — следствие сброса, а не отдельная беда."""
    key = (frame.seq, frame.sensor_ns)
    if any(reset.key == key for reset in index.gpu_resets()):
        return "gpu_fallback_reset"
    if any(restart.key == key for restart in index.cpu_restarts()):
        return "cpu_restart"
    return None


def find_rejected_bursts(index: DenoiseIndex, thresholds: Thresholds, *, include_prehistory: bool = False) -> list[RejectedBurst]:
    """Провалы истории по возрастанию кадра. Предыстория (до записи) по умолчанию не судится, как у остальных проверок слоя."""
    over = [
        frame for frame in frame_rejections(index, thresholds)
        if frame.share >= thresholds.denoise_burst_rejected_share and (include_prehistory or not index.journal.is_prehistory(frame.key()))
    ]
    runs: list[list[FrameRejection]] = []
    for frame in over:
        if runs and frame.seq - runs[-1][-1].seq <= thresholds.denoise_burst_gap_frames + 1:
            runs[-1].append(frame)
        else:
            runs.append([frame])
    bursts = []
    for run in runs:
        first = run[0]
        cpu_frame = index.frames_by_key.get((first.seq, first.sensor_ns))
        restart = sub(cpu_frame or {}, "restart")
        zones, zones_over = _affected_zones(first, thresholds.denoise_burst_rejected_share)
        bursts.append(
            RejectedBurst(
                frames=tuple(run),
                cpu_outcome=None if cpu_frame is None else cpu_frame.get("outcome"),
                cpu_restart_reason=restart.get("reason"),
                alignment=None if cpu_frame is None else motion_digest(index, cpu_frame),
                reset_on_first_frame=_reset_on(index, first),
                zones=zones,
                zones_over_threshold=zones_over,
            )
        )
    return bursts


def describe_burst(burst: RejectedBurst, thresholds: Thresholds) -> str:
    """Одна строка для ``anomalies`` и ``denoise``: что случилось на кадре, что о нём знают процессор и видеокарта, где в кадре."""
    first, peak = burst.first, burst.peak
    where = f"seq {first.seq}" if len(burst.frames) == 1 else f"seq {first.seq}..{burst.frames[-1].seq} ({len(burst.frames)} кадров, пик {peak.share:.0%} на seq {peak.seq})"
    cpu = "процессор: " + (burst.cpu_outcome or "записи кадра нет") + (f" ({burst.cpu_restart_reason})" if burst.cpu_restart_reason else "")
    alignment = burst.alignment
    gpu = (
        "видеокарта: записи совмещения нет" if alignment is None else
        f"видеокарта: {alignment['status']}/{alignment['model']}, плиток согласных {alignment['inlier_tiles']} из годных {alignment['usable_tiles']} (нужно {alignment['required_inliers']})"
    )
    zones = ", ".join(f"{zone['zone']} {zone['rejected_share']:.0%}" for zone in burst.zones) or "н/д"
    return (
        f"история отвергнута: {where}, на первом кадре отказов {first.share:.0%} оценённых ячеек (порог {thresholds.denoise_burst_rejected_share:.0%}, "
        f"{first.refused_cells} из {first.evaluated_cells}); {cpu}; {gpu}; зон не ниже порога {burst.zones_over_threshold} из {first.summary.zone_count} "
        f"(сетка {first.summary.columns}x{first.summary.rows}), сильнее всего: {zones}"
    )
