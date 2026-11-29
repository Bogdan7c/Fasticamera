"""Тесты переноса серий RAW: подставной adb и подставной проверяющий бинарь, телефон не нужен."""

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
            "outcome": {"state": state},
            "counters": {"written": 3, "skipped": {"queue_overflow": 2}},
        }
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


class PullScenarioTest(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
