"""Выбор способа общения с телефоном: приложение раздаёт по сети или прежний путь через adb; команда ``probe``.

Забору (``raw_series_pull``) нужны две вещи: хранилище записей (``PhoneRecordStore``) и способ доставки байтов
(``FileTransport``). Здесь они собираются парой в ``Backend``:

* ``app`` — приложение раздаёт сцены (``/v1``): adb не нужен вовсе, ни один процесс adb не запускается;
* ``direct`` / ``adb`` — прежний путь: списки и удаление через adb, байты прямым TCP или ``adb exec-out``;
* ``auto`` (по умолчанию) — приложение раздаёт → ``app``; не раздаёт → прежний путь с одной строкой о причине.
  Чужой пакет, другая версия протокола, два телефона — не повод откатываться: это ошибка с объяснением.
"""

from __future__ import annotations

from argparse import Namespace
from collections.abc import Callable
from dataclasses import dataclass

from device_thermal_log import AdbRunner, ThermalLogError, find_device_serial
from raw_series_pull_app_control import AppControl
from raw_series_pull_app_discovery import FoundPhone, NoPhoneError, PhoneFinder, parse_host_argument
from raw_series_pull_app_http import Endpoint
from raw_series_pull_app_probe import run_probe
from raw_series_pull_app_records import AppRecords
from raw_series_pull_app_settings import AppServices, ProbeSettings
from raw_series_pull_app_transport import AppTransport
from raw_series_pull_common import AdbStreamer, FileTransport, Reporter
from raw_series_pull_config import EXIT_OK, TRANSPORT_APP, TRANSPORT_AUTO, TRANSPORT_DIRECT
from raw_series_pull_direct import ListenerLauncher
from raw_series_pull_phone import PhoneRecords
from raw_series_pull_store import PhoneRecordStore
from raw_series_pull_transport import choose_transport


@dataclass
class Backend:
    """Хранилище записей + способ доставки байтов (транспорт создаётся лениво: ``list`` его не требует)."""

    store: PhoneRecordStore
    make_transport: Callable[[], FileTransport]
    close: Callable[[], None]


def explicit_host_of(args: Namespace, services: AppServices) -> Endpoint | None:
    """``--host`` как адрес; не указан — ``None``; неверный — ``ValueError`` (вызывающий превратит в «неверный вызов»)."""
    return parse_host_argument(args.host, services.discovery.port) if args.host else None


def open_backend(
    args: Namespace,
    run_adb: AdbRunner,
    environment: dict[str, str],
    report: Reporter,
    stream_adb: AdbStreamer | None,
    launch_listener: ListenerLauncher,
    services: AppServices,
) -> Backend:
    """Выбирает способ по ``--transport``. Нет телефона вовсе — ``NoPhoneError`` (код выхода 2)."""
    fallback_reason: str | None = None
    if args.transport in (TRANSPORT_AUTO, TRANSPORT_APP):
        found = PhoneFinder(args.package, services, report).find(explicit_host_of(args, services))
        if isinstance(found, FoundPhone):
            return _app_backend(found, args, services, report)
        if args.transport == TRANSPORT_APP:
            raise NoPhoneError(f"приложение с раздачей сцен не найдено: {found.reason}")
        fallback_reason = found.reason
        report(f"приложение не раздаёт сцены ({found.reason}); иду прежним путём через adb")
    return _adb_backend(args, run_adb, environment, report, stream_adb, launch_listener, fallback_reason)


def _app_backend(found: FoundPhone, args: Namespace, services: AppServices, report: Reporter) -> Backend:
    report(f"телефон найден: {found.endpoint} ({found.info.device or 'без имени'}), качаю через приложение")
    control = AppControl(found.endpoint, services.timing, services.clock)
    # Один транспорт на всё: и манифесты (в ``list``), и файлы (в ``pull``) идут его соединениями и ждут съёмку одинаково.
    transport = AppTransport(
        found.endpoint, getattr(args, "streams", 1), services.timing, services.clock, report, services.piece_bytes
    )

    def close() -> None:
        control.close()
        transport.close()

    return Backend(AppRecords(control, transport), lambda: transport, close)


def _adb_backend(
    args: Namespace,
    run_adb: AdbRunner,
    environment: dict[str, str],
    report: Reporter,
    stream_adb: AdbStreamer | None,
    launch_listener: ListenerLauncher,
    fallback_reason: str | None,
) -> Backend:
    try:
        serial = find_device_serial(run_adb, environment)
    except ThermalLogError as error:
        if fallback_reason is None:
            raise NoPhoneError(str(error)) from error
        raise NoPhoneError(f"телефон не найден: приложение — {fallback_reason}; adb — {error}") from error
    requested = TRANSPORT_DIRECT if args.transport == TRANSPORT_AUTO else args.transport
    streams, port_base = getattr(args, "streams", 1), getattr(args, "port_base", 0)

    def make_transport() -> FileTransport:
        return choose_transport(requested, streams, port_base, run_adb, serial, report, stream_adb, launch_listener)

    return Backend(PhoneRecords(run_adb, serial, args.package), make_transport, lambda: None)


def run_probe_command(args: Namespace, services: AppServices, report: Reporter) -> int:
    """``probe``: найти телефон (только приложение, adb не нужен) и замерить потолок канала."""
    found = PhoneFinder(args.package, services, report).find(explicit_host_of(args, services))
    if not isinstance(found, FoundPhone):
        raise NoPhoneError(f"приложение с раздачей сцен не найдено: {found.reason}")
    settings = ProbeSettings(
        seconds=args.seconds,
        streams=args.streams,
        warmup_seconds=services.probe_warmup_seconds,
        bucket_seconds=services.probe_bucket_seconds,
    )
    run_probe(found.endpoint, settings, services.timing, services.clock, report)
    return EXIT_OK
