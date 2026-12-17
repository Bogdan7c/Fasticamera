"""Тесты переноса серий и сцен RAW: подставной adb и подставной проверяющий бинарь, телефон не нужен."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SCRIPTS_DIR))

import raw_series_pull as pull  # noqa: E402  (путь к scripts/ добавлен строкой выше)
from device_thermal_log import AdbResult  # noqa: E402

# Эталон сцены, написанный настоящим писателем (``crates/raw-series/tests/scene_fixture.rs``).
REAL_SCENE_FIXTURE = SCRIPTS_DIR.parent / "crates/raw-series/tests/fixtures/v2_scene"
SERIAL = "FAKE-SERIAL"
ROOT = f"/sdcard/Android/data/{pull.DEFAULT_PACKAGE}/files/{pull.SERIES_SUBDIRECTORY}"


class FakePhone:
    """Подставной adb: хранит серии (имя файла → размер), помнит все вызванные команды."""

    def __init__(self) -> None:
        self.series: dict[str, dict] = {}
        self.commands: list[list[str]] = []
        self.pull_size_error = 0  # на сколько байт «испортить» скачанный frames.bin

    def add_series(self, series_id: str, state: str = "completed", frames_size: int = 4096) -> None:
        manifest = {
            "version": 1,
            "outcome": {"state": state},
            "counters": {"written": 3, "skipped": {"queue_overflow": 2}},
        }
        self.add_manifest(series_id, manifest, frames_size)

    def add_scene(
        self,
        scene_id: str,
        ending: dict | None = None,
        camera_lost_frames: int = 0,
        version: int = 2,
        frames_size: int = 4096,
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
        self.add_manifest(scene_id, manifest, frames_size)

    def add_manifest(self, series_id: str, manifest: dict, frames_size: int) -> None:
        self.series[series_id] = {
            "manifest": json.dumps(manifest),
            "files": {"series.json": len(json.dumps(manifest)), "frames.bin": frames_size, "frames.jsonl": 10},
        }

    def __call__(self, command: list[str]) -> AdbResult:
        self.commands.append(command)
        arguments = command[3:]  # после ["adb", "-s", serial]
        if arguments[:3] == ["shell", "ls", "-1"]:
            return AdbResult(0, "\n".join(self.series) + "\n", "")
        if arguments[0] == "shell" and arguments[1] == "cat":
            series_id = arguments[2].split("/")[-2]
            return AdbResult(0, self.series[series_id]["manifest"], "")
        if arguments[0] == "shell" and arguments[1].startswith("stat"):
            series_id = arguments[1].split("/")[-2]
            files = self.series[series_id]["files"]
            return AdbResult(0, "".join(f"{size} {ROOT}/{series_id}/{name}\n" for name, size in files.items()), "")
        if arguments[0] == "pull":
            series_id, destination = arguments[1].split("/")[-1], Path(arguments[2])
            target = destination / series_id
            target.mkdir()
            for name, size in self.series[series_id]["files"].items():
                skew = self.pull_size_error if name == "frames.bin" else 0
                (target / name).write_bytes(b"\0" * (size + skew))
            return AdbResult(0, "", "")
        if arguments[:3] == ["shell", "rm", "-r"]:
            del self.series[arguments[3].split("/")[-1]]
            return AdbResult(0, "", "")
        raise AssertionError(f"неожиданная команда adb: {command}")

    def delete_calls(self) -> list[list[str]]:
        return [c for c in self.commands if c[3:6] == ["shell", "rm", "-r"]]

    def pull_calls(self) -> list[list[str]]:
        return [c for c in self.commands if c[3] == "pull"]


class FakeChecker:
    def __init__(self, exit_code: int = 0) -> None:
        self.exit_code = exit_code
        self.checked: list[str] = []

    def __call__(self, directory: Path) -> pull.CheckerVerdict:
        self.checked.append(directory.name)
        return pull.CheckerVerdict(self.exit_code, '{"problems": []}')


class PullTestCase(unittest.TestCase):
    """Общая обвязка: подставной телефон и проверяющий, временный каталог назначения, запуск ``pull``."""

    def setUp(self) -> None:
        self._temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self._temporary.cleanup)
        self.destination = Path(self._temporary.name) / "dest"
        self.phone = FakePhone()
        self.checker = FakeChecker()
        self.output: list[str] = []

    def run_main(self, *extra: str, free_bytes: int = 10 * 1024**3) -> int:
        usage = mock.Mock(free=free_bytes)
        with mock.patch.object(pull.shutil, "disk_usage", return_value=usage):
            return pull.main(
                ["pull", "--dest", str(self.destination), *extra],
                run_adb=self.phone,
                checker=self.checker,
                environment={"ANDROID_SERIAL": SERIAL},
                report=self.output.append,
            )


class PullScenarioTest(PullTestCase):
    def test_valid_series_is_pulled_checked_and_deleted_on_phone(self) -> None:
        self.phone.add_series("s1")
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual((self.destination / "s1" / "frames.bin").stat().st_size, 4096)
        self.assertEqual(self.checker.checked, ["s1"])
        self.assertEqual(len(self.phone.delete_calls()), 1)
        self.assertNotIn("s1", self.phone.series)
        self.assertFalse((self.destination / pull.INCOMING_DIRECTORY_NAME).exists())
        table = self.output[-1]
        self.assertIn("s1", table)
        self.assertIn("2", table)  # пропусков из манифеста

    def test_checker_problems_keep_series_on_phone_and_exit_1(self) -> None:
        self.phone.add_series("s1")
        self.checker.exit_code = 1
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("s1", self.phone.series)

    def test_size_mismatch_keeps_series_and_skips_checker(self) -> None:
        self.phone.add_series("s1")
        self.phone.pull_size_error = 1
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertEqual(self.checker.checked, [])
        self.assertFalse((self.destination / "s1").exists())

    def test_unfinished_series_skipped_without_flag(self) -> None:
        self.phone.add_series("s1", state="in_progress")
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("--include-unfinished", self.output[-1])

    def test_unfinished_series_transferred_with_flag(self) -> None:
        self.phone.add_series("s1", state="in_progress")
        self.assertEqual(self.run_main("--include-unfinished"), pull.EXIT_OK)
        self.assertEqual(len(self.phone.pull_calls()), 1)
        self.assertTrue((self.destination / "s1").is_dir())

    def test_not_enough_disk_space_stops_before_any_pull(self) -> None:
        self.phone.add_series("s1")
        self.assertEqual(self.run_main(free_bytes=1024), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])

    def test_keep_on_phone_does_not_delete(self) -> None:
        self.phone.add_series("s1")
        self.assertEqual(self.run_main("--keep-on-phone"), pull.EXIT_OK)
        self.assertTrue((self.destination / "s1").is_dir())
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("s1", self.phone.series)

    def test_already_transferred_series_is_not_pulled_again_but_deleted_when_valid(self) -> None:
        self.phone.add_series("s1")
        self.assertEqual(self.run_main("--keep-on-phone"), pull.EXIT_OK)
        self.phone.commands.clear()
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(len(self.phone.delete_calls()), 1)
        self.assertNotIn("s1", self.phone.series)

    def test_existing_destination_with_other_size_is_not_overwritten_nor_deleted(self) -> None:
        self.phone.add_series("s1")
        (self.destination / "s1").mkdir(parents=True)
        (self.destination / "s1" / "frames.bin").write_bytes(b"xx")
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual((self.destination / "s1" / "frames.bin").read_bytes(), b"xx")
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])

    def test_one_bad_series_does_not_block_deleting_the_good_one(self) -> None:
        self.phone.add_series("a-bad")
        self.phone.add_series("b-good")
        verdicts = {"a-bad": 1, "b-good": 0}
        self.checker = mock.Mock(side_effect=lambda d: pull.CheckerVerdict(verdicts[d.name], "{}"))
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(set(self.phone.series), {"a-bad"})

    def test_unsafe_series_name_never_reaches_rm(self) -> None:
        self.phone.series["bad name; x"] = {"manifest": "{}", "files": {}}
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.delete_calls(), [])

    def test_no_device_exit_2_and_usage_error_64(self) -> None:
        no_device = lambda command: AdbResult(0, "List of devices attached\n", "")  # noqa: E731
        code = pull.main(["list"], run_adb=no_device, environment={}, report=self.output.append)
        self.assertEqual(code, pull.EXIT_NO_DEVICE_OR_TOOL)
        self.assertEqual(pull.main(["bogus"], run_adb=no_device, environment={}), pull.EXIT_USAGE)

    def test_list_shows_series_and_changes_nothing(self) -> None:
        self.phone.add_series("s1")
        code = pull.main(
            ["list"], run_adb=self.phone, environment={"ANDROID_SERIAL": SERIAL}, report=self.output.append
        )
        self.assertEqual(code, pull.EXIT_OK)
        self.assertIn("completed", self.output[-1])
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])

    def test_missing_checker_file_exit_2(self) -> None:
        self.phone.add_series("s1")
        code = pull.main(
            ["pull", "--dest", str(self.destination), "--checker", "/nonexistent/raw-series-check"],
            run_adb=self.phone,
            environment={"ANDROID_SERIAL": SERIAL},
        )
        self.assertEqual(code, pull.EXIT_NO_DEVICE_OR_TOOL)
        self.assertEqual(self.phone.delete_calls(), [])


SIZE_LIMIT = {"kind": "size_limit"}
RECORDER_LOST = {
    "kind": "recorder_lost",
    "stream": "main",
    "sequence": 42,
    "sensor_timestamp": 123456789,
    "reason": "queue_overflow",
}


class SceneScenarioTest(PullTestCase):
    """Сцены (версия 2) идут теми же путями, что серии: те же шаги переноса, свои причины конца и версии."""

    def row_of(self, record_id: str) -> str:
        """Строка итоговой таблицы про запись (последний вывод)."""
        lines = [line for line in self.output[-1].splitlines() if line.startswith(record_id)]
        self.assertEqual(len(lines), 1, self.output[-1])
        return lines[0]

    def run_list(self) -> int:
        return pull.main(["list"], run_adb=self.phone, environment={"ANDROID_SERIAL": SERIAL}, report=self.output.append)

    def test_scene_ended_by_size_limit_is_valid_transferred_and_deleted(self) -> None:
        self.phone.add_scene("scene-limit", SIZE_LIMIT)
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual((self.destination / "scene-limit" / "frames.bin").stat().st_size, 4096)
        self.assertEqual(self.checker.checked, ["scene-limit"])
        self.assertNotIn("scene-limit", self.phone.series)
        row = self.row_of("scene-limit")
        for expected in ("сцена", "7", "остановлена пределом объёма", pull.NO_SKIPS_CONCEPT):
            self.assertIn(expected, row)
        self.assertNotIn("потери камеры", row)  # потерь камеры нет — не шумим

    def test_scene_lost_by_recorder_is_valid_and_deleted_and_names_the_reason(self) -> None:
        self.phone.add_scene("scene-lost", RECORDER_LOST, camera_lost_frames=5)
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertTrue((self.destination / "scene-lost").is_dir())
        self.assertNotIn("scene-lost", self.phone.series)  # потеря рекордера — годная сцена, как сказано в формате
        row = self.row_of("scene-lost")
        for expected in ("рекордер потерял кадр", "основной поток", "кадр №42", "очередь записи переполнена", "потери камеры: 5"):
            self.assertIn(expected, row)

    def test_every_scene_ending_has_readable_text(self) -> None:
        endings = {
            "scene-stopped": ({"kind": "stopped"}, "остановлена"),
            "scene-space": ({"kind": "out_of_space"}, "кончилось место"),
            "scene-write": ({"kind": "write_failed", "message": "I/O error"}, "накопитель отказал при записи (I/O error)"),
            "scene-camera": (
                {"kind": "camera_interrupted", "cause": {"kind": "camera_disconnected"}},
                "камера перестала отдавать кадры (камеру забрало другое приложение",
            ),
            "scene-new": ({"kind": "from_the_future"}, "неизвестная причина конца (from_the_future)"),
        }
        for scene_id, (ending, _) in endings.items():
            self.phone.add_scene(scene_id, ending)
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        for scene_id, (_, expected_text) in endings.items():
            self.assertIn(expected_text, self.row_of(scene_id))

    def test_unfinished_scene_skipped_without_flag_and_transferred_with_it(self) -> None:
        self.phone.add_scene("scene-open")
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("--include-unfinished", self.row_of("scene-open"))
        self.assertEqual(self.run_main("--include-unfinished"), pull.EXIT_OK)
        self.assertTrue((self.destination / "scene-open").is_dir())
        self.assertEqual(self.checker.checked, ["scene-open"])

    def test_scene_rejected_by_checker_stays_on_phone_and_exits_1(self) -> None:
        self.phone.add_scene("scene-bad", SIZE_LIMIT)
        self.checker.exit_code = 1
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertIn("scene-bad", self.phone.series)
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertTrue((self.destination / "scene-bad").is_dir())  # негодная лежит на ПК для разбора
        self.assertIn("негодная", self.row_of("scene-bad"))

    def test_scene_size_mismatch_is_caught_like_for_series(self) -> None:
        self.phone.add_scene("scene-skew", SIZE_LIMIT)
        self.phone.pull_size_error = 1
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.checker.checked, [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertFalse((self.destination / "scene-skew").exists())

    def test_unknown_version_is_neither_pulled_nor_deleted_even_with_unfinished_flag(self) -> None:
        self.phone.add_scene("scene-v3", SIZE_LIMIT, version=3)
        for extra in ((), ("--include-unfinished",)):
            self.assertEqual(self.run_main(*extra), pull.EXIT_PROBLEMS)
            self.assertIn("версия 3 не поддерживается этим сценарием", self.row_of("scene-v3"))
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertEqual(self.checker.checked, [])
        self.assertIn("scene-v3", self.phone.series)
        self.assertFalse((self.destination / "scene-v3").exists())

    def test_unknown_version_does_not_block_valid_neighbours(self) -> None:
        self.phone.add_scene("a-future", SIZE_LIMIT, version=3)
        self.phone.add_scene("b-scene", SIZE_LIMIT)
        self.phone.add_series("c-series")
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(set(self.phone.series), {"a-future"})  # сцена и серия перенесены и удалены, версия 3 осталась

    def test_list_shows_kind_frames_and_ending_for_every_case_and_changes_nothing(self) -> None:
        self.phone.add_series("a-series")
        self.phone.add_scene("b-limit", SIZE_LIMIT)
        self.phone.add_scene("c-lost", RECORDER_LOST, camera_lost_frames=5)
        self.phone.add_scene("d-open")
        self.phone.add_scene("e-future", SIZE_LIMIT, version=3)
        code = self.run_list()
        self.assertEqual(code, pull.EXIT_PROBLEMS)  # неподдержанная версия — проблема, её нельзя молча терять
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertEqual(set(self.phone.series), {"a-series", "b-limit", "c-lost", "d-open", "e-future"})
        self.assertRegex(self.row_of("a-series"), r"серия\s+3\s+2\s+completed")
        self.assertRegex(self.row_of("b-limit"), r"сцена\s+7\s+—\s+остановлена пределом объёма")
        self.assertIn("потери камеры: 5", self.row_of("c-lost"))
        self.assertRegex(self.row_of("d-open"), r"сцена\s+7\s+—\s+in_progress")
        self.assertRegex(self.row_of("e-future"), r"версия 3\s+\?\s+\?\s+версия 3 не поддерживается этим сценарием")

    def test_manifest_written_by_the_real_writer_is_understood(self) -> None:
        """Манифест не придуман тестом, а написан Rust-писателем (эталон формата): имена полей сверены с ним."""
        manifest = json.loads((REAL_SCENE_FIXTURE / "series.json").read_text(encoding="utf-8"))
        self.phone.add_manifest("real-scene", manifest, 4096)
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertRegex(self.row_of("real-scene"), r"сцена\s+37\s+—\s+остановлена; потери камеры: 1")
        self.assertNotIn("real-scene", self.phone.series)

    def test_unfinished_real_manifest_stays_on_the_phone(self) -> None:
        """«Ещё пишется» решает состояние, даже если к тексту исхода добавлены потери камеры."""
        manifest = json.loads((REAL_SCENE_FIXTURE / "series.json").read_text(encoding="utf-8"))
        manifest["outcome"] = {"state": "in_progress"}
        self.phone.add_manifest("real-open", manifest, 4096)
        self.run_main()
        self.assertIn("real-open", self.phone.series)
        self.assertFalse((self.destination / "real-open").exists())

    def test_list_of_valid_scenes_exits_ok(self) -> None:
        self.phone.add_scene("scene-limit", SIZE_LIMIT)
        self.assertEqual(self.run_list(), pull.EXIT_OK)


if __name__ == "__main__":
    unittest.main()
