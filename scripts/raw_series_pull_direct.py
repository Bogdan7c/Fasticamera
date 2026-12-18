"""Прямая передача файлов с телефона по TCP мимо канала adb: потолок скорости — Wi-Fi, а не adb.

Зачем: ``adb exec-out`` даёт 6,7 МБ/с по Wi-Fi-отладке и 14 МБ/с по кабелю, а прямой TCP на том же телефоне —
28 МБ/с одним потоком и ~40 МБ/с двумя. Как это устроено на одном файле:

  1. ``adb shell "tail -c +<смещение+1> '<путь>' | toybox nc -l -p <порт>"`` — на телефоне ``nc`` ждёт одного
     подключения и отдаёт ему файл с нужной позиции; на конце файла закрывает сокет. Сам adb здесь только запускает
     команду и сторожит процесс, байты через него не идут;
  2. ПК подключается к ``<IPv4 Wi-Fi телефона>:<порт>`` (с короткими повторами, пока слушатель поднимается) и читает
     большими кусками до конца потока;
  3. при ЛЮБОМ выходе (конец, обрыв, Ctrl+C, исключение) процесс adb убивается, чтобы на телефоне не висел ``nc``.

Безопасность осознанно не рассматривается (домашняя сеть, решение владельца): порт открыт любому в сети на время
передачи. Правила ``.part``, докачки, сверки размера и CRC32C остаются у ``ResumableFileDownloader``.
"""

from __future__ import annotations

import queue
import re
import shlex
import socket
import subprocess
import tempfile
import threading
import time
from collections.abc import Callable, Generator
from contextlib import contextmanager
from typing import IO, Protocol

from device_thermal_log import AdbResult, AdbRunner
from raw_series_pull_common import ByteSink, RemoteFileStreamer, streams_word
from raw_series_pull_config import (
    CANCEL_POLL_SECONDS,
    DIRECT_CONNECT_RETRY_PAUSE_SECONDS,
    DIRECT_CONNECT_TIMEOUT_SECONDS,
    DIRECT_RECEIVE_CHUNK_BYTES,
    DIRECT_SOCKET_RCVBUF_BYTES,
    LISTENER_EXIT_WAIT_SECONDS,
    STREAM_STALL_TIMEOUT_SECONDS,
    WIFI_INTERFACE,
)
from raw_series_pull_download import EXIT_ADB_NOT_STARTED, EXIT_CANCELLED, EXIT_STALLED

# Код «не удалось подключиться к слушателю на телефоне».
EXIT_CONNECT_FAILED = 125

_IPV4_PATTERN = re.compile(r"\binet (\d{1,3}(?:\.\d{1,3}){3})/")


class ListenerProcess(Protocol):
    """Процесс ``adb shell … | nc -l`` на ПК: стережёт слушатель на телефоне. Подменяется в тестах."""

    def poll(self) -> int | None:
        """Код выхода, если процесс уже кончился, иначе ``None``."""
        ...

    def finish(self) -> None:
        """Штатный конец (поток дошёл до EOF): дождаться выхода, а если не вышел за срок — убить как ``stop``."""
        ...

    def stop(self) -> None:
        """Убить сразу (если жив) и дождаться; можно звать повторно. На телефоне слушателя после этого быть не должно."""
        ...

    def stderr_text(self) -> str:
        """Что процесс написал в stderr (для сообщения об обрыве)."""
        ...


# Запускает слушатель: (серийный номер, путь на телефоне, смещение с нуля, порт) → процесс.
ListenerLauncher = Callable[[str, str, int, int], ListenerProcess]


def phone_wifi_address(run_adb: AdbRunner, serial: str) -> str | None:
    """IPv4 телефона в Wi-Fi (``ip -4 -o addr show wlan0``); ``None`` — адреса нет (Wi-Fi выключен, ``ip`` отказал)."""
    result = run_adb(["adb", "-s", serial, "shell", "ip", "-4", "-o", "addr", "show", WIFI_INTERFACE])
    if result.returncode != 0:
        return None
    match = _IPV4_PATTERN.search(result.stdout)
    return match.group(1) if match else None


def build_listener_shell_command(remote_path: str, offset_bytes: int, port: int) -> str:
    """Команда оболочки телефона: файл с позиции ``offset_bytes`` (с нуля) в слушающий ``nc``.

    ``tail -c +N`` считает с единицы, отсюда ``+1`` (как в ``build_tail_command``).
    """
    return f"tail -c +{offset_bytes + 1} {shlex.quote(remote_path)} | toybox nc -l -p {port}"


class _AdbListenerProcess:
    """Настоящий слушатель: ``subprocess.Popen`` с командой ``adb shell`` и записью stderr во временный файл."""

    def __init__(self, serial: str, process: subprocess.Popen, stderr_file: IO[bytes], port: int) -> None:
        self._serial = serial
        self._process = process
        self._stderr_file = stderr_file
        self._port = port

    def poll(self) -> int | None:
        return self._process.poll()

    def finish(self) -> None:
        try:
            self._process.wait(timeout=LISTENER_EXIT_WAIT_SECONDS)
        except subprocess.TimeoutExpired:
            pass  # не вышел сам: ниже убьём как при обрыве
        self.stop()

    def stop(self) -> None:
        was_running = self._process.poll() is None
        if was_running:
            self._process.kill()
        self._process.wait()
        if was_running:
            self._kill_orphan_listener_on_phone()
        self._stderr_file.close()

    def stderr_text(self) -> str:
        if self._stderr_file.closed:
            return ""
        self._stderr_file.seek(0)
        return self._stderr_file.read().decode(errors="replace")

    def _kill_orphan_listener_on_phone(self) -> None:
        """Страховка: убитый клиент adb может оставить ``nc`` ждать подключения и занять порт.

        Скобки в ``[n]c`` не дают шаблону совпасть с командой самой оболочки (в её тексте скобки стоят буквально).
        Ошибка не важна: если слушателя нет, ``pkill`` просто ничего не находит.
        """
        pattern = f"[n]c -l -p {self._port}"
        subprocess.run(
            ["adb", "-s", self._serial, "shell", "pkill", "-f", shlex.quote(pattern)],
            capture_output=True,
            check=False,
            timeout=LISTENER_EXIT_WAIT_SECONDS * 5,
        )


def launch_adb_listener(serial: str, remote_path: str, offset_bytes: int, port: int) -> ListenerProcess:
    """Настоящий запуск слушателя на телефоне через ``adb shell``."""
    command = ["adb", "-s", serial, "shell", build_listener_shell_command(remote_path, offset_bytes, port)]
    stderr_file = tempfile.TemporaryFile()
    try:
        process = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=stderr_file)
    except OSError:
        stderr_file.close()
        raise
    return _AdbListenerProcess(serial, process, stderr_file, port)


class DirectTcpStreamer:
    """Один источник байтов: поднимает слушатель на своём порту, подключается и отдаёт поток в приёмник.

    Результат — ``AdbResult``: код 0 и пустой stderr — поток дошёл до конца штатно (хватило ли байтов, решает
    загрузчик по размеру ``.part``); иначе обрыв с причиной. Исключения (в т.ч. Ctrl+C) не глотаются, но слушатель
    при них всё равно останавливается.
    """

    def __init__(
        self,
        serial: str,
        address: str,
        port: int,
        launch_listener: ListenerLauncher,
        cancelled: threading.Event,
        stall_timeout_seconds: float = STREAM_STALL_TIMEOUT_SECONDS,
        connect_timeout_seconds: float = DIRECT_CONNECT_TIMEOUT_SECONDS,
    ) -> None:
        self._serial = serial
        self._address = address
        self._port = port
        self._launch_listener = launch_listener
        self._cancelled = cancelled
        self._stall_timeout_seconds = stall_timeout_seconds
        self._connect_timeout_seconds = connect_timeout_seconds

    @property
    def port(self) -> int:
        return self._port

    def __call__(self, remote_path: str, offset_bytes: int, sink: ByteSink) -> AdbResult:
        try:
            listener = self._launch_listener(self._serial, remote_path, offset_bytes, self._port)
        except OSError as error:
            return AdbResult(EXIT_ADB_NOT_STARTED, "", f"не удалось запустить adb: {error}")
        reached_end = False
        try:
            connection = self._connect(listener)
            if isinstance(connection, AdbResult):
                return connection
            with connection:
                result = self._receive_until_end(connection, sink)
            reached_end = result.returncode == 0
            return result
        finally:
            # При любом выходе, включая Ctrl+C и исключения, на телефоне не остаётся висящего ``nc``.
            if reached_end:
                listener.finish()  # поток кончился сам: даём процессу выйти штатно, без лишнего убийства
            else:
                listener.stop()

    def _connect(self, listener: ListenerProcess) -> socket.socket | AdbResult:
        """Подключается к слушателю с повторами, пока он поднимается; провал — результат с причиной."""
        deadline = time.monotonic() + self._connect_timeout_seconds
        last_error = ""
        while True:
            if self._cancelled.is_set():
                return AdbResult(EXIT_CANCELLED, "", "передача отменена")
            sock = self._new_socket()
            try:
                sock.connect((self._address, self._port))
                return sock
            except OSError as error:
                sock.close()
                last_error = str(error)
            if listener.poll() is not None:  # adb уже вышел: слушатель не поднимется, ждать нечего
                reason = listener.stderr_text().strip() or f"adb завершился с кодом {listener.poll()}"
                return AdbResult(EXIT_CONNECT_FAILED, "", f"слушатель на телефоне не запустился: {reason}")
            if time.monotonic() >= deadline:
                return AdbResult(
                    EXIT_CONNECT_FAILED,
                    "",
                    f"не удалось подключиться к {self._address}:{self._port} за {self._connect_timeout_seconds:g} с: {last_error}",
                )
            time.sleep(DIRECT_CONNECT_RETRY_PAUSE_SECONDS)

    def _new_socket(self) -> socket.socket:
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, DIRECT_SOCKET_RCVBUF_BYTES)  # до connect: влияет на окно TCP
        sock.settimeout(CANCEL_POLL_SECONDS)
        return sock

    def _receive_until_end(self, connection: socket.socket, sink: ByteSink) -> AdbResult:
        """Читает большими кусками до конца потока; молчание дольше срока — обрыв, отмена — выход."""
        buffer = bytearray(DIRECT_RECEIVE_CHUNK_BYTES)
        view = memoryview(buffer)
        last_data_at = time.monotonic()
        while True:
            if self._cancelled.is_set():
                return AdbResult(EXIT_CANCELLED, "", "передача отменена")
            try:
                received = connection.recv_into(buffer)
            except TimeoutError:
                if time.monotonic() - last_data_at >= self._stall_timeout_seconds:
                    return AdbResult(EXIT_STALLED, "", f"телефон не отдавал данные {self._stall_timeout_seconds:g} с")
                continue
            except OSError as error:
                return AdbResult(1, "", f"связь оборвалась: {error}")
            if received == 0:
                return AdbResult(0, "", "")
            last_data_at = time.monotonic()
            sink(bytes(view[:received]))


class DirectTcpTransport:
    """Способ доставки «прямой TCP»: пул портов, по порту на одновременную передачу."""

    def __init__(
        self,
        serial: str,
        address: str,
        port_base: int,
        streams: int,
        launch_listener: ListenerLauncher = launch_adb_listener,
        stall_timeout_seconds: float = STREAM_STALL_TIMEOUT_SECONDS,
        connect_timeout_seconds: float = DIRECT_CONNECT_TIMEOUT_SECONDS,
    ) -> None:
        self._serial = serial
        self._address = address
        self._launch_listener = launch_listener
        self._stall_timeout_seconds = stall_timeout_seconds
        self._connect_timeout_seconds = connect_timeout_seconds
        self._streams = streams
        self._cancelled = threading.Event()
        self._free_ports: queue.Queue[int] = queue.Queue()
        for port in range(port_base, port_base + streams):
            self._free_ports.put(port)

    @property
    def label(self) -> str:
        return f"прямой TCP, {self._streams} {streams_word(self._streams)}"

    @contextmanager
    def lease_streamer(self) -> Generator[RemoteFileStreamer, None, None]:
        """Берёт свободный порт (ждёт, если заняты все); возвращает его, когда передача закончилась."""
        port = self._free_ports.get()
        try:
            yield DirectTcpStreamer(
                self._serial,
                self._address,
                port,
                self._launch_listener,
                self._cancelled,
                self._stall_timeout_seconds,
                self._connect_timeout_seconds,
            )
        finally:
            self._free_ports.put(port)

    def cancel(self) -> None:
        self._cancelled.set()
