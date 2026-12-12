"""Числа слоя «Speed & Encoder» по кадрам: строка кадра, задержки цепочки, медианы журнала, перцентили.

Строка кадра (``FrameSpeed``) собирает всё, что журнал знает про время кадра: стадии процессора (``video_step_cpu``
и остаток до ``video_step.cpu_ns``), стадии видеокарты, очередь, и путь пакета: показ кодеру, задержка кодера,
ожидание очереди записи, замок, запись. Нет записи — нет числа (``None`` не подставляется нулём).

Формулы интервалов (все в нс, один источник для ``at``, ``lost``, ``time`` и аномалий):
    * показ кодеру           = ``encoder_present.t`` − ``encoder_submit.t``
    * задержка кодера        = ``encoder_output.dequeued_ns`` − ``encoder_present.t``
    * ожидание места в очереди (handoff) = ``encoder_output.handoff_wait_ns`` (пишет сам слив)
    * ожидание очереди записи = ``muxer_write.write_start_ns`` − (``encoder_output.dequeued_ns`` + handoff);
      считается только для ``write_mode = decoupled``; в нём и копия пакета в очередь, и ожидание писателя;
      у пакета с ``buffered_before_start`` (ждал старта муксера) не считается: флаг ``buffered_before_start``
    * замок = ``muxer_write.lock_wait_ns``; запись = ``muxer_write.write_ns``
Отрицательный интервал — не число, а признак разъехавшихся часов или неверной связи: он НЕ попадает в статистику,
а кадр получает флаг ``negative:<имя>``.
"""

from __future__ import annotations

import statistics
from dataclasses import dataclass, field

from flight_recorder_config import MIN_INTERVALS_FOR_MEDIAN
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_speed import SpeedIndex, EncoderChain, LinkState
from flight_recorder_timeline import FrameRecords, Timeline

CPU_STAGES = ("collect", "prepare", "record", "encoder", "submit", "finish")

# Показатели времени в порядке показа: имя -> подпись. Имя — ключ в JSON.
METRIC_LABELS: dict[str, str] = {
    "cpu_total": "процессор шага, всего (video_step.cpu_ns)",
    "cpu_collect": "  процессор: сбор прошлого слота",
    "cpu_prepare": "  процессор: подготовка кадра",
    "cpu_record": "  процессор: запись команд",
    "cpu_encoder": "  процессор: работа с картинками кодера",
    "cpu_submit": "  процессор: vkQueueSubmit",
    "cpu_finish": "  процессор: учёт и показы кодеру",
    "cpu_unaccounted": "  процессор: неразмеченная склейка",
    "gpu_total": "видеокарта шага, всего",
    "gpu_denoise_align": "  видеокарта: шумодав (выравнивание)",
    "gpu_isp_warp": "  видеокарта: ISP/варп",
    "gpu_encoder_compose": "  видеокарта: сборка кадра кодера",
    "encoder_present_delay": "показ кодеру (подача -> показ)",
    "encoder_latency": "задержка кодера (показ -> пакет)",
    "writer_handoff_wait": "ожидание места в очереди записи",
    "writer_queue_wait": "ожидание очереди записи (до начала записи)",
    "muxer_lock_wait": "замок муксера (видео)",
    "muxer_write": "запись в файл (видео)",
    "audio_muxer_lock_wait": "замок муксера (звук)",
    "audio_muxer_write": "запись в файл (звук)",
    # Интервалы окна «по часам» команды lost (в таблицах кадров их нет):
    "encoder_present_call": "вызов показа кодеру",
    "drain_dequeue_wait": "слив кодера: ожидание пакета",
    "drain_busy": "слив кодера: занят пакетом",
}
# Показатели, по которым судят «главного подозреваемого» (по одному на причину): имя показателя -> причина.
SUSPECT_GROUP_OF_METRIC: dict[str, str] = {
    "muxer_write": "запись в файл",
    "audio_muxer_write": "запись в файл (звук)",
    "muxer_lock_wait": "замок муксера",
    "audio_muxer_lock_wait": "замок муксера (звук)",
    "writer_handoff_wait": "очередь записи",
    "writer_queue_wait": "очередь записи",
    "encoder_latency": "кодер",
    "encoder_present_delay": "показ кодеру",
    "encoder_present_call": "показ кодеру (вызов)",
    "drain_dequeue_wait": "кодер (слив ждал пакет)",
    "drain_busy": "поток слива",
    "gpu_total": "видеокарта",
    "cpu_total": "процессор",
}


@dataclass
class FrameSpeed:
    """Всё про время одного кадра камеры; ``metrics`` — нс, ``counters`` — штуки."""

    sensor_ns: int
    seq: int | None
    prehistory: bool
    metrics: dict[str, int] = field(default_factory=dict)
    counters: dict[str, int] = field(default_factory=dict)
    flags: list[str] = field(default_factory=list)
    chain: EncoderChain | None = None  # основной показ кодеру кадра (живая подача)
    write: dict | None = None  # запись пакета кадра в файл (видео): через цепочку или, без неё, через пакет файла


def _non_negative(name: str, value: int, metrics: dict[str, int], flags: list[str]) -> None:
    """Кладёт интервал в ``metrics``; отрицательный — только флаг (это разъезд часов/связи, а не время)."""
    if value < 0:
        flags.append(f"negative:{name}")
    else:
        metrics[name] = value


def chain_intervals(chain: EncoderChain) -> tuple[dict[str, int], dict[str, int], list[str]]:
    """Интервалы и счётчики цепочки: ``(metrics, counters, flags)``. Формулы — в докстринге модуля."""
    metrics: dict[str, int] = {}
    counters: dict[str, int] = {}
    flags: list[str] = []
    present, submit, output, write = chain.present, chain.submit, chain.output, chain.write
    if submit is not None:
        _non_negative("encoder_present_delay", present["t"] - submit["t"], metrics, flags)
    in_flight = int_field(present, "in_flight_after")
    if in_flight is not None:
        counters["in_flight_after"] = in_flight
    if chain.is_ambiguous:
        flags.append("link_ambiguous")
    if output is None:
        return metrics, counters, flags
    _non_negative("encoder_latency", output["dequeued_ns"] - present["t"], metrics, flags)
    handoff_wait = int_field(output, "handoff_wait_ns")
    if handoff_wait is not None:
        metrics["writer_handoff_wait"] = handoff_wait
    depth = int_field(output, "queue_depth")
    if depth is not None:
        counters["queue_depth"] = depth
    if write is not None:
        lock_wait, write_ns = int_field(write, "lock_wait_ns"), int_field(write, "write_ns")
        if lock_wait is not None:
            metrics["muxer_lock_wait"] = lock_wait
        if write_ns is not None:
            metrics["muxer_write"] = write_ns
        if write.get("buffered_before_start") is True:
            flags.append("buffered_before_start")  # ждал старта муксера в буфере: «очередь записи» тут не про писателя
        elif str_field(output, "write_mode") == "decoupled":
            _non_negative("writer_queue_wait", write["write_start_ns"] - (output["dequeued_ns"] + (handoff_wait or 0)), metrics, flags)
    return metrics, counters, flags


def _step_metrics(index: SpeedIndex, frame: FrameRecords, metrics: dict[str, int], counters: dict[str, int], flags: list[str]) -> None:
    base_step = frame.video_steps[0] if frame.video_steps else None
    cpu_total = int_field(base_step, "cpu_ns") if base_step else None
    if cpu_total is not None:
        metrics["cpu_total"] = cpu_total
    gpu = frame.video_step_gpus[0] if frame.video_step_gpus else None
    if gpu is not None:
        for name, key in (("gpu_total", "gpu_total_ns"), ("gpu_denoise_align", "denoise_align_ns"),
                          ("gpu_isp_warp", "isp_warp_ns"), ("gpu_encoder_compose", "encoder_compose_ns")):
            value = int_field(gpu, key)
            if value is not None:
                metrics[name] = value
    step_cpu = index.step_cpu_of(frame.seq, frame.sensor_ns)
    if step_cpu is None:
        return
    stage_sum = 0
    for stage in CPU_STAGES:
        value = int_field(step_cpu, f"{stage}_ns")
        if value is not None:
            metrics[f"cpu_{stage}"] = value
            stage_sum += value
    if cpu_total is not None:
        remainder = cpu_total - stage_sum
        if remainder < 0:  # по контракту сумма стадий не больше полного времени шага
            flags.append("negative:cpu_unaccounted")
        else:
            metrics["cpu_unaccounted"] = remainder
    for name in ("queued_frames", "encoder_images_in_flight", "encoder_images_held"):
        value = int_field(step_cpu, name)
        if value is not None:
            counters[name] = value


def build_frame_speeds(index: SpeedIndex) -> list[FrameSpeed]:
    """Строка на каждый кадр камеры журнала (по возрастанию ``sensor_ns``)."""
    rows = []
    for sensor_ns in sorted(index.timeline.frames):
        frame = index.timeline.frames[sensor_ns]
        reference = frame.camera_frame or (frame.video_steps[0] if frame.video_steps else None)
        row = FrameSpeed(sensor_ns, frame.seq, index.journal.is_prehistory(reference) if reference else False)
        _step_metrics(index, frame, row.metrics, row.counters, row.flags)
        chains = index.chains_of_frame(sensor_ns)
        if chains:
            row.chain = chains[0]
            metrics, counters, flags = chain_intervals(row.chain)
            row.metrics.update(metrics)
            row.counters.update(counters)
            row.flags.extend(flags)
        row.write = index.video_write_of_frame(sensor_ns)
        if row.write is not None:  # запись и замок не зависят от связи с encoder_output (её может не быть)
            for name, key in (("muxer_lock_wait", "lock_wait_ns"), ("muxer_write", "write_ns")):
                value = int_field(row.write, key)
                if value is not None:
                    row.metrics[name] = value
        rows.append(row)
    return rows


# ---- период кадра, медианы, перцентили ----


def frame_period_ns(journal: Journal, timeline: Timeline) -> float | None:
    """Период кадра: медиана интервалов сенсора между соседними ``seq`` (как у ``anomalies``), иначе из ``video.fps``."""
    ordered = sorted(timeline.seq_to_sensor_ns.items())
    steps = [b[1] - a[1] for a, b in zip(ordered, ordered[1:]) if b[0] == a[0] + 1]
    if len(steps) >= MIN_INTERVALS_FOR_MEDIAN:
        return statistics.median(steps)
    video = journal.header.get("video")
    fps = video.get("fps") if isinstance(video, dict) else None
    return 1e9 / fps if isinstance(fps, (int, float)) and not isinstance(fps, bool) and fps > 0 else None


def percentile(values: list[int], fraction: float) -> float:
    """Перцентиль с линейной интерполяцией между соседними рангами (как numpy ``linear``); ``values`` не пуст."""
    ordered = sorted(values)
    position = fraction * (len(ordered) - 1)
    low = int(position)
    high = min(low + 1, len(ordered) - 1)
    return ordered[low] + (ordered[high] - ordered[low]) * (position - low)


def metric_stats(values: list[int], period_ns: float | None) -> dict:
    """Число, p50/p95/max (нс) и средняя доля периода кадра (``None``, если периода нет)."""
    share = None if not period_ns else statistics.fmean(values) / period_ns
    return {
        "count": len(values),
        "p50_ns": percentile(values, 0.5),
        "p95_ns": percentile(values, 0.95),
        "max_ns": max(values),
        "mean_period_share": share,
    }


def journal_medians(rows: list[FrameSpeed], index: SpeedIndex) -> dict[str, float]:
    """Медиана каждого показателя по записи (без предыстории); мало значений для медианы — показателя нет в ответе.

    Запись и замок судятся по ВСЕМ сэмплам файла (видео и звук вместе): звук держит тот же замок и пишется в тот же файл.
    """
    samples: dict[str, list[int]] = {}
    for row in rows:
        if row.prehistory:
            continue
        for name, value in row.metrics.items():
            samples.setdefault(name, []).append(value)
    medians = {name: statistics.median(values) for name, values in samples.items() if len(values) >= MIN_INTERVALS_FOR_MEDIAN}
    for metric_pair, key in ((("muxer_write", "audio_muxer_write"), "write_ns"), (("muxer_lock_wait", "audio_muxer_lock_wait"), "lock_wait_ns")):
        values = [v for w in index.writes if not index.journal.is_prehistory(w) and (v := int_field(w, key)) is not None]
        if len(values) >= MIN_INTERVALS_FOR_MEDIAN:
            for name in metric_pair:
                medians[name] = statistics.median(values)
    return medians


def pipeline_lag_ns(rows: list[FrameSpeed]) -> int:
    """Типичный сдвиг «съёмка кадра -> начало записи его пакета в файл» (медиана); нет связанных записей — 0.

    Нужен, чтобы отнести запись звука (у неё нет кадра) к отрезку по времени сенсора: пакет кадра пишется позже съёмки.
    """
    lags = [row.write["write_start_ns"] - row.sensor_ns for row in rows if row.write is not None]
    return int(statistics.median(lags)) if lags else 0


def audio_metrics_of_write(write: dict) -> dict[str, int]:
    """Показатели записи звука (``audio_muxer_write``/``audio_muxer_lock_wait``); у видео они в цепочке кадра."""
    metrics: dict[str, int] = {}
    for name, key in (("audio_muxer_write", "write_ns"), ("audio_muxer_lock_wait", "lock_wait_ns")):
        value = int_field(write, key)
        if value is not None:
            metrics[name] = value
    return metrics


def link_problem_text(chain: EncoderChain) -> str | None:
    """Текст про неоднозначную связь показ <-> пакет (или пакет <-> запись); ``None``, если связь не спорная."""
    if chain.output_state is LinkState.AMBIGUOUS:
        pts = ", ".join(str(output.get("raw_pts_us")) for output in chain.output_candidates) or "к одному пакету подходит несколько показов"
        return f"НЕОДНОЗНАЧНО: показ кодеру pts_ns={chain.present.get('pts_ns')} подходит к нескольким пакетам/показам (raw_pts_us: {pts}); пакет не выбран"
    if chain.write_state is LinkState.AMBIGUOUS:
        raw = chain.output.get("raw_pts_us") if chain.output else "?"
        return f"НЕОДНОЗНАЧНО: пакету raw_pts_us={raw} соответствует несколько записей muxer_write; запись не выбрана"
    return None


def format_ms(value_ns: float | int | None, digits: int = 2) -> str:
    """Нс -> «мс» с заданным числом знаков; нет значения — «-» (не нуль: «нет записи» и «0» разные вещи)."""
    return "-" if value_ns is None else f"{value_ns / 1e6:.{digits}f}"
