"""Команда ``probe``: замер потолка канала ПК ↔ телефон тем же сервером приложения (``GET /v1/probe``).

Сервер отдаёт бесконечный поток из памяти без диска, поэтому замер показывает именно Wi-Fi и сам сервер, а не
накопитель телефона. Считаем так: первая секунда — разгон TCP, в среднее не входит; дальше — среднее за остаток,
минимум и максимум по «секундам» (окнам ``bucket_seconds``), и байты каждого потока отдельно.
"""

from __future__ import annotations

import threading
from dataclasses import dataclass

from raw_series_pull_app_http import AppConnection, ConnectionLost, Endpoint, ProtocolViolation
from raw_series_pull_app_settings import AppTiming, ProbeSettings
from raw_series_pull_common import Clock, PullError, Reporter, format_bytes, format_rate
from raw_series_pull_config import APP_RECEIVE_CHUNK_BYTES

PROBE_PATH = "/v1/probe"


@dataclass(frozen=True)
class ProbeResult:
    """Итог замера: скорости в байтах в секунду, байты по потокам (с разгоном) и сколько секунд вошло в среднее."""

    per_stream_bytes: tuple[int, ...]
    average_rate: float
    min_rate: float
    max_rate: float
    counted_seconds: float


def summarize_probe(
    samples_by_stream: list[list[tuple[float, int]]], settings: ProbeSettings
) -> ProbeResult:
    """Считает итог по отсчётам ``(секунды от старта, байтов)`` каждого потока. Чистая функция — тесты гоняют её без сети."""
    counted_seconds = settings.seconds - settings.warmup_seconds
    bucket_count = int(counted_seconds / settings.bucket_seconds + 1e-9)
    bucket_bytes = [0] * max(bucket_count, 0)
    counted_bytes = 0
    for samples in samples_by_stream:
        for moment, size in samples:
            if moment < settings.warmup_seconds or moment >= settings.seconds:
                continue
            counted_bytes += size
            index = int((moment - settings.warmup_seconds) / settings.bucket_seconds)
            if index < bucket_count:
                bucket_bytes[index] += size
    average = counted_bytes / counted_seconds if counted_seconds > 0 else 0.0
    rates = [size / settings.bucket_seconds for size in bucket_bytes] or [average]
    return ProbeResult(
        per_stream_bytes=tuple(sum(size for _, size in samples) for samples in samples_by_stream),
        average_rate=average,
        min_rate=min(rates),
        max_rate=max(rates),
        counted_seconds=counted_seconds,
    )


def describe_probe(result: ProbeResult, settings: ProbeSettings) -> str:
    lines = [f"замер канала: {settings.streams} потоков, {settings.seconds:g} с (первые {settings.warmup_seconds:g} с — разгон, не считаются)"]
    for number, size in enumerate(result.per_stream_bytes, start=1):
        lines.append(f"  поток {number}: {format_bytes(size)}")
    lines.append(f"  всего принято: {format_bytes(sum(result.per_stream_bytes))}")
    lines.append(
        f"  среднее {format_rate(result.average_rate)}, за секунду: минимум {format_rate(result.min_rate)}, "
        f"максимум {format_rate(result.max_rate)}"
    )
    return "\n".join(lines)


def _read_probe_stream(
    endpoint: Endpoint,
    timing: AppTiming,
    clock: Clock,
    started_at: float,
    seconds: float,
    stop: threading.Event,
    samples: list[tuple[float, int]],
    failures: list[str],
) -> None:
    """Один поток замера: читает ``/v1/probe``, пока не выйдет срок или не попросят остановиться."""
    connection = AppConnection(endpoint, timing.control_timeout_seconds, timing.poll_seconds)
    buffer = memoryview(bytearray(APP_RECEIVE_CHUNK_BYTES))
    try:
        connection.send_request("GET", PROBE_PATH)
        head = None
        while head is None:
            if stop.is_set() or clock() - started_at >= seconds:
                return
            head = connection.try_read_head()
        if head.status != 200:
            failures.append(f"приложение ответило на {PROBE_PATH} статусом {head.status}")
            return
        while not stop.is_set() and clock() - started_at < seconds:
            try:
                count = connection.receive_body_into(buffer)
            except TimeoutError:
                continue
            if count == 0:
                failures.append("приложение закрыло поток замера раньше срока")
                return
            samples.append((clock() - started_at, count))
    except (ConnectionLost, ProtocolViolation) as error:
        failures.append(str(error))
    finally:
        connection.close()


def run_probe(endpoint: Endpoint, settings: ProbeSettings, timing: AppTiming, clock: Clock, report: Reporter) -> ProbeResult:
    """Замер ``settings.streams`` потоками в течение ``settings.seconds``; сбой любого потока — ``PullError``."""
    stop = threading.Event()
    started_at = clock()
    samples_by_stream: list[list[tuple[float, int]]] = [[] for _ in range(settings.streams)]
    failures: list[str] = []
    threads = [
        threading.Thread(
            target=_read_probe_stream,
            args=(endpoint, timing, clock, started_at, settings.seconds, stop, samples, failures),
            name=f"probe-{index}",
            daemon=True,
        )
        for index, samples in enumerate(samples_by_stream)
    ]
    for thread in threads:
        thread.start()
    try:
        for thread in threads:
            thread.join()
    except BaseException:
        stop.set()  # Ctrl+C: потоки выходят за долю секунды
        for thread in threads:
            thread.join()
        raise
    if failures:
        raise PullError(f"замер оборвался: {failures[0]}")
    result = summarize_probe(samples_by_stream, settings)
    report(describe_probe(result, settings))
    return result
