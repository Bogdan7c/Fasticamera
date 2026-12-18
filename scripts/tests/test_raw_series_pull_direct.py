"""Тесты прямой передачи файлов по TCP (``raw_series_pull_direct``): вместо телефона — настоящий TCP-сервер на 127.0.0.1.

Подставной «запускатель слушателя» поднимает локальный сокет на нужном порту и отдаёт байты источника с нужного
смещения — так проверяется весь путь: подключение с повторами, чтение кусками, обрыв, молчание, докачка, параллельные
файлы с разными портами, остановка процесса-слушателя. Проверяются результаты (байты на диске, ошибки, порты),
а не сами вызовы.
"""

from __future__ import annotations

import socket
import sys
import tempfile
import threading
import time
import unittest
from dataclasses import dataclass, field
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import raw_series_pull as pull  # noqa: E402  (пути к scripts/ и scripts/tests добавлены строками выше)
import raw_series_pull_config as config  # noqa: E402
import raw_series_pull_direct as direct  # noqa: E402
import raw_series_pull_download as download  # noqa: E402
from raw_series_pull_common import PullError  # noqa: E402
from raw_series_pull_fakes import SERIAL, pseudo_random_bytes  # noqa: E402
from raw_series_pull_parallel import FileJob, fetch_files_in_parallel  # noqa: E402
from test_raw_series_pull import PullTestCase  # noqa: E402

LOOPBACK = "127.0.0.1"
REMOTE_PATH = "/sdcard/Android/data/dev.fasticamera/files/raw-scenes/scene-a/frames.bin"
SEND_PIECE_BYTES = 40_000  # сервер отдаёт кусками: одно чтение клиента не равно всему файлу


def free_port_base(count: int) -> int:
    """Первый из ``count`` подряд свободных портов на loopback (порты потоков идут подряд от базы)."""
    for candidate in range(41_000, 60_000, 37):
        sockets: list[socket.socket] = []
        try:
            for port in range(candidate, candidate + count):
                probe = socket.socket()
                sockets.append(probe)
                probe.bind((LOOPBACK, port))
            return candidate
        except OSError:
            continue
        finally:
            for probe in sockets:
                probe.close()
    raise AssertionError("не нашлось свободных портов для теста")


@dataclass
class Launch:
    """Один запуск слушателя: что просили (путь, смещение, порт) и что с процессом стало."""

    remote_path: str
    offset_bytes: int
    port: int
    stopped: bool = False
    finished: bool = False


class FakeListener:
    """Процесс-слушатель: настоящий сервер на сокете в потоке; ``stop`` закрывает его и запоминает, что убит."""

    def __init__(self, launch: Launch, server: socket.socket, worker: threading.Thread, exit_code: int | None) -> None:
        self.launch = launch
        self._server = server
        self._worker = worker
        self._exit_code = exit_code
        self._stderr = "adb: no devices" if exit_code else ""

    def poll(self) -> int | None:
        return self._exit_code

    def finish(self) -> None:
        self.launch.finished = True
        self._close()

    def stop(self) -> None:
        self.launch.stopped = True
        self._close()

    def stderr_text(self) -> str:
        return self._stderr

    def _close(self) -> None:
        self._server.close()
        self._worker.join(timeout=5)


@dataclass
class FakeListenerLauncher:
    """Подставной ``adb shell … | toybox nc -l``: отдаёт байты ``files[путь]`` с нужного смещения на нужном порту."""

    files: dict[str, bytes]
    launches: list[Launch] = field(default_factory=list)
    drop_after_bytes: dict[str, int] = field(default_factory=dict)  # путь → после скольких байтов оборвать (один раз)
    go_silent_after_bytes: dict[str, int] = field(default_factory=dict)  # путь → после скольких замолчать (один раз)
    start_delay_seconds: float = 0.0  # слушатель поднимается не сразу: клиент обязан повторять подключение
    failing_exit_code: int | None = None  # слушатель «упал» сразу: порт так и не откроется
    _lock: threading.Lock = field(default_factory=threading.Lock)

    def __call__(self, serial: str, remote_path: str, offset_bytes: int, port: int) -> direct.ListenerProcess:
        assert serial == SERIAL
        launch = Launch(remote_path, offset_bytes, port)
        with self._lock:
            self.launches.append(launch)
            drop_after = self.drop_after_bytes.pop(remote_path, None)
            silent_after = self.go_silent_after_bytes.pop(remote_path, None)
        server = socket.socket()
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        payload = self.files[remote_path][offset_bytes:]
        if self.failing_exit_code is None:
            if not self.start_delay_seconds:
                server.bind((LOOPBACK, port))
                server.listen(1)
            worker = threading.Thread(target=self._serve, args=(server, port, payload, drop_after, silent_after), daemon=True)
            worker.start()
        else:
            worker = threading.Thread(target=lambda: None)
            worker.start()
        return FakeListener(launch, server, worker, self.failing_exit_code)

    def _serve(self, server: socket.socket, port: int, payload: bytes, drop_after: int | None, silent_after: int | None) -> None:
        try:
            if self.start_delay_seconds:
                time.sleep(self.start_delay_seconds)
                server.bind((LOOPBACK, port))
                server.listen(1)
            server.settimeout(10)
            client, _ = server.accept()
        except OSError:
            return  # остановили до подключения
        with client:
            limit = drop_after if drop_after is not None else silent_after
            data = payload if limit is None else payload[:limit]
            try:
                for start in range(0, len(data), SEND_PIECE_BYTES):
                    client.sendall(data[start : start + SEND_PIECE_BYTES])
                if silent_after is not None:
                    client.settimeout(10)
                    try:
                        client.recv(1)  # молчим, пока клиент не бросит соединение
                    except OSError:
                        pass
            except OSError:
                pass  # клиент ушёл раньше конца — для сервера это не ошибка


def make_transport(launcher: FakeListenerLauncher, streams: int = 1, stall: float = 0.4) -> direct.DirectTcpTransport:
    return direct.DirectTcpTransport(
        SERIAL, LOOPBACK, free_port_base(streams), streams, launcher, stall_timeout_seconds=stall, connect_timeout_seconds=3.0
    )


class DirectDownloadCase(unittest.TestCase):
    """Загрузчик с прямым TCP на временном каталоге; источник — один файл ``REMOTE_PATH``."""

    def setUp(self) -> None:
        self._temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self._temporary.cleanup)
        self.directory = Path(self._temporary.name)
        self.source = pseudo_random_bytes("direct-source", 600_000)
        self.launcher = FakeListenerLauncher({REMOTE_PATH: self.source})
        self.transport = make_transport(self.launcher)
        self.lines: list[str] = []
        progress = download.TransferProgress("scene-a", len(self.source), self.lines.append, time.monotonic)
        self.downloader = download.ResumableFileDownloader(self.transport, self.directory, progress)
        self.part = self.directory / ("frames.bin" + config.PARTIAL_SUFFIX)

    def fetch(self) -> download.FetchResult:
        return self.downloader.fetch(REMOTE_PATH, "frames.bin", len(self.source), None)


class SingleFileTest(DirectDownloadCase):
    def test_whole_file_arrives_byte_for_byte_and_the_listener_finishes_normally(self) -> None:
        result = self.fetch()

        self.assertEqual(result.kind, download.FetchKind.DOWNLOADED)
        self.assertEqual((self.directory / "frames.bin").read_bytes(), self.source)
        self.assertFalse(self.part.exists())
        launch = self.launcher.launches[0]
        self.assertEqual((launch.remote_path, launch.offset_bytes), (REMOTE_PATH, 0))
        self.assertTrue(launch.finished and not launch.stopped)  # штатный конец: слушателя не убивали

    def test_resume_from_a_part_asks_for_the_right_offset_and_the_result_equals_the_source(self) -> None:
        self.part.write_bytes(self.source[:123_457])

        result = self.fetch()

        self.assertEqual(result.kind, download.FetchKind.RESUMED)
        self.assertEqual(self.launcher.launches[0].offset_bytes, 123_457)  # сервер получил ровно столько, сколько уже на диске
        self.assertEqual((self.directory / "frames.bin").read_bytes(), self.source)

    def test_connection_drop_keeps_the_part_and_the_repeated_call_finishes_the_file(self) -> None:
        self.launcher.drop_after_bytes[REMOTE_PATH] = 250_000

        with self.assertRaises(PullError) as context:
            self.fetch()

        self.assertIn("докачает с этого места", str(context.exception))
        self.assertEqual(self.part.read_bytes(), self.source[:250_000])  # принятое сохранено, это точный префикс
        self.assertFalse((self.directory / "frames.bin").exists())
        first_launch = self.launcher.launches[0]
        self.assertTrue(first_launch.finished or first_launch.stopped)  # слушатель отпущен, не оставлен висеть

        self.fetch()

        self.assertEqual(self.launcher.launches[1].offset_bytes, 250_000)
        self.assertEqual((self.directory / "frames.bin").read_bytes(), self.source)

    def test_a_silent_server_is_cut_by_the_stall_timeout_instead_of_hanging(self) -> None:
        self.launcher.go_silent_after_bytes[REMOTE_PATH] = 100_000

        started = time.monotonic()
        with self.assertRaises(PullError) as context:
            self.fetch()

        self.assertLess(time.monotonic() - started, 5.0)  # срок в тесте 0,4 с: обрыв, а не зависание
        self.assertIn("не отдавал данные", str(context.exception))
        self.assertEqual(self.part.read_bytes(), self.source[:100_000])
        self.assertTrue(self.launcher.launches[0].stopped)

    def test_a_listener_that_comes_up_late_is_waited_for_by_connect_retries(self) -> None:
        self.launcher.start_delay_seconds = 0.4

        self.fetch()

        self.assertEqual((self.directory / "frames.bin").read_bytes(), self.source)

    def test_a_listener_that_died_at_start_gives_its_reason_without_waiting_the_whole_connect_timeout(self) -> None:
        self.launcher.failing_exit_code = 1

        started = time.monotonic()
        with self.assertRaises(PullError) as context:
            self.fetch()

        self.assertLess(time.monotonic() - started, 2.0)
        self.assertIn("слушатель на телефоне не запустился: adb: no devices", str(context.exception))
        self.assertTrue(self.launcher.launches[0].stopped)

    def test_ctrl_c_inside_the_sink_still_stops_the_listener_and_keeps_the_received_bytes(self) -> None:
        received = bytearray()

        def interrupted_sink(chunk: bytes) -> None:
            received.extend(chunk)
            raise KeyboardInterrupt

        with self.transport.lease_streamer() as stream_file:
            with self.assertRaises(KeyboardInterrupt):
                stream_file(REMOTE_PATH, 0, interrupted_sink)

        self.assertGreater(len(received), 0)
        self.assertEqual(bytes(received), self.source[: len(received)])
        self.assertTrue(self.launcher.launches[0].stopped)  # на телефоне не остался висеть nc


class ParallelFilesTest(unittest.TestCase):
    def setUp(self) -> None:
        self._temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self._temporary.cleanup)
        self.directory = Path(self._temporary.name)
        self.sizes = {"a.bin": 700_000, "b.bin": 500_000, "c.bin": 300_000, "d.bin": 100_000, "e.bin": 50_000}
        self.originals = {name: pseudo_random_bytes(name, size) for name, size in self.sizes.items()}
        self.files = {f"/phone/{name}": content for name, content in self.originals.items()}
        self.launcher = FakeListenerLauncher(self.files)
        self.transport = make_transport(self.launcher, streams=3)
        progress = download.TransferProgress("scene-a", sum(self.sizes.values()), lambda line: None, time.monotonic)
        self.downloader = download.ResumableFileDownloader(self.transport, self.directory, progress)
        self.jobs = [FileJob(f"/phone/{name}", name, size, None) for name, size in self.sizes.items()]

    def test_several_files_in_parallel_arrive_whole_and_workers_use_different_ports(self) -> None:
        results = fetch_files_in_parallel(self.downloader, self.jobs, 3, self.transport)

        self.assertEqual([result.name for result in results], ["a.bin", "b.bin", "c.bin", "d.bin", "e.bin"])  # большие первыми
        for name, content in self.originals.items():
            self.assertEqual((self.directory / name).read_bytes(), content, name)
        self.assertEqual(len(self.launcher.launches), 5)
        self.assertLessEqual(len({launch.port for launch in self.launcher.launches}), 3)  # порты берутся из пула в 3 порта
        self.assertGreaterEqual(len({launch.port for launch in self.launcher.launches}), 2)  # и работают не на одном порту
        self.assertTrue(all(launch.finished and not launch.stopped for launch in self.launcher.launches))

    def test_one_failed_file_does_not_break_the_others_and_the_rerun_finishes_it(self) -> None:
        self.launcher.drop_after_bytes["/phone/b.bin"] = 200_000

        with self.assertRaises(PullError) as context:
            fetch_files_in_parallel(self.downloader, self.jobs, 3, self.transport)

        self.assertIn("b.bin", str(context.exception))
        self.assertIn("докачает", str(context.exception))
        for name in ("a.bin", "c.bin", "d.bin", "e.bin"):  # остальные дошли целиком несмотря на сбой соседа
            self.assertEqual((self.directory / name).read_bytes(), self.originals[name], name)
        self.assertEqual((self.directory / "b.bin.part").read_bytes(), self.originals["b.bin"][:200_000])

        fetch_files_in_parallel(self.downloader, self.jobs, 3, self.transport)

        self.assertEqual((self.directory / "b.bin").read_bytes(), self.originals["b.bin"])
        self.assertEqual(self.launcher.launches[-1].offset_bytes, 200_000)  # докачали с места обрыва, остальные не качали

    def test_every_port_goes_back_to_the_pool_after_a_failure(self) -> None:
        self.launcher.go_silent_after_bytes["/phone/a.bin"] = 10_000
        with self.assertRaises(PullError):
            fetch_files_in_parallel(self.downloader, self.jobs, 3, self.transport)

        for _ in range(3):  # три порта вернулись: три передачи подряд берут их без зависания
            with self.transport.lease_streamer():
                pass


class WholeRunWithDirectTransportTest(PullTestCase):
    """Через ``main``: ``--transport direct --streams 3`` с подставным адресом и слушателем."""

    def run_direct(self, launcher: FakeListenerLauncher, *extra: str) -> int:
        port_base = free_port_base(3)
        usage = mock.Mock(free=10 * 1024**3)
        with mock.patch.object(pull.shutil, "disk_usage", return_value=usage):
            return pull.main(
                ["pull", "--dest", str(self.destination), "--transport", "direct", "--streams", "3",
                 "--port-base", str(port_base), *extra],
                run_adb=self.phone,
                stream_adb=self.phone.stream,
                checker=self.checker,
                environment={"ANDROID_SERIAL": SERIAL},
                report=self.output.append,
                launch_listener=launcher,
            )

    def phone_files_by_remote_path(self) -> dict[str, bytes]:
        return {
            f"{record.root}/{record_id}/{name}": content
            for record_id, record in self.phone.records.items()
            for name, content in record.files.items()
        }

    def test_scene_is_pulled_over_direct_tcp_with_three_streams_and_the_speed_line_names_the_way(self) -> None:
        self.phone.wifi_address = LOOPBACK
        self.phone.add_scene("scene-a", {"kind": "stopped"}, frames_size=400_000)
        originals = self.phone.original_files("scene-a")
        launcher = FakeListenerLauncher(self.phone_files_by_remote_path())

        self.assertEqual(self.run_direct(launcher), pull.EXIT_OK)

        self.assert_downloaded_bytes_equal_phone_originals("scene-a", originals)
        self.assertEqual(self.phone.stream_calls, [])  # через adb не прошло ни байта
        self.assertEqual(self.checker.checked, ["scene-a"])
        self.assertNotIn("scene-a", self.phone.records)  # годная запись удалена на телефоне
        self.assertEqual(len(launcher.launches), 3)  # frames.bin, frames.jsonl, series.json
        overall = [line for line in self.output if line.startswith("всего принято")]
        self.assertEqual(len(overall), 1)
        self.assertTrue(overall[0].endswith("(прямой TCP, 3 потока)"), overall[0])

    def test_no_wifi_address_falls_back_to_adb_says_why_and_still_delivers_the_scene(self) -> None:
        self.phone.wifi_address = None
        self.phone.add_scene("scene-a", {"kind": "stopped"}, frames_size=5000)
        originals = self.phone.original_files("scene-a")
        launcher = FakeListenerLauncher({})

        self.assertEqual(self.run_direct(launcher), pull.EXIT_OK)

        self.assertIn(
            "прямой TCP недоступен: у телефона нет IPv4-адреса в Wi-Fi (wlan0), качаю через adb", self.output
        )
        self.assertEqual(launcher.launches, [])
        self.assertEqual(len(self.phone.stream_calls), 3)  # все три файла пошли через adb-источник
        self.assert_downloaded_bytes_equal_phone_originals("scene-a", originals)
        overall = [line for line in self.output if line.startswith("всего принято")]
        self.assertTrue(overall[0].endswith("(adb, 3 потока)"), overall[0])

    def test_failed_direct_download_keeps_parts_and_nothing_is_deleted_on_the_phone(self) -> None:
        self.phone.wifi_address = LOOPBACK
        self.phone.add_scene("scene-a", {"kind": "stopped"}, frames_size=400_000)
        originals = self.phone.original_files("scene-a")
        launcher = FakeListenerLauncher(self.phone_files_by_remote_path())
        frames_path = f"{next(iter(self.phone.records.values())).root}/scene-a/frames.bin"
        launcher.drop_after_bytes[frames_path] = 150_000

        self.assertEqual(self.run_direct(launcher), pull.EXIT_PROBLEMS)

        part = self.destination / config.INCOMING_DIRECTORY_NAME / "scene-a" / "frames.bin.part"
        self.assertEqual(part.read_bytes(), originals["frames.bin"][:150_000])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertEqual(self.checker.checked, [])

        self.assertEqual(self.run_direct(launcher), pull.EXIT_OK)  # та же команда докачивает
        self.assert_downloaded_bytes_equal_phone_originals("scene-a", originals)

    def test_wifi_address_is_read_from_the_ip_command_output(self) -> None:
        self.phone.wifi_address = "192.168.88.4"
        self.assertEqual(direct.phone_wifi_address(self.phone, SERIAL), "192.168.88.4")
        self.phone.wifi_address = None
        self.assertIsNone(direct.phone_wifi_address(self.phone, SERIAL))

    def test_listener_command_asks_for_the_next_unreceived_byte_and_quotes_the_path(self) -> None:
        command = direct.build_listener_shell_command("/sdcard/it's here/file.bin", 1000, 47101)
        self.assertEqual(command, "tail -c +1001 '/sdcard/it'\"'\"'s here/file.bin' | toybox nc -l -p 47101")

    def test_streams_outside_the_allowed_range_are_a_usage_error(self) -> None:
        for streams in ("0", "9"):
            self.output.clear()
            code = pull.main(
                ["pull", "--dest", str(self.destination), "--streams", streams],
                run_adb=self.phone,
                checker=self.checker,
                environment={"ANDROID_SERIAL": SERIAL},
                report=self.output.append,
            )
            self.assertEqual(code, pull.EXIT_USAGE, streams)


if __name__ == "__main__":
    unittest.main()
