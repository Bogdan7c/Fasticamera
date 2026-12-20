"""Крошечный HTTP/1.1-клиент к раздаче сцен приложения: соединение с keep-alive и ручной разбор ответа.

Почему не ``http.client``: после таймаута чтения его ответ больше читать нельзя («cannot read from timed out
object»), а тело файла при съёмке на телефоне намеренно замирает на десятки секунд без обрыва. Здесь после
таймаута сокет остаётся рабочим: тело читается ``recv_into`` большими кусками, а молчание разбирает вызывающий
(``raw_series_pull_app_transport``). Клиент понимает ровно то, что говорит сервер ``lan-share``: статус, заголовки,
``Content-Length``/``Content-Range``; ни chunked, ни перенаправлений.

Соединение владеет сокетом и остатком байтов после заголовков. Его ПОВТОРНО используют только на границе ответа:
если тело дочитано не до конца, вызывающий обязан ``close()``.
"""

from __future__ import annotations

import re
import socket
from collections.abc import Mapping
from dataclasses import dataclass

from raw_series_pull_common import Clock
from raw_series_pull_config import APP_BODY_LIMIT_BYTES, APP_HEADER_LIMIT_BYTES, APP_SOCKET_RCVBUF_BYTES

_HEADER_END = b"\r\n\r\n"
_STATUS_LINE = re.compile(r"^HTTP/1\.[01] (\d{3})(?: .*)?$")
_CONTENT_RANGE = re.compile(r"^bytes (\d+)-(\d+)/(\d+)$")


@dataclass(frozen=True)
class Endpoint:
    """Адрес службы на телефоне."""

    host: str
    port: int

    def __str__(self) -> str:
        return f"{self.host}:{self.port}"


class ConnectionLost(OSError):
    """Соединение оборвалось до конца ответа или не открылось. Повторить можно (с докачкой), но не молча."""


class ProtocolViolation(RuntimeError):
    """Сервер ответил не по протоколу (нет статуса, нет длины, слишком длинные заголовки): повтор не поможет."""


@dataclass(frozen=True)
class ReplyHead:
    """Строка статуса и заголовки ответа (имена заголовков — в нижнем регистре)."""

    status: int
    headers: Mapping[str, str]

    @property
    def content_length(self) -> int | None:
        value = self.headers.get("content-length")
        return int(value) if value is not None and value.isdigit() else None

    @property
    def keeps_alive(self) -> bool:
        """Сервер оставил соединение открытым: после дочитанного тела по нему можно слать следующий запрос."""
        return self.headers.get("connection", "keep-alive").lower() != "close"

    @property
    def content_range(self) -> tuple[int, int, int] | None:
        """``(первый, последний, всего)`` из ``Content-Range: bytes N-M/ВСЕГО``; нет или не такой формат — ``None``."""
        match = _CONTENT_RANGE.match(self.headers.get("content-range", ""))
        return (int(match.group(1)), int(match.group(2)), int(match.group(3))) if match else None


def parse_reply_head(raw_head: bytes) -> ReplyHead:
    """Разбор блока заголовков (без завершающей пустой строки)."""
    lines = raw_head.decode("latin-1").split("\r\n")
    match = _STATUS_LINE.match(lines[0])
    if match is None:
        raise ProtocolViolation(f"ответ не похож на HTTP: {lines[0][:80]!r}")
    headers: dict[str, str] = {}
    for line in lines[1:]:
        name, separator, value = line.partition(":")
        if separator:
            headers[name.strip().lower()] = value.strip()
    return ReplyHead(int(match.group(1)), headers)


class AppConnection:
    """Одно TCP-соединение к приложению; запросы идут по очереди, ответ читается частями (``poll_seconds`` на чтение)."""

    def __init__(self, endpoint: Endpoint, connect_timeout_seconds: float, poll_seconds: float) -> None:
        self._endpoint = endpoint
        self._connect_timeout_seconds = connect_timeout_seconds
        self._poll_seconds = poll_seconds
        self._socket: socket.socket | None = None
        self._head_buffer = bytearray()  # байты после предыдущего заголовка: начало тела или ещё не весь заголовок
        self._reply_pending = False  # запрос ушёл, а ответ ещё не дочитан до конца: соединение нельзя отдавать дальше

    @property
    def endpoint(self) -> Endpoint:
        return self._endpoint

    @property
    def is_open(self) -> bool:
        return self._socket is not None

    @property
    def has_unread_reply(self) -> bool:
        """Ответ на последний запрос дочитан не до конца: в сокете чужой хвост, соединение надо закрыть."""
        return self._reply_pending

    def finish_reply(self) -> None:
        """Вызывающий дочитал тело ответа до конца: соединение снова на границе ответов и пригодно для нового запроса."""
        self._reply_pending = False

    def close(self) -> None:
        sock, self._socket = self._socket, None
        self._reply_pending = False
        self._head_buffer.clear()
        if sock is not None:
            sock.close()

    def _open(self) -> socket.socket:
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            # Буфер приёма задаётся ДО connect: от него зависит окно TCP на быстром Wi-Fi.
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, APP_SOCKET_RCVBUF_BYTES)
            sock.settimeout(self._connect_timeout_seconds)
            sock.connect((self._endpoint.host, self._endpoint.port))
            sock.settimeout(self._poll_seconds)
        except OSError as error:
            sock.close()
            raise ConnectionLost(f"не удалось подключиться к {self._endpoint}: {error}") from error
        self._socket = sock
        return sock

    def send_request(self, method: str, path: str, headers: Mapping[str, str] | None = None) -> None:
        """Отправляет запрос (открывая соединение, если оно закрыто). Ответ читают ``try_read_head`` и далее тело."""
        sock = self._socket or self._open()
        lines = [f"{method} {path} HTTP/1.1", f"Host: {self._endpoint}"]
        lines += [f"{name}: {value}" for name, value in (headers or {}).items()]
        try:
            sock.sendall(("\r\n".join(lines) + "\r\n\r\n").encode("ascii"))
        except OSError as error:
            self.close()
            raise ConnectionLost(f"запрос не ушёл: {error}") from error
        self._reply_pending = True

    def try_read_head(self) -> ReplyHead | None:
        """Одна попытка дочитать заголовки: готовый ответ или ``None``, если за срок опроса данных не пришло."""
        sock = self._require_socket()
        while True:
            end = self._head_buffer.find(_HEADER_END)
            if end >= 0:
                head = parse_reply_head(bytes(self._head_buffer[:end]))
                del self._head_buffer[: end + len(_HEADER_END)]
                return head
            if len(self._head_buffer) > APP_HEADER_LIMIT_BYTES:
                raise ProtocolViolation("заголовки ответа длиннее допустимого")
            try:
                received = sock.recv(64 * 1024)
            except TimeoutError:
                return None
            except OSError as error:
                self.close()
                raise ConnectionLost(f"связь оборвалась в ожидании ответа: {error}") from error
            if not received:
                self.close()
                raise ConnectionLost("приложение закрыло соединение, не ответив")
            self._head_buffer += received

    def receive_body_into(self, view: memoryview) -> int:
        """Читает кусок тела в ``view``; ``0`` — соединение закрыто; ``TimeoutError`` — за срок опроса данных нет."""
        if self._head_buffer:
            taken = min(len(view), len(self._head_buffer))
            view[:taken] = self._head_buffer[:taken]
            del self._head_buffer[:taken]
            return taken
        sock = self._require_socket()
        try:
            return sock.recv_into(view)
        except TimeoutError:
            raise
        except OSError as error:
            self.close()
            raise ConnectionLost(f"связь оборвалась: {error}") from error

    def read_small_body(self, head: ReplyHead, deadline_seconds: float, now: Clock) -> bytes:
        """Короткое тело (JSON, манифест) целиком: по ``Content-Length`` или до закрытия; не дольше срока."""
        length = head.content_length
        if length is not None and length > APP_BODY_LIMIT_BYTES:
            self.close()
            raise ProtocolViolation(f"тело ответа слишком большое: {length} Б")
        chunks = bytearray()
        buffer = memoryview(bytearray(64 * 1024))
        started = now()
        while length is None or len(chunks) < length:
            if now() - started > deadline_seconds:
                self.close()
                raise ConnectionLost(f"ответ не дочитан за {deadline_seconds:g} с")
            wanted = len(buffer) if length is None else min(len(buffer), length - len(chunks))
            try:
                received = self.receive_body_into(buffer[:wanted])
            except TimeoutError:
                continue
            if received == 0:
                if length is not None:
                    self.close()
                    raise ConnectionLost("соединение закрыто посреди ответа")
                break
            chunks += buffer[:received]
        if not head.keeps_alive or length is None:
            self.close()
        else:
            self.finish_reply()
        return bytes(chunks)

    def _require_socket(self) -> socket.socket:
        if self._socket is None:
            raise ConnectionLost("соединение закрыто")
        return self._socket
