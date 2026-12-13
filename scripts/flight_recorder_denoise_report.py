"""Команда ``denoise``: шумодав на отрезке записи — сбросы с причинами и частотой, история, совмещение, связи с событиями.

    denoise <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--per second|frame] [--min-history N] [--json]

Отрезок выбирается так же, как у ``stab``/``time``: ``--from/--to`` — секунды ВИДЕОФАЙЛА (кадр попадает, если явная запись
пакета журнала ставит его в этот отрезок), ``--seq-from/--seq-to`` — номера кадров камеры, иначе вся запись без предыстории.

Что в отчёте:

  * сбросы памяти ОДНИМ списком эпизодов (E35): сброс на видеокарте и его эхо на процессоре — один эпизод с реальным
    кадром N и задержкой эха; у каждого — причина процессора и причина запроса, вердикт видеокарты, связи с событиями
    вокруг (смена плана зума, потока, объектива), движение (статусы совмещения и ожидаемая ошибка) и чем сброс объяснён;
  * частота сбросов: в среднем и пик в любую секунду (первый кадр цепочки и предыстория не считаются);
  * совмещение: распределение статусов и моделей, статусы плиток;
  * кадры с короткой историей (меньше ``--min-history`` кадров): по ``denoise_frame.history.frames_held`` и по средней
    ``n_eff`` сводки ``denoise_readout``;
  * строки по секундам файла (умолчание) или по кадрам.

Слой выключен — отчёт честно говорит об этом и строит сбросы из событий основы (``denoise_reset``/``denoise_gpu_reset``).
"""

from __future__ import annotations

import statistics
from dataclasses import dataclass

from flight_recorder_config import Thresholds
from flight_recorder_denoise import (
    HISTORY_OUTCOMES,
    LAYER_OFF_NOTE,
    NANOSECONDS_PER_SECOND,
    DenoiseIndex,
    number_of,
    sub,
)
from flight_recorder_denoise_burst import describe_burst, find_rejected_bursts
from flight_recorder_denoise_join import (
    ResetEpisode,
    align_tile_grid,
    build_episodes,
    effective_min_history,
    history_of,
    is_short_history,
    link_episode,
    peak_count_per_second,
    tile_status_counts,
)
from flight_recorder_denoise_zones import derived_frame_values, derived_zone_values
from flight_recorder_log import Journal, str_field
from flight_recorder_stab_report import in_selection
from flight_recorder_time import MICROSECONDS_PER_SECOND, TimeSelection
from flight_recorder_timeline import Timeline

PER_SECOND = "second"
PER_FRAME = "frame"


@dataclass(frozen=True)
class SelectableRow:
    """То, что нужно выбору отрезка (``flight_recorder_stab_report.in_selection``): кадр, время в файле, предыстория."""

    seq: int
    sensor_ns: int
    file_time_us: int | None
    prehistory: bool


def _counts(values: list[str | None]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for value in values:
        counts[str(value) if value is not None else "?"] = counts.get(str(value) if value is not None else "?", 0) + 1
    return dict(sorted(counts.items(), key=lambda item: (-item[1], item[0])))


def _ranges(seqs: list[int]) -> list[dict]:
    """Подряд идущие ``seq`` одним диапазоном: ``[{seq_from, seq_to, frames}]``."""
    ranges: list[dict] = []
    for seq in sorted(seqs):
        if ranges and seq == ranges[-1]["seq_to"] + 1:
            ranges[-1]["seq_to"] = seq
            ranges[-1]["frames"] += 1
        else:
            ranges.append({"seq_from": seq, "seq_to": seq, "frames": 1})
    return ranges


def _readout_zone_means(index: DenoiseIndex, frame: dict) -> tuple[list[float], float | None]:
    """Средняя ``n_eff`` по зонам сводки ``denoise_readout`` кадра (зоны без значения пропущены) и по кадру целиком."""
    for summary in index.summary_of("denoise_readout", frame["sensor_ns"]):
        zone_means = [entry["value"] for entry in derived_zone_values(summary, "mean_n_eff") if entry["value"] is not None]
        return zone_means, derived_frame_values(summary).get("mean_n_eff")
    return [], None


def _history_report(index: DenoiseIndex, frames: list[dict], min_history: int) -> dict:
    """Кадры с историей короче ``min_history``: по записи кадра и по ЗОНАМ ``n_eff`` сводки ``denoise_readout``.

    По сводке кадр «короткий», если короткая хотя бы ОДНА зона: средняя по кадру прячет человека в паре зон из десятков.
    """
    held = [(frame, is_short_history(frame, min_history)) for frame in frames if frame.get("outcome") in HISTORY_OUTCOMES]
    known = [(frame, short) for frame, short in held if short is not None]
    counts = [history_of(frame)[0] for frame, _ in known]
    short = [frame["seq"] for frame, is_short in known if is_short]
    readout: list[tuple[int, list[float], float | None, int]] = []  # (seq, средняя n_eff по зонам, по кадру, порог кадра)
    for frame in frames:
        zone_means, frame_mean = _readout_zone_means(index, frame)
        if zone_means:
            # Порог тот же, что у ``is_short_history``: не выше предела накопления кадра (иначе при limit < порога короткими были бы все).
            readout.append((frame["seq"], zone_means, frame_mean, effective_min_history(frame, min_history)))
    zone_short = [seq for seq, zones, _, threshold in readout if min(zones) < threshold]
    frame_means = [(mean, threshold) for _, _, mean, threshold in readout if mean is not None]
    return {
        "min_history": min_history,
        "frames_with_history": len(held),
        "frames_without_history_field": len(held) - len(known),
        "short_frames": len(short),
        "short_ranges": _ranges(short),
        "frames_held_min": min(counts, default=None),
        "frames_held_median": statistics.median(counts) if counts else None,
        "readout": {
            "frames_with_summary": len(readout),
            "mean_n_eff_median": statistics.median(mean for mean, _ in frame_means) if frame_means else None,
            "short_frames": len(zone_short),  # хотя бы одна зона короче порога
            "short_ranges": _ranges(zone_short),
            "short_zones_total": sum(1 for _, zones, _, threshold in readout for mean in zones if mean < threshold),
            "min_zone_mean_n_eff": min((min(zones) for _, zones, _, _ in readout), default=None),
            "frame_mean_short_frames": sum(1 for mean, threshold in frame_means if mean < threshold),
        },
    }


def _align_report(index: DenoiseIndex, frames: list[dict]) -> dict:
    """Вердикты совмещения на видеокарте для кадров отрезка и статусы плиток (если копия плиток снята)."""
    aligns = [index.aligns_by_key[key] for key in ((frame["seq"], frame["sensor_ns"]) for frame in frames) if key in index.aligns_by_key]
    tiles: dict[str, int] = {}
    grids = set()
    with_tiles = 0
    for align in aligns:
        per_tile = tile_status_counts(align)
        with_tiles += 1 if per_tile else 0
        for status, count in per_tile.items():
            tiles[status] = tiles.get(status, 0) + count
        grid = align_tile_grid(align)
        if grid is not None:
            grids.add(grid)
    return {
        "records": len(aligns),
        "status": _counts([str_field(align, "status") for align in aligns]),
        "model": _counts([str_field(align, "model") for align in aligns]),
        "soft_rebases": sum(1 for align in aligns if align.get("soft_rebase") is True),
        "promoted_keyframes": sum(1 for align in aligns if align.get("promoted_keyframe") is True),
        "records_with_tiles": with_tiles,
        "tile_status": dict(sorted(tiles.items(), key=lambda item: (-item[1], item[0]))),
        "tile_grids": sorted([list(grid) for grid in grids]),
        "expected_error_px_max": max((v for v in (number_of(align, "expected_error_px") for align in aligns) if v is not None), default=None),
    }


def _burst_report(index: DenoiseIndex, timeline: Timeline, thresholds: Thresholds, selected) -> dict:
    """Провалы истории (кадры, где отвергнута большая доля истории, хотя сброса могло не быть) внутри отрезка."""
    entries = []
    for burst in find_rejected_bursts(index, thresholds, include_prehistory=True):
        first = burst.first
        row = SelectableRow(first.seq, first.sensor_ns, timeline.file_time_us_of_frame(first.sensor_ns), index.journal.is_prehistory(first.key()))
        if not selected(row):
            continue
        entries.append(
            {**burst.to_json(), "file_time_s": None if row.file_time_us is None else row.file_time_us / MICROSECONDS_PER_SECOND,
             "prehistory": row.prehistory, "description": describe_burst(burst, thresholds)}
        )
    return {"threshold": thresholds.denoise_burst_rejected_share, "count": len(entries), "list": entries}


def _episode_entry(index: DenoiseIndex, timeline: Timeline, thresholds: Thresholds, episode: ResetEpisode) -> dict:
    file_time_us = timeline.file_time_us_of_frame(episode.sensor_ns)
    links = link_episode(index, episode, thresholds)
    return {
        **episode.to_json(), "file_time_s": None if file_time_us is None else file_time_us / MICROSECONDS_PER_SECOND,
        "counts_toward_frequency": episode.counts_toward_frequency, "links": links.to_json(),
    }


def _reset_report(episodes: list[ResetEpisode], entries: list[dict], span_s: float | None) -> dict:
    counted = [episode for episode in episodes if episode.counts_toward_frequency]
    times = sorted(episode.t for episode in counted)
    return {
        "episodes": len(episodes),
        "counted": len(counted),
        "by_kind": _counts([episode.kind for episode in episodes]),
        "by_reason": _counts([episode.reason for episode in episodes]),
        "by_cause": _counts([episode.cause for episode in episodes if episode.cause is not None]),
        "per_second_mean": None if not span_s else len(counted) / span_s,
        "per_second_peak": peak_count_per_second(times),
        "explained": sum(1 for entry in entries if entry["counts_toward_frequency"] and entry["links"]["explained_by"]),
        "list": entries,
    }


def _frame_row(index: DenoiseIndex, timeline: Timeline, frame: dict, episodes_by_seq: dict[int, ResetEpisode]) -> dict:
    """Строка ``--per frame``: один кадр шумодава со статусом совмещения и пометкой эпизода сброса."""
    held, limit = history_of(frame)
    restart = sub(frame, "restart")
    align = index.aligns_by_key.get((frame["seq"], frame["sensor_ns"]))
    file_time_us = timeline.file_time_us_of_frame(frame["sensor_ns"])
    episode = episodes_by_seq.get(frame["seq"])
    return {
        "seq": frame["seq"], "file_time_s": None if file_time_us is None else file_time_us / MICROSECONDS_PER_SECOND,
        "outcome": frame.get("outcome"), "restart_reason": restart.get("reason"), "cause": restart.get("cause"),
        "frames_held": held, "limit": limit, "planned_gpu_mode": frame.get("planned_gpu_mode"),
        "align_status": None if align is None else align.get("status"), "usable_tiles": None if align is None else align.get("usable_tiles"),
        "inlier_tiles": None if align is None else align.get("inlier_tiles"), "reset_episode": None if episode is None else episode.kind,
    }


def _second_rows(index: DenoiseIndex, timeline: Timeline, frames: list[dict], episodes: list[ResetEpisode], min_history: int) -> list[dict]:
    """Строки ``--per second``: группа кадров секунды файла; кадры без связи с файлом — отдельной группой в конце."""
    groups: dict[int | None, list[dict]] = {}
    for frame in frames:
        file_time_us = timeline.file_time_us_of_frame(frame["sensor_ns"])
        groups.setdefault(None if file_time_us is None else file_time_us // MICROSECONDS_PER_SECOND, []).append(frame)
    rows = []
    for second in sorted(key for key in groups if key is not None) + ([None] if None in groups else []):
        members = groups[second]
        seqs = {frame["seq"] for frame in members}
        with_history = [frame for frame in members if frame.get("outcome") in HISTORY_OUTCOMES]
        held = [count for count in (history_of(frame)[0] for frame in with_history) if count is not None]
        rows.append(
            {
                "label": "без времени файла" if second is None else f"файл {second} с", "frames": len(members),
                "outcomes": _counts([frame.get("outcome") for frame in members]),
                "resets": sum(1 for episode in episodes if episode.seq in seqs and episode.counts_toward_frequency),
                "gpu_resets": sum(1 for episode in episodes if episode.seq in seqs and episode.gpu is not None),
                "frames_held_min": min(held, default=None), "short_history_frames": sum(1 for frame in with_history if is_short_history(frame, min_history)),
                "align_status": _align_report(index, members)["status"],
            }
        )
    return rows


def build_denoise_report(
    journal: Journal, timeline: Timeline, thresholds: Thresholds, selection: TimeSelection, per: str, min_history: int
) -> dict:
    """Отчёт ``denoise`` словарём (из него делается и текст, и ``--json``)."""
    index = DenoiseIndex(journal)
    notes: list[str] = []
    warnings = list(journal.warnings)
    report: dict = {
        "file": str(journal.path), "layer_enabled": index.layer_enabled, "selection": selection.describe(), "per": per,
        "min_history": min_history, "frames": 0, "notes": notes, "warnings": warnings, "problems": [],
        "lane_records_lost": index.lane_records_lost, "outcomes": {}, "policy": {}, "refusals": {}, "resets": None,
        "alignment": None, "history": None, "history_bursts": None, "rows": [],
    }
    if not index.layer_enabled:
        notes.append(LAYER_OFF_NOTE)
    if index.unreadable_records:
        warnings.append(f"записей шумодава без ключа кадра: {index.unreadable_records}, пропущены")
    warnings.extend(index.unreadable_summaries)
    if index.lane_records_lost:
        warnings.append(f"полоса processing потеряла {index.lane_records_lost} записей: числа ниже могут быть неполными")

    def selected(row: SelectableRow) -> bool:
        return in_selection(row, selection)  # type: ignore[arg-type]  # в выборе нужны только seq, file_time_us, prehistory

    frames = [
        frame for frame in index.frames
        if selected(SelectableRow(frame["seq"], frame["sensor_ns"], timeline.file_time_us_of_frame(frame["sensor_ns"]), journal.is_prehistory(frame)))
    ]
    episodes = [
        episode for episode in build_episodes(index, thresholds)
        if selected(SelectableRow(episode.seq, episode.sensor_ns, timeline.file_time_us_of_frame(episode.sensor_ns), episode.prehistory))
    ]
    report["frames"] = len(frames)
    if not frames and not episodes:
        report["problems"].append(f"в отрезке ({selection.describe()}) нет ни кадров шумодава, ни сбросов")
        return report
    report["outcomes"] = _counts([frame.get("outcome") for frame in frames])
    report["policy"] = {
        name: _counts([str_field(sub(frame, "policy"), name) for frame in frames]) for name in ("state", "context", "strength")
    }
    report["refusals"] = _counts([str_field(frame, "refusal") for frame in frames if frame.get("outcome") in ("refused", "failed")])
    # Длина отрезка для средней частоты: по кадрам шумодава, а у выключенного слоя (кадров нет) — по времени самих сбросов.
    times = [frame["t"] for frame in frames] or [episode.t for episode in episodes]
    span_s = (max(times) - min(times)) / NANOSECONDS_PER_SECOND if len(times) > 1 else None
    entries = [_episode_entry(index, timeline, thresholds, episode) for episode in episodes]
    report["resets"] = _reset_report(episodes, entries, span_s)
    report["alignment"] = _align_report(index, frames)
    report["history_bursts"] = _burst_report(index, timeline, thresholds, selected)
    report["history"] = _history_report(index, frames, min_history) if frames else None
    episodes_by_seq = {episode.seq: episode for episode in episodes}
    if per == PER_FRAME:
        report["rows"] = [_frame_row(index, timeline, frame, episodes_by_seq) for frame in frames]
    else:
        report["rows"] = _second_rows(index, timeline, frames, episodes, min_history)
    unlinked = sum(1 for frame in frames if timeline.file_time_us_of_frame(frame["sensor_ns"]) is None)
    if unlinked and per == PER_SECOND:
        notes.append(f"кадров без связи с пакетом файла: {unlinked} — они собраны в группу «без времени файла»")
    return report
