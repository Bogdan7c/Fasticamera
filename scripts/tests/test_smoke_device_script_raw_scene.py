"""Сквозные тесты ``device-smoke.sh`` для ``video-budget`` в режиме RAW-сцены (фейковый adb, телефон не нужен).

Проверяется то, что ушло на «телефон» (``am start`` с ``--raw-scene``, команда уборки ``rm -rf`` ровно на названную
сцену или её отсутствие) и что напечатал скрипт (строка ``RAW_SCENE_ROW``).
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SCRIPTS_DIR))
sys.path.insert(0, str(Path(__file__).resolve().parent))
from raw_scene_fixtures import SCENE_NAME, SCENES_DIRECTORY, mutated, passed_result  # noqa: E402
from test_smoke_device_script import FAKE_ADB, FIXTURES, SERIAL, result_line  # noqa: E402

SCENE_PATH = f"{SCENES_DIRECTORY}/{SCENE_NAME}"


class RawSceneScriptTests(unittest.TestCase):
    def setUp(self) -> None:
        temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(temp_dir.cleanup)
        work = Path(temp_dir.name)
        (work / "bin").mkdir()
        fake_adb = work / "bin" / "adb"
        fake_adb.write_text(FAKE_ADB, encoding="utf-8")
        fake_adb.chmod(0o755)
        self.fake_bin = work / "bin"
        self.adb_log = work / "adb.log"
        self.adb_log.write_text("", encoding="utf-8")
        self.apk = work / "app.apk"
        self.apk.write_bytes(b"")
        self.logcat = work / "logcat.txt"
        self.dump = work / "dump.xml"
        self.dump.write_text((FIXTURES / "dialog_aosp.xml").read_text(encoding="utf-8"), encoding="utf-8")

    def run_script(self, scenario_result: dict, *arguments: str) -> subprocess.CompletedProcess[str]:
        self.logcat.write_text(result_line(scenario_result), encoding="utf-8")
        environment = dict(os.environ)
        environment.update(
            PATH=f"{self.fake_bin}{os.pathsep}{environment['PATH']}",
            ANDROID_SERIAL=SERIAL,
            FASTICAMERA_APK_PATH=str(self.apk),
            FAKE_ADB_LOG=str(self.adb_log),
            FAKE_LOGCAT_FILE=str(self.logcat),
            FAKE_DUMP_FILE=str(self.dump),
            FAKE_FAILING_PM_COMMAND="",
        )
        return subprocess.run(
            ["bash", str(SCRIPTS_DIR / "device-smoke.sh"), "--no-build", "--variant", "release", *arguments],
            capture_output=True,
            text=True,
            env=environment,
            timeout=60,
        )

    def adb_calls(self) -> list[str]:
        return self.adb_log.read_text(encoding="utf-8").splitlines()

    def deletions(self) -> list[str]:
        return [call for call in self.adb_calls() if " rm " in f" {call} " or "shell rm" in call]

    def test_the_scene_run_deletes_exactly_its_own_scene_and_prints_the_row(self) -> None:
        completed = self.run_script(passed_result(), "--raw-scene", "on", "video-budget")

        output = completed.stdout + completed.stderr
        self.assertEqual(completed.returncode, 0, output)
        self.assertEqual(self.deletions(), [f"-s {SERIAL} shell rm -rf {SCENE_PATH}"])
        start = next(call for call in self.adb_calls() if "am start" in call)
        self.assertIn("-e raw_scene on", start)
        self.assertRegex(output, r"RAW_SCENE_ROW \{")
        self.assertIn(f'"scene_name":"{SCENE_NAME}"', output)
        self.assertIn('"scene_cleanup":"deleted"', output)

    def test_keep_captures_leaves_the_scene_on_the_phone(self) -> None:
        completed = self.run_script(passed_result(), "--raw-scene", "on", "--keep-captures", "video-budget")

        output = completed.stdout + completed.stderr
        self.assertEqual(completed.returncode, 0, output)
        self.assertEqual(self.deletions(), [])
        self.assertIn("--keep-captures", output)
        self.assertRegex(output, r"RAW_SCENE_ROW \{")

    def test_an_unclosed_scene_is_left_alone_and_the_run_fails(self) -> None:
        result = mutated(scene__closed=False, scene__not_closed_reason="сцена не закрыта", findings=None)

        completed = self.run_script(result, "--raw-scene", "on", "video-budget")

        output = completed.stdout + completed.stderr
        self.assertNotEqual(completed.returncode, 0, output)
        self.assertEqual(self.deletions(), [])
        self.assertIn('"scene_closed":false', output)

    def test_a_scene_without_a_name_in_the_row_deletes_nothing(self) -> None:
        completed = self.run_script(mutated(scene__name=None), "--raw-scene", "on", "video-budget")

        self.assertEqual(self.deletions(), [])
        self.assertNotEqual(completed.returncode, 0, completed.stdout + completed.stderr)

    def test_a_name_with_dots_or_slashes_is_never_passed_to_rm(self) -> None:
        for name in ("..", "a/b"):
            with self.subTest(name=name):
                self.adb_log.write_text("", encoding="utf-8")
                result = mutated(scene__name=name, scene__directory=f"{SCENES_DIRECTORY}/{name}")

                completed = self.run_script(result, "--raw-scene", "on", "video-budget")

                self.assertEqual(self.deletions(), [], name)
                self.assertNotEqual(completed.returncode, 0, completed.stdout + completed.stderr)

    def test_the_header_example_is_a_working_command_the_script_accepts_before_the_phone(self) -> None:
        text = (SCRIPTS_DIR / "device-smoke.sh").read_text(encoding="utf-8")
        match = re.search(
            r"scripts/device-smoke\.sh (--variant release --raw-scene on --keep-captures --video-budget-plan '([^']*)' video-budget)", text
        )
        self.assertIsNotNone(match, "в шапке нет рабочей команды со сценой")
        plan = match.group(2)

        completed = self.run_script(passed_result(), "--raw-scene", "on", "--keep-captures", "--video-budget-plan", plan, "video-budget")

        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertIn(f"-e video_budget_plan '{plan}'", "\n".join(self.adb_calls()))
        self.assertEqual(self.deletions(), [])


if __name__ == "__main__":
    unittest.main()
