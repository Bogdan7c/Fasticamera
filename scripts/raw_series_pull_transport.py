"""Выбор способа доставки байтов с телефона: прямой TCP или adb, с откатом на adb, если прямой недоступен."""

from __future__ import annotations

from device_thermal_log import AdbRunner
from raw_series_pull_common import AdbStreamer, FileTransport, Reporter
from raw_series_pull_config import TRANSPORT_ADB, TRANSPORT_DIRECT
from raw_series_pull_direct import DirectTcpTransport, ListenerLauncher, launch_adb_listener, phone_wifi_address
from raw_series_pull_download import AdbTransport

NO_WIFI_ADDRESS_MESSAGE = "прямой TCP недоступен: у телефона нет IPv4-адреса в Wi-Fi (wlan0), качаю через adb"


def choose_transport(
    requested: str,
    streams: int,
    port_base: int,
    run_adb: AdbRunner,
    serial: str,
    report: Reporter,
    stream_adb: AdbStreamer | None = None,
    launch_listener: ListenerLauncher = launch_adb_listener,
) -> FileTransport:
    """Способ по флагу ``--transport``; если просили прямой, а адреса Wi-Fi нет, — adb и строка о причине."""
    if requested == TRANSPORT_DIRECT:
        address = phone_wifi_address(run_adb, serial)
        if address is not None:
            return DirectTcpTransport(serial, address, port_base, streams, launch_listener)
        report(NO_WIFI_ADDRESS_MESSAGE)
    elif requested != TRANSPORT_ADB:
        raise ValueError(f"неизвестный способ доставки: {requested}")
    return AdbTransport(serial, stream_adb, streams)
