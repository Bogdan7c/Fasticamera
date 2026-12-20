"""Настройки сетевого забора («приложение раздаёт»): сроки, поиск, замер. Значения по умолчанию — из конфига.

Сроки собраны в неизменяемые наборы, чтобы тесты подставляли маленькие (доли секунды) и не ждали настоящих.
"""

from __future__ import annotations

import subprocess
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path

from raw_series_pull_common import Clock
from raw_series_pull_config import (
    APP_CONTROL_TIMEOUT_SECONDS,
    APP_DEFAULT_PORT,
    APP_IDENTIFY_TIMEOUT_SECONDS,
    APP_INFO_CACHE_SECONDS,
    APP_PIECE_BYTES,
    APP_POLL_SECONDS,
    APP_RECONNECT_PAUSE_SECONDS,
    APP_RECONNECT_WINDOW_SECONDS,
    APP_STREAM_SILENCE_SECONDS,
    DISCOVERY_BATCH_SIZE,
    DISCOVERY_CONNECT_TIMEOUT_SECONDS,
    DISCOVERY_IP_COMMAND,
    DISCOVERY_SHORTEST_PREFIX,
    DISCOVERY_TOTAL_SECONDS,
    PROBE_BUCKET_SECONDS,
    PROBE_WARMUP_SECONDS,
    REMEMBERED_PHONE_FILE,
)


@dataclass(frozen=True)
class AppTiming:
    """Сроки общения с приложением: короткие запросы, молчание потока, окно переподключения."""

    control_timeout_seconds: float = APP_CONTROL_TIMEOUT_SECONDS
    identify_timeout_seconds: float = APP_IDENTIFY_TIMEOUT_SECONDS
    stream_silence_seconds: float = APP_STREAM_SILENCE_SECONDS
    reconnect_window_seconds: float = APP_RECONNECT_WINDOW_SECONDS
    reconnect_pause_seconds: float = APP_RECONNECT_PAUSE_SECONDS
    poll_seconds: float = APP_POLL_SECONDS
    info_cache_seconds: float = APP_INFO_CACHE_SECONDS


@dataclass(frozen=True)
class DiscoverySettings:
    """Как искать телефон: порт службы, сроки перебора, самая крупная подсеть."""

    port: int = APP_DEFAULT_PORT
    connect_timeout_seconds: float = DISCOVERY_CONNECT_TIMEOUT_SECONDS
    total_seconds: float = DISCOVERY_TOTAL_SECONDS
    shortest_prefix: int = DISCOVERY_SHORTEST_PREFIX
    batch_size: int = DISCOVERY_BATCH_SIZE


@dataclass(frozen=True)
class ProbeSettings:
    """Замер потолка канала: длительность, число потоков, прогрев (не считается) и ширина «секунды» для мин/макс."""

    seconds: float
    streams: int
    warmup_seconds: float = PROBE_WARMUP_SECONDS
    bucket_seconds: float = PROBE_BUCKET_SECONDS


def run_ip_command() -> str:
    """Настоящий ``ip -j -4 addr``: вывод как текст JSON. Подменяется в тестах."""
    completed = subprocess.run(DISCOVERY_IP_COMMAND, capture_output=True, text=True, errors="replace", check=False)
    if completed.returncode != 0:
        raise OSError(completed.stderr.strip() or f"ip завершился с кодом {completed.returncode}")
    return completed.stdout


@dataclass
class AppServices:
    """Всё, чем способ «приложение» касается внешнего мира: команда ``ip``, файл запомненного адреса, сроки, часы, размер части."""

    run_ip: Callable[[], str] = run_ip_command
    remembered_phone_file: Path = field(default_factory=lambda: REMEMBERED_PHONE_FILE)
    timing: AppTiming = field(default_factory=AppTiming)
    discovery: DiscoverySettings = field(default_factory=DiscoverySettings)
    clock: Clock = time.monotonic
    piece_bytes: int = APP_PIECE_BYTES
    probe_warmup_seconds: float = PROBE_WARMUP_SECONDS
    probe_bucket_seconds: float = PROBE_BUCKET_SECONDS
