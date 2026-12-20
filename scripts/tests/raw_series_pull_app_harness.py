"""Общая обвязка тестов забора «через приложение»: подставной сервер, быстрые сроки, запрет adb, настоящая фикстура сцены.

Все вызовы идут через ``main`` — как запускает человек. adb запрещён двумя способами: подставной ``run_adb`` падает при
любом вызове, а ``subprocess.Popen`` записывает все запуски процессов, и тест может показать, что ни один не был adb.
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import raw_series_pull as pull  # noqa: E402  (пути к scripts/ и scripts/tests добавлены строками выше)
from device_thermal_log import AdbResult  # noqa: E402
from raw_series_pull_app_settings import AppServices, AppTiming, DiscoverySettings  # noqa: E402
from raw_series_pull_config import APP_PIECE_BYTES  # noqa: E402
from raw_series_pull_fake_app import FakeAppServer, FakeScene  # noqa: E402

REAL_SCENE_FIXTURE = Path(__file__).resolve().parent.parent.parent / "crates/raw-series/tests/fixtures/v2_scene"
SCENE_ID = "20261219T064114Z"
LOOPBACK = "127.0.0.1"
# Самый большой файл фикстуры: его обрывают и замораживают, чтобы обрыв пришёлся посреди файла.
BIGGEST_FILE = "gyro.jsonl"


def fixture_files() -> dict[str, bytes]:
    """Файлы настоящей сцены v2 (эталон, написанный Rust-писателем): имя → байты."""
    return {entry.name: entry.read_bytes() for entry in sorted(REAL_SCENE_FIXTURE.iterdir()) if entry.is_file()}


def fast_timing(info_cache_seconds: float = 0.5) -> AppTiming:
    """Сроки в десятых долях секунды: тесты не ждут настоящих 10 и 30 с."""
    return AppTiming(
        info_cache_seconds=info_cache_seconds,
        control_timeout_seconds=5.0,
        identify_timeout_seconds=1.0,
        stream_silence_seconds=0.3,
        reconnect_window_seconds=0.4,
        reconnect_pause_seconds=0.02,
        poll_seconds=0.05,
    )


def forbidden_adb(command: list[str]) -> AdbResult:
    raise AssertionError(f"тест запретил adb, а вызвали: {command}")


class FakeChecker:
    """Подставной проверяющий: возвращает заданный код и запоминает, какие каталоги проверял."""

    def __init__(self, exit_code: int = 0) -> None:
        self.exit_code = exit_code
        self.checked: list[str] = []

    def __call__(self, directory: Path) -> pull.CheckerVerdict:
        self.checked.append(directory.name)
        return pull.CheckerVerdict(self.exit_code, '{"problems": []}')


class AppPullTestCase(unittest.TestCase):
    """Подставной сервер приложения на loopback, временные каталоги, запуск ``main`` без adb."""

    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.destination = self.root / "dest"
        self.remembered_file = self.root / "phone.json"
        self.server = FakeAppServer()
        self.addCleanup(self.server.stop)
        self.checker = FakeChecker()
        self.output: list[str] = []
        self.spawned: list[list[str]] = []

    @property
    def host_argument(self) -> str:
        return f"{LOOPBACK}:{self.server.port}"

    def add_fixture_scene(self, scene_id: str = SCENE_ID, state: str = "closed") -> dict[str, bytes]:
        files = fixture_files()
        self.server.scenes[scene_id] = FakeScene(state, dict(files))
        return files

    def services(
        self,
        run_ip=None,
        discovery_port: int | None = None,
        info_cache_seconds: float = 0.5,
        piece_bytes: int = APP_PIECE_BYTES,
        **discovery_overrides,
    ) -> AppServices:
        settings = {
            "port": discovery_port if discovery_port is not None else self.server.port,
            "connect_timeout_seconds": 0.5,
            "total_seconds": 2.0,
            **discovery_overrides,
        }
        discovery = DiscoverySettings(**settings)
        return AppServices(
            run_ip=run_ip or (lambda: "[]"),
            remembered_phone_file=self.remembered_file,
            timing=fast_timing(info_cache_seconds),
            discovery=discovery,
            probe_warmup_seconds=0.2,
            probe_bucket_seconds=0.1,
            piece_bytes=piece_bytes,
        )

    def pull_argv(self, *extra: str, streams: int = 4, transport: str = "app", with_host: bool = True) -> list[str]:
        argv = ["pull", "--dest", str(self.destination), "--transport", transport, "--streams", str(streams)]
        if with_host:
            argv += ["--host", self.host_argument]
        return [*argv, *extra]

    def run_cli(self, argv: list[str], services: AppServices | None = None, **main_arguments) -> int:
        """``main`` с запретом adb и записью запусков процессов; места на диске считаем достаточно."""
        real_popen = subprocess.Popen

        def recording_popen(command, *args, **kwargs):
            self.spawned.append([str(part) for part in command])
            return real_popen(command, *args, **kwargs)

        main_arguments.setdefault("run_adb", forbidden_adb)
        main_arguments.setdefault("checker", self.checker)
        usage = mock.Mock(free=10 * 1024**3)
        with (
            mock.patch.object(pull.shutil, "disk_usage", return_value=usage),
            mock.patch.object(subprocess, "Popen", side_effect=recording_popen),
        ):
            return pull.main(
                argv,
                environment={},
                report=self.output.append,
                app_services=services or self.services(),
                **main_arguments,
            )

    def adb_processes(self) -> list[list[str]]:
        return [command for command in self.spawned if Path(command[0]).name == "adb"]

    def table(self) -> str:
        return self.output[-1]

    def row_of(self, record_id: str) -> str:
        lines = [line for line in self.table().splitlines() if line.startswith(record_id)]
        self.assertEqual(len(lines), 1, self.table())
        return lines[0]

    def downloaded(self, record_id: str = SCENE_ID) -> dict[str, bytes]:
        return {entry.name: entry.read_bytes() for entry in (self.destination / record_id).iterdir()}

    def incoming_files(self, record_id: str = SCENE_ID) -> dict[str, int]:
        directory = self.destination / pull.INCOMING_DIRECTORY_NAME / record_id
        return {entry.name: entry.stat().st_size for entry in directory.iterdir()} if directory.is_dir() else {}


def interfaces_json(*interfaces: tuple[str, str, int]) -> str:
    """Текст ``ip -j -4 addr`` для заданных (интерфейс, адрес, длина префикса)."""
    return json.dumps(
        [
            {"ifname": name, "addr_info": [{"family": "inet", "local": address, "prefixlen": prefix, "scope": "global"}]}
            for name, address, prefix in interfaces
        ]
    )
