"""Подставной сервер раздачи сцен (протокол v1) на loopback для тестов забора «через приложение».

Говорит по-настоящему: HTTP/1.1 с keep-alive, ``Range`` с 206/416, ``Content-Length``, JSON-ошибки, бесконечный
``/v1/probe``. Настоящий сервер (crate ``lan-share``) пишет другой исполнитель, а контракт — спецификация; этот
двойник проверяет клиента на тех же правилах. Сбои задаются заранее и срабатывают один раз:

* ``drop_plan[имя файла] = [N, …]`` — отдать N байт тела и закрыть соединение;
* ``hang_plan[имя файла] = [N, …]`` — отдать N байт и замолчать (не закрывая) до остановки сервера;
* ``start_recording()`` — идёт съёмка: ``info`` говорит ``waiting_for_recording``, тела файлов замирают до ``finish_recording()``;
* ``freeze_when_bodies_in_flight = N`` — съёмка начинается САМА, когда одновременно отдаётся N тел файлов
  (без таймеров: заморозка ровно посреди параллельной загрузки); ``release_after_waiting_infos = K`` — съёмка
  кончается, когда ``/v1/info`` K раз ответил ``waiting_for_recording`` (то есть K раз кто-то уже спросил);
* ``hang_hook`` — вызывается в момент, когда тело замерло по ``hang_plan``; ``offline_after_hang`` — после замирания
  сервер «пропадает»; ``drop_on_delete`` — на ``DELETE`` соединение обрывается и сервер пропадает;
* ``close_after_json`` — после каждого JSON-ответа соединение закрывается (как простой keep-alive по ``idle_timeout``);
* ``offline`` — соединения принимаются и сразу закрываются (телефон пропал); ``online_after_refusals = K`` — вернулся
  сам после K таких соединений (без таймеров: ровно столько неудачных попыток и было);
* ``delete_failure[сцена] = (статус, код)`` — ответ на удаление.
"""

from __future__ import annotations

import json
import socket
import threading
from collections.abc import Callable
from dataclasses import dataclass, field
from urllib.parse import unquote

BODY_STEP = 4096  # размер куска тела: мелко, чтобы обрывы и замирания случались посреди файла
JSON_HEADERS = "Content-Type: application/json\r\n"


@dataclass
class FakeScene:
    state: str  # closed | unfinished | recording
    files: dict[str, bytes]


@dataclass
class RecordedRequest:
    method: str
    path: str
    range_header: str | None
    connection_number: int


@dataclass
class FakeAppServer:
    package: str = "dev.fasticamera"
    device: str = "Fake Phone"
    protocol: int = 1
    service: str = "fasticamera-lan-share"
    scenes: dict[str, FakeScene] = field(default_factory=dict)
    drop_plan: dict[str, list[int]] = field(default_factory=dict)
    hang_plan: dict[str, list[int]] = field(default_factory=dict)
    delete_failure: dict[str, tuple[int, str]] = field(default_factory=dict)
    unavailable_files: set[str] = field(default_factory=set)  # есть в списке, но отдаются как 404 file_absent
    busy_plan: dict[str, int] = field(default_factory=dict)  # имя файла → сколько раз ответить 503 too_many_connections
    freeze_when_bodies_in_flight: int | None = None
    release_after_waiting_infos: int | None = None
    hang_hook: Callable[[], None] | None = None
    offline_after_hang: bool = False
    drop_on_delete: bool = False
    close_after_json: bool = False
    body_step_delay: float = 0.0
    ignores_range_end: bool = False  # сервер, который не понял конец отрезка и отдаёт файл до конца
    peak_bodies_of_one_file: int = 0  # сколько тел ОДНОГО файла отдавалось одновременно (части в разных потоках)
    offline: bool = False
    offline_after_drop: bool = False  # после первого обрыва по ``drop_plan`` сервер «пропадает»
    online_after_refusals: int | None = None
    bind_host: str = "127.0.0.1"
    bind_port: int = 0
    requests: list[RecordedRequest] = field(default_factory=list)
    connections_accepted: int = 0
    waiting_infos_served: int = 0
    frozen_bodies: int = 0  # сколько тел реально замерло из-за съёмки (по одному на замёрзшую передачу)

    def __post_init__(self) -> None:
        self._listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._listener.bind((self.bind_host, self.bind_port))
        self._listener.listen(64)
        self._port = self._listener.getsockname()[1]  # запомнить: после ``stop`` сокет закрыт, а порт тестам ещё нужен
        self._stop = threading.Event()
        self._recording = threading.Event()
        self._lock = threading.Lock()
        self._clients: list[socket.socket] = []
        self._bodies_in_flight = 0
        self._bodies_by_file: dict[str, int] = {}
        threading.Thread(target=self._accept_loop, name="fake-app-accept", daemon=True).start()

    @property
    def port(self) -> int:
        return self._port

    def start_recording(self) -> None:
        self._recording.set()

    def finish_recording(self) -> None:
        self._recording.clear()

    def stop(self) -> None:
        self._stop.set()
        self._listener.close()
        with self._lock:
            for client in self._clients:
                try:
                    client.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
                client.close()

    def requested_ranges(self, file_name: str) -> list[str | None]:
        """Какие ``Range`` просили для файла (в порядке запросов)."""
        with self._lock:
            return [r.range_header for r in self.requests if r.method == "GET" and r.path.endswith(f"/files/{file_name}")]

    def requests_of(self, method: str) -> list[RecordedRequest]:
        with self._lock:
            return [r for r in self.requests if r.method == method]

    # --- сеть ---
    def _accept_loop(self) -> None:
        while not self._stop.is_set():
            try:
                client, _ = self._listener.accept()
            except OSError:
                return
            client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)  # заголовок и тело — два send: без задержки Nagle
            with self._lock:
                self.connections_accepted += 1
                number = self.connections_accepted
                self._clients.append(client)
            if self.offline:
                client.close()
                if self.online_after_refusals is not None:
                    self.online_after_refusals -= 1
                    self.offline = self.online_after_refusals > 0
                continue
            threading.Thread(target=self._serve, args=(client, number), daemon=True).start()

    def _serve(self, client: socket.socket, number: int) -> None:
        buffer = b""
        try:
            while not self._stop.is_set():
                while b"\r\n\r\n" not in buffer:
                    received = client.recv(65536)
                    if not received:
                        return
                    buffer += received
                head, _, buffer = buffer.partition(b"\r\n\r\n")
                if not self._handle(client, head.decode("latin-1"), number):
                    return
        except OSError:
            return
        finally:
            client.close()

    def _handle(self, client: socket.socket, head: str, number: int) -> bool:
        """Один запрос; ``False`` — соединение надо закрыть."""
        request_line, *header_lines = head.split("\r\n")
        method, path, _ = request_line.split(" ")
        headers = {line.partition(":")[0].strip().lower(): line.partition(":")[2].strip() for line in header_lines}
        with self._lock:
            self.requests.append(RecordedRequest(method, path, headers.get("range"), number))
        if path == "/v1/info" and method == "GET":
            return self._send_json(client, 200, self._info())
        if path == "/v1/scenes" and method == "GET":
            return self._send_json(client, 200, self._scene_list())
        if path == "/v1/probe" and method == "GET":
            return self._send_probe(client)
        parts = [unquote(part) for part in path.split("/")]  # ['', 'v1', 'scenes', id, 'files', name]
        if len(parts) == 4 and parts[:3] == ["", "v1", "scenes"] and method == "DELETE":
            return self._delete(client, parts[3])
        if len(parts) == 6 and parts[4] == "files" and method == "GET":
            return self._send_file(client, parts[3], parts[5], headers.get("range"))
        return self._send_error(client, 404, "not_found", "нет такого адреса")

    def _info(self) -> dict:
        waiting = self._recording.is_set()
        if waiting:
            with self._lock:
                self.waiting_infos_served += 1
                release = self.release_after_waiting_infos
                if release is not None and self.waiting_infos_served >= release:
                    self._recording.clear()  # ответ этого запроса ещё «waiting», а тела уже поедут
        return {
            "service": self.service,
            "protocol": self.protocol,
            "package": self.package,
            "device": self.device,
            "scene_files": "waiting_for_recording" if waiting else "ready",
        }

    def _scene_list(self) -> dict:
        return {
            "scenes": [
                {
                    "id": scene_id,
                    "state": scene.state,
                    "files": [] if scene.state == "recording" else [{"name": n, "bytes": len(c)} for n, c in scene.files.items()],
                }
                for scene_id, scene in sorted(self.scenes.items())
            ]
        }

    def _send_json(self, client: socket.socket, status: int, payload: dict) -> bool:
        body = json.dumps(payload).encode()
        head = f"HTTP/1.1 {status} X\r\n{JSON_HEADERS}Content-Length: {len(body)}\r\n\r\n".encode()
        client.sendall(head + body)
        return not self.close_after_json

    def _send_error(self, client: socket.socket, status: int, code: str, message: str) -> bool:
        return self._send_json(client, status, {"error": code, "message": message})

    def _delete(self, client: socket.socket, scene_id: str) -> bool:
        if self.drop_on_delete:
            self.offline = True
            return False
        if scene_id in self.delete_failure:
            status, code = self.delete_failure[scene_id]
            return self._send_error(client, status, code, "тест: отказ удаления")
        scene = self.scenes.pop(scene_id, None)
        if scene is None:
            return self._send_error(client, 404, "scene_absent", "нет такой сцены")
        return self._send_json(client, 200, {"removed_bytes": sum(len(c) for c in scene.files.values())})

    def _send_file(self, client: socket.socket, scene_id: str, name: str, range_header: str | None) -> bool:
        scene = self.scenes.get(scene_id)
        if scene is None:
            return self._send_error(client, 404, "scene_absent", "нет такой сцены")
        if scene.state == "recording":
            return self._send_error(client, 409, "scene_recording", "сцена пишется")
        with self._lock:
            busy_left = self.busy_plan.get(name, 0)
            if busy_left:
                self.busy_plan[name] = busy_left - 1
        if busy_left:
            return self._send_error(client, 503, "too_many_connections", "занято")
        content = None if name in self.unavailable_files else scene.files.get(name)
        if content is None:
            return self._send_error(client, 404, "file_absent", "нет такого файла")
        first, _, last = (range_header or "bytes=0-").removeprefix("bytes=").partition("-")
        start, end = int(first), min(int(last) + 1, len(content)) if last else len(content)
        if self.ignores_range_end:
            end = len(content)
        if start >= len(content) and not (start == 0 and not content):
            client.sendall(f"HTTP/1.1 416 X\r\nContent-Range: bytes */{len(content)}\r\n{JSON_HEADERS}Content-Length: 2\r\n\r\n{{}}".encode())
            return True
        body = content[start:end]
        status = "206 Partial Content" if range_header else "200 OK"
        range_line = f"Content-Range: bytes {start}-{end - 1}/{len(content)}\r\n" if range_header else ""
        client.sendall(f"HTTP/1.1 {status}\r\n{range_line}Content-Length: {len(body)}\r\n\r\n".encode())
        return self._send_body(client, name, body)

    def _send_body(self, client: socket.socket, name: str, body: bytes) -> bool:
        with self._lock:
            self._bodies_in_flight += 1
            self._bodies_by_file[name] = self._bodies_by_file.get(name, 0) + 1
            self.peak_bodies_of_one_file = max(self.peak_bodies_of_one_file, self._bodies_by_file[name])
            if self.freeze_when_bodies_in_flight and self._bodies_in_flight >= self.freeze_when_bodies_in_flight:
                self.freeze_when_bodies_in_flight = None  # срабатывает один раз
                self._recording.set()
        try:
            return self._send_body_steps(client, name, body)
        finally:
            with self._lock:
                self._bodies_in_flight -= 1
                self._bodies_by_file[name] -= 1

    def _send_body_steps(self, client: socket.socket, name: str, body: bytes) -> bool:
        drop_after = self._pop_plan(self.drop_plan, name)
        hang_after = self._pop_plan(self.hang_plan, name)
        sent = 0
        while sent < len(body):
            if self._recording.is_set():
                with self._lock:
                    self.frozen_bodies += 1
            while self._recording.is_set() and not self._stop.is_set():
                self._stop.wait(0.01)  # съёмка: тело замирает без обрыва
            if drop_after is not None and sent >= drop_after:
                self.offline = self.offline or self.offline_after_drop
                return False
            if hang_after is not None and sent >= hang_after:
                self.offline = self.offline or self.offline_after_hang
                if self.hang_hook is not None:
                    self.hang_hook()
                self._stop.wait()  # молчим до остановки сервера
                return False
            limit = min(BODY_STEP, len(body) - sent)
            for planned in (drop_after, hang_after):
                if planned is not None and sent < planned:
                    limit = min(limit, planned - sent)
            client.sendall(body[sent : sent + limit])
            sent += limit
            if self.body_step_delay:
                self._stop.wait(self.body_step_delay)
        return True

    def _pop_plan(self, plan: dict[str, list[int]], name: str) -> int | None:
        with self._lock:
            queue = plan.get(name)
            return queue.pop(0) if queue else None

    def _send_probe(self, client: socket.socket) -> bool:
        client.sendall(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
        chunk = bytes(64 * 1024)
        while not self._stop.is_set():
            client.sendall(chunk)  # клиент закроет сам: sendall тогда упадёт OSError, и обработчик выйдет
        return False
