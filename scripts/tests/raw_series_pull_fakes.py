"""Подставной телефон для тестов забора записей: adb-команды и поток ``exec-out`` без настоящего телефона.

Телефон хранит записи как наборы файлов с настоящими байтами (псевдослучайными, но одинаковыми при каждом запуске),
поэтому тесты сравнивают байты скачанного с исходными, а не только размеры. Обрывы связи задаются заранее.
"""

from __future__ import annotations

import json
import random
from dataclasses import dataclass, field
from pathlib import Path

from device_thermal_log import AdbResult
from raw_series_pull_config import LEGACY_SERIES_SUBDIRECTORY, SCENES_SUBDIRECTORY

SERIAL = "FAKE-SERIAL"
PACKAGE = "dev.fasticamera"
PHONE_FILES_ROOT = f"/sdcard/Android/data/{PACKAGE}/files"
SCENES_ROOT = f"{PHONE_FILES_ROOT}/{SCENES_SUBDIRECTORY}"
LEGACY_ROOT = f"{PHONE_FILES_ROOT}/{LEGACY_SERIES_SUBDIRECTORY}"
STREAM_CHUNK = 1000  # размер куска, которым подставной поток отдаёт байты


def pseudo_random_bytes(name: str, size: int) -> bytes:
    return random.Random(name).randbytes(size)


@dataclass
class PhoneRecord:
    root: str
    manifest_text: str
    files: dict[str, bytes]


@dataclass
class StreamCall:
    """Один вызов ``adb exec-out tail``: какой файл и с какого байта (с нуля) его просили."""

    file_name: str
    offset_bytes: int


@dataclass
class FakePhone:
    """Подставной adb: ``__call__`` — короткие команды, ``stream`` — потоковое чтение файла."""

    records: dict[str, PhoneRecord] = field(default_factory=dict)
    commands: list[list[str]] = field(default_factory=list)
    stream_calls: list[StreamCall] = field(default_factory=list)
    extra_bytes_on_frames: int = 0  # сколько лишних байтов подставной поток добавит в конец frames.bin
    drop_connection_after: dict[str, int] = field(default_factory=dict)  # имя файла → байтов до обрыва (один раз)
    interrupt_with_ctrl_c_after: dict[str, int] = field(default_factory=dict)  # то же, но обрыв — Ctrl+C
    list_failure: AdbResult | None = None  # если задан, ``ls`` отвечает им
    wifi_address: str | None = None  # IPv4 в wlan0; ``None`` — у телефона нет адреса Wi-Fi (прямой TCP недоступен)

    def add_series(self, series_id: str, state: str = "completed", frames_size: int = 4096) -> None:
        manifest = {
            "version": 1,
            "outcome": {"state": state},
            "counters": {"written": 3, "skipped": {"queue_overflow": 2}},
            "started": {"wall_clock_millis": 1_000},
        }
        self.add_manifest(series_id, manifest, frames_size, root=LEGACY_ROOT)

    def add_scene(
        self,
        scene_id: str,
        ending: dict | None = None,
        camera_lost_frames: int = 0,
        version: int = 2,
        frames_size: int = 4096,
        started_millis: int | None = None,
        segments: list[dict] | None = None,
    ) -> None:
        """Сцена: ``ending=None`` — незакрытая (``in_progress``), иначе закрытая с этой причиной конца."""
        outcome = {"state": "in_progress"} if ending is None else {"state": "ended", "ending": ending}
        manifest = {
            "text_crc32c": "00000000",
            "format": "fasticamera-raw-series",
            "version": version,
            "scene_id": scene_id,
            "outcome": outcome,
            "counters": {
                "written": 7,
                "camera_lost_frames": camera_lost_frames,
                "frames_file_bytes": frames_size,
                "reader_pool_exhaustions": 0,
            },
        }
        if started_millis is not None:
            manifest["started"] = {"boottime": 1, "wall_clock_millis": started_millis}
        if segments is not None:
            manifest["segments"] = segments
        self.add_manifest(scene_id, manifest, frames_size, root=SCENES_ROOT)

    def add_manifest(self, record_id: str, manifest: dict, frames_size: int, root: str = SCENES_ROOT) -> None:
        manifest_text = json.dumps(manifest)
        files = {
            "series.json": manifest_text.encode(),
            "frames.bin": pseudo_random_bytes(f"{record_id}/frames.bin", frames_size),
            "frames.jsonl": pseudo_random_bytes(f"{record_id}/frames.jsonl", 10),
        }
        self.records[record_id] = PhoneRecord(root, manifest_text, files)

    def add_directory(self, record_id: str, directory: Path, root: str = SCENES_ROOT) -> None:
        """Запись с настоящими файлами из каталога (эталон сцены, написанный Rust-писателем)."""
        files = {entry.name: entry.read_bytes() for entry in sorted(directory.iterdir()) if entry.is_file()}
        self.records[record_id] = PhoneRecord(root, files["series.json"].decode(), files)

    def original_files(self, record_id: str) -> dict[str, bytes]:
        return dict(self.records[record_id].files)

    def __call__(self, command: list[str]) -> AdbResult:
        self.commands.append(command)
        arguments = command[3:]  # после ["adb", "-s", serial]
        if arguments[:2] == ["shell", "ip"]:
            if self.wifi_address is None:
                return AdbResult(1, "", "Device 'wlan0' does not exist")
            return AdbResult(0, f"3: wlan0    inet {self.wifi_address}/24 brd 192.168.88.255 scope global wlan0\n", "")
        if arguments[:3] == ["shell", "ls", "-1"]:
            return self._list(arguments[3])
        if arguments[0] == "shell" and arguments[1] == "cat":
            record = self._record_of_path(arguments[2])
            return AdbResult(0, record.manifest_text, "")
        if arguments[0] == "shell" and arguments[1].startswith("stat"):
            directory = arguments[1].rsplit(" ", 1)[-1].removesuffix("/*")  # путь каталога записи без «/*»
            record = self.records[directory.split("/")[-1]]
            lines = "".join(f"{len(content)} {directory}/{name}\n" for name, content in record.files.items())
            return AdbResult(0, lines, "")
        if arguments[:3] == ["shell", "rm", "-r"]:
            del self.records[arguments[3].split("/")[-1]]
            return AdbResult(0, "", "")
        raise AssertionError(f"неожиданная команда adb: {command}")

    def _list(self, root: str) -> AdbResult:
        if self.list_failure is not None:
            return self.list_failure
        names = [record_id for record_id, record in self.records.items() if record.root == root]
        if not names:
            return AdbResult(1, "", f"ls: {root}: No such file or directory")
        return AdbResult(0, "\n".join(names) + "\n", "")

    def _record_of_path(self, path: str) -> PhoneRecord:
        return self.records[path.split("/")[-2]]

    def stream(self, command: list[str], sink) -> AdbResult:
        """Подставной ``adb exec-out tail -c +N <путь>``: байты файла с позиции N-1 (с нуля), кусками по ``STREAM_CHUNK``."""
        assert command[3:6] == ["exec-out", "tail", "-c"], command
        start_offset = int(command[6].lstrip("+")) - 1
        record_id, file_name = command[7].split("/")[-2:]
        self.stream_calls.append(StreamCall(file_name, start_offset))
        content = self.records[record_id].files[file_name][start_offset:]
        if file_name == "frames.bin":
            content += b"\0" * self.extra_bytes_on_frames
        ctrl_c_after = self.interrupt_with_ctrl_c_after.pop(file_name, None)
        drop_after = self.drop_connection_after.pop(file_name, None)
        limit = ctrl_c_after if ctrl_c_after is not None else drop_after
        delivered = 0
        while delivered < len(content):
            if limit is not None and delivered >= limit:
                if ctrl_c_after is not None:
                    raise KeyboardInterrupt
                return AdbResult(1, "", "error: device offline")
            end = min(delivered + STREAM_CHUNK, len(content))
            if limit is not None:
                end = min(end, limit)
            sink(content[delivered:end])
            delivered = end
        return AdbResult(0, "", "")

    def delete_calls(self) -> list[list[str]]:
        return [c for c in self.commands if c[3:6] == ["shell", "rm", "-r"]]

    def pull_calls(self) -> list[StreamCall]:
        """Все скачивания (имя файла и смещение); ``adb pull`` сценарий больше не использует."""
        assert not [c for c in self.commands if c[3] == "pull"]
        return list(self.stream_calls)
