"""Аномалии слоя «Speed & Encoder» (сессия 02, E7): пороги из ``flight_recorder_thresholds.toml``.

    slow_muxer_write            запись сэмпла в файл (видео и звук) дольше доли периода кадра
    long_muxer_lock_wait        ожидание замка муксера дольше доли периода кадра
    encoder_latency_excess      задержка кодера выше медианы своего журнала больше чем на долю периода
    writer_queue_backlog        в очереди записи не меньше порога пакетов
    encoder_present_failed      показ кадра кодеру не удался
    performance_hint_failed     подсказка системе: отчёт или обновление цели не отправлены
    speed_link_ambiguous        связь показ <-> пакет (или пакет <-> запись) неоднозначна

Слой выключен (``header.layers``) — все проверки молча пропускаются: записей слоя нет, и это не «ВНИМАНИЕ» на кадр.
Модуль не импортирует ``flight_recorder_anomalies`` (тот вызывает его): сборщик аномалий приходит протоколом ``AnomalySink``.
"""

from __future__ import annotations

import statistics
from typing import Protocol

from flight_recorder_config import MIN_INTERVALS_FOR_MEDIAN, Thresholds
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_speed import SpeedIndex
from flight_recorder_speed_frames import chain_intervals, format_ms, link_problem_text
from flight_recorder_timeline import Timeline


class AnomalySink(Protocol):
    """Куда складывать аномалии (``_Collector`` из ``flight_recorder_anomalies``)."""

    def add(self, kind: str, record: dict, text: str, *, frame_ref: dict | None = None) -> None: ...


def find_speed_anomalies(
    journal: Journal, timeline: Timeline, thresholds: Thresholds, period_ns: float | None, sink: AnomalySink, warnings: list[str]
) -> None:
    index = SpeedIndex(journal, timeline, thresholds)
    if not index.layer_enabled:
        return
    _failures_and_backlog(index, thresholds, sink)
    _ambiguous_links(index, sink)
    if period_ns is None:
        warnings.append(
            "проверки слоя Speed & Encoder по времени (slow_muxer_write, long_muxer_lock_wait, encoder_latency_excess) пропущены: период кадра неизвестен"
        )
        return
    _slow_writes_and_locks(index, thresholds, period_ns, sink)
    _encoder_latency_excess(index, thresholds, period_ns, journal, sink)


def _frame_of_write(index: SpeedIndex, write: dict) -> dict | None:
    chain = index.chain_of_write(write)
    return None if chain is None else {"sensor_ns": chain.present["sensor_ns"]}


def _failures_and_backlog(index: SpeedIndex, thresholds: Thresholds, sink: AnomalySink) -> None:
    for present in index.presents:
        if str_field(present, "outcome") == "failed":
            sink.add("encoder_present_failed", present, f"показ кадра кодеру не удался: pts_ns={present.get('pts_ns')} kind={present.get('kind')}")
    for hint in index.hints_by_key.values():
        if hint.get("report") == "failed" or hint.get("target_update") == "failed":
            sink.add("performance_hint_failed", hint, f"подсказка системе не отправлена: отчёт {hint.get('report')}, цель {hint.get('target_update')}")
    for output in index.outputs:  # глубина лежит на самом пакете: судим и пакеты без однозначной связи с показом
        depth = int_field(output, "queue_depth")
        if depth is not None and depth >= thresholds.writer_queue_backlog_depth:
            chain = index.chain_of_output(output)
            sink.add(
                "writer_queue_backlog", output,
                f"очередь записи глубиной {depth} (порог {thresholds.writer_queue_backlog_depth}): raw_pts_us={output.get('raw_pts_us')}",
                frame_ref=None if chain is None else chain.present,
            )


def _ambiguous_links(index: SpeedIndex, sink: AnomalySink) -> None:
    for chain in index.ambiguous_chains():
        sink.add("speed_link_ambiguous", chain.present, link_problem_text(chain) or "связь неоднозначна", frame_ref=chain.present)


def _slow_writes_and_locks(index: SpeedIndex, thresholds: Thresholds, period_ns: float, sink: AnomalySink) -> None:
    write_limit = thresholds.muxer_write_period_fraction * period_ns
    lock_limit = thresholds.muxer_lock_wait_period_fraction * period_ns
    for write in index.writes:
        frame_ref = _frame_of_write(index, write)
        write_ns, lock_wait_ns = int_field(write, "write_ns"), int_field(write, "lock_wait_ns")
        label = f"{write.get('track')} raw_pts_us={write.get('raw_pts_us')}"
        if write_ns is not None and write_ns > write_limit:
            sink.add(
                "slow_muxer_write", write,
                f"запись в файл {format_ms(write_ns)} мс ({label}; порог {format_ms(write_limit)} мс = {thresholds.muxer_write_period_fraction:g} x период кадра {format_ms(period_ns)} мс)",
                frame_ref=frame_ref,
            )
        if lock_wait_ns is not None and lock_wait_ns > lock_limit:
            sink.add(
                "long_muxer_lock_wait", write,
                f"ожидание замка муксера {format_ms(lock_wait_ns)} мс ({label}; порог {format_ms(lock_limit)} мс = {thresholds.muxer_lock_wait_period_fraction:g} x период кадра)",
                frame_ref=frame_ref,
            )


def _encoder_latency_excess(index: SpeedIndex, thresholds: Thresholds, period_ns: float, journal: Journal, sink: AnomalySink) -> None:
    latencies = [(chain, chain_intervals(chain)[0].get("encoder_latency")) for chain in index.chains if chain.output is not None]
    known = [(chain, value) for chain, value in latencies if value is not None]
    typical_sample = [value for chain, value in known if not journal.is_prehistory(chain.present)]
    if len(typical_sample) < MIN_INTERVALS_FOR_MEDIAN:
        return
    typical_ns = statistics.median(typical_sample)
    limit_ns = typical_ns + thresholds.encoder_latency_excess_period_fraction * period_ns
    for chain, value in known:
        if value > limit_ns:
            sink.add(
                "encoder_latency_excess", chain.output,
                f"задержка кодера {format_ms(value)} мс (порог {format_ms(limit_ns)} мс = обычное {format_ms(typical_ns)} мс "
                f"+ {thresholds.encoder_latency_excess_period_fraction:g} x период кадра {format_ms(period_ns)} мс)",
                frame_ref=chain.present,
            )
