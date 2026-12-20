"""Поиск телефона с включённой раздачей сцен: ``--host`` → запомненный адрес → перебор частной подсети ПК.

Файрвол ПК режет входящие, поэтому никакого broadcast/mDNS: ПК сам стучится исходящими TCP на порт службы по
каждому адресу своей домашней подсети (интерфейсы — из ``ip -j -4 addr``; туннели, контейнеры и подсети крупнее
/22 пропускаются). Срок подключения короткий, перебор идёт пачкой неблокирующих сокетов, весь поиск укладывается в бюджет.

Своего телефона узнаём по ``/v1/info``: имя службы, версия протокола, пакет. Результат поиска — тип, а не ``None``:
``FoundPhone`` (нашли), ``NotFound`` (никого; причина для строки человеку, при ``auto`` это повод идти через adb) и
исключение ``PhoneConflictError`` (чужой пакет, другая версия протокола, два телефона): угадывать тут нельзя.
"""

from __future__ import annotations

import errno
import ipaddress
import json
import resource
import selectors
import socket
import time
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path

from raw_series_pull_app_control import ServerInfo, protocol_mismatch_text, try_fetch_info
from raw_series_pull_app_http import Endpoint
from raw_series_pull_app_settings import AppServices
from raw_series_pull_common import Reporter
from raw_series_pull_config import (
    APP_PROTOCOL_VERSION,
    DISCOVERY_SKIPPED_INTERFACE_PREFIXES,
    DISCOVERY_SPARE_FILE_DESCRIPTORS,
)

IDENTIFY_WORKERS = 8


class NoPhoneError(RuntimeError):
    """Телефона с раздачей нет или с ним нельзя работать (текст — для человека): код выхода 2."""


class PhoneConflictError(NoPhoneError):
    """Нашлось, но выбирать молча нельзя: чужой пакет, другая версия протокола, несколько телефонов."""


@dataclass(frozen=True)
class FoundPhone:
    endpoint: Endpoint
    info: ServerInfo


@dataclass(frozen=True)
class NotFound:
    reason: str


@dataclass(frozen=True)
class LocalSubnet:
    """Частная подсеть ПК: интерфейс, сеть и собственный адрес (его не проверяем)."""

    interface: str
    network: ipaddress.IPv4Network
    own_address: ipaddress.IPv4Address


def parse_host_argument(text: str, default_port: int) -> Endpoint:
    """``АДРЕС`` или ``АДРЕС:ПОРТ`` из ``--host``. Неверное — ``ValueError`` с причиной."""
    host, separator, port_text = text.partition(":")
    if not host:
        raise ValueError("пустой адрес")
    port = default_port
    if separator:
        if not port_text.isdigit() or not 1 <= int(port_text) <= 65535:
            raise ValueError(f"порт {port_text!r} не число от 1 до 65535")
        port = int(port_text)
    return Endpoint(host, port)


def parse_local_subnets(ip_json: str, shortest_prefix: int) -> list[LocalSubnet]:
    """Подсети из вывода ``ip -j -4 addr``: только частные, не туннели/контейнеры, не крупнее ``/shortest_prefix``."""
    subnets: list[LocalSubnet] = []
    for interface in json.loads(ip_json):
        name = str(interface.get("ifname", ""))
        if name.startswith(DISCOVERY_SKIPPED_INTERFACE_PREFIXES):
            continue
        for address_info in interface.get("addr_info", []):
            if address_info.get("family") != "inet":
                continue
            address = ipaddress.IPv4Address(address_info["local"])
            prefix = int(address_info["prefixlen"])
            # Loopback отсекается по имени интерфейса (``lo``): адрес сам по себе годится как «частный».
            usable = address.is_private and not address.is_link_local
            if usable and shortest_prefix <= prefix <= 30:
                subnets.append(LocalSubnet(name, ipaddress.IPv4Network((address, prefix), strict=False), address))
    return subnets


def candidate_hosts(subnets: list[LocalSubnet]) -> list[str]:
    """Адреса для проверки: все хосты подсетей, кроме самого ПК; повторы (две подсети на одну сеть) убраны."""
    hosts: dict[str, None] = {}
    for subnet in subnets:
        for host in subnet.network.hosts():
            if host != subnet.own_address:
                hosts[str(host)] = None
    return list(hosts)


def _open_ports_in_batch(hosts: list[str], port: int, timeout_seconds: float) -> list[str]:
    """Неблокирующие подключения ко всем ``hosts`` разом; возвращает те, где порт открыт за срок."""
    selector = selectors.DefaultSelector()
    open_hosts: list[str] = []
    pending = 0
    for host in hosts:
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.setblocking(False)
        code = sock.connect_ex((host, port))
        if code == 0:
            open_hosts.append(host)
            sock.close()
        elif code in (errno.EINPROGRESS, errno.EWOULDBLOCK):
            selector.register(sock, selectors.EVENT_WRITE, host)
            pending += 1
        else:
            sock.close()  # отказ сразу (порт закрыт, сеть недоступна)
    deadline = time.monotonic() + timeout_seconds
    try:
        while pending and (left := deadline - time.monotonic()) > 0:
            for key, _ in selector.select(left):
                if key.fileobj.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR) == 0:  # type: ignore[union-attr]
                    open_hosts.append(key.data)
                selector.unregister(key.fileobj)
                key.fileobj.close()  # type: ignore[union-attr]
                pending -= 1
    finally:
        for key in list(selector.get_map().values()):
            selector.unregister(key.fileobj)
            key.fileobj.close()  # type: ignore[union-attr]
        selector.close()
    return open_hosts


def _affordable_batch_size(wanted: int) -> int:
    """Пачка не больше того, что позволяет лимит открытых файлов процесса (запас под остальное оставлен)."""
    soft_limit, _ = resource.getrlimit(resource.RLIMIT_NOFILE)
    if soft_limit == resource.RLIM_INFINITY:
        return wanted
    return max(1, min(wanted, soft_limit - DISCOVERY_SPARE_FILE_DESCRIPTORS))


def _batches(hosts: list[str], size: int) -> Iterator[list[str]]:
    for start in range(0, len(hosts), size):
        yield hosts[start : start + size]


class PhoneFinder:
    """Ищет телефон приложения; всё внешнее (команда ``ip``, файл адреса, сроки, часы) приходит через ``AppServices``."""

    def __init__(self, package: str, services: AppServices, report: Reporter) -> None:
        self._package = package
        self._services = services
        self._report = report

    def find(self, explicit_host: Endpoint | None) -> FoundPhone | NotFound:
        started = self._services.clock()
        if explicit_host is not None:
            return self._find_explicit(explicit_host)
        remembered = self._remembered_phone()
        if remembered is not None:
            return remembered
        return self._scan_network(started)

    def _identify(self, endpoint: Endpoint) -> ServerInfo | None:
        """``/v1/info`` по адресу; ``None`` — не отвечает или это не наша служба."""
        timing = self._services.timing
        info = try_fetch_info(endpoint, timing.identify_timeout_seconds, timing.poll_seconds, self._services.clock)
        return info if info is not None and info.is_lan_share else None

    def _find_explicit(self, endpoint: Endpoint) -> FoundPhone | NotFound:
        info = self._identify(endpoint)
        if info is None:
            return NotFound(f"по адресу {endpoint} (--host) нет раздачи сцен приложения")
        self._raise_if_unusable(endpoint, info)
        self._remember(endpoint)
        return FoundPhone(endpoint, info)

    def _remembered_phone(self) -> FoundPhone | None:
        endpoint = self._load_remembered()
        if endpoint is None:
            return None
        info = self._identify(endpoint)
        if info is not None and info.protocol == APP_PROTOCOL_VERSION and info.package == self._package:
            return FoundPhone(endpoint, info)
        self._report(f"запомненный адрес {endpoint} больше не отвечает как нужная раздача, ищу телефон в сети")
        return None

    def _scan_network(self, search_started_at: float) -> FoundPhone | NotFound:
        """Перебор подсетей. Весь поиск (проверка запомненного, перебор, опознание найденного) — в бюджет ``total_seconds``."""
        settings = self._services.discovery
        try:
            subnets = parse_local_subnets(self._services.run_ip(), settings.shortest_prefix)
        except (OSError, ValueError, KeyError, TypeError) as error:
            return NotFound(f"не удалось узнать сети ПК: {error}")
        if not subnets:
            return NotFound("у ПК нет подходящей домашней сети (частная подсеть не крупнее /22)")
        open_endpoints: list[Endpoint] = []
        hosts = candidate_hosts(subnets)
        checked = 0
        # На опознание найденных остаётся срок подключения: перебор заканчиваем раньше, чтобы всё уложилось в бюджет.
        scan_budget = settings.total_seconds - self._services.timing.identify_timeout_seconds
        for batch in _batches(hosts, _affordable_batch_size(settings.batch_size)):
            budget_left = scan_budget - (self._services.clock() - search_started_at)
            if budget_left <= 0:
                break
            timeout = min(settings.connect_timeout_seconds, budget_left)
            open_endpoints += [Endpoint(host, settings.port) for host in _open_ports_in_batch(batch, settings.port, timeout)]
            checked += len(batch)
        return self._choose_among(open_endpoints, subnets, checked, len(hosts))

    def _choose_among(
        self, open_endpoints: list[Endpoint], subnets: list[LocalSubnet], checked: int, total: int
    ) -> FoundPhone | NotFound:
        with ThreadPoolExecutor(max_workers=IDENTIFY_WORKERS) as pool:
            infos = list(pool.map(self._identify, open_endpoints))
        answered = [(endpoint, info) for endpoint, info in zip(open_endpoints, infos) if info is not None]
        matching = [
            FoundPhone(endpoint, info)
            for endpoint, info in answered
            if info.protocol == APP_PROTOCOL_VERSION and info.package == self._package
        ]
        if len(matching) > 1:
            names = ", ".join(f"{phone.endpoint} ({phone.info.device or 'без имени'})" for phone in matching)
            raise PhoneConflictError(f"в сети раздают сцены сразу несколько телефонов: {names}; укажите нужный через --host")
        if matching:
            self._remember(matching[0].endpoint)
            return matching[0]
        for endpoint, info in answered:
            self._raise_if_unusable(endpoint, info)
        networks = ", ".join(str(subnet.network) for subnet in subnets)
        incomplete = (
            f"; проверено только {checked} адресов из {total}: бюджет поиска {self._services.discovery.total_seconds:g} с кончился, "
            "укажите телефон через --host"
            if checked < total
            else ""
        )
        return NotFound(
            f"в сети {networks} никто не раздаёт сцены на порту {self._services.discovery.port} "
            f"(включите «Share Scenes» в приложении и держите его на экране){incomplete}"
        )

    def _raise_if_unusable(self, endpoint: Endpoint, info: ServerInfo) -> None:
        if info.protocol != APP_PROTOCOL_VERSION:
            raise PhoneConflictError(f"{endpoint}: {protocol_mismatch_text(info)}")
        if info.package != self._package:
            raise PhoneConflictError(
                f"{endpoint}: раздаёт приложение другого пакета ({info.package}), а запрошен {self._package}: "
                "укажите нужный --package"
            )

    def _load_remembered(self) -> Endpoint | None:
        path: Path = self._services.remembered_phone_file
        try:
            payload = json.loads(path.read_text(encoding="utf-8"))
            return Endpoint(str(payload["host"]), int(payload["port"]))
        except (OSError, ValueError, KeyError, TypeError):
            return None  # файла нет или он испорчен: просто ищем заново

    def _remember(self, endpoint: Endpoint) -> None:
        path = self._services.remembered_phone_file
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps({"host": endpoint.host, "port": endpoint.port}), encoding="utf-8")
        except OSError as error:
            self._report(f"адрес телефона не запомнился ({error}); в следующий раз поиск пойдёт заново")
