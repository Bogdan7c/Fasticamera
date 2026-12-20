"""Забор с НАСТОЯЩИМИ бинарями ``raw-series-check`` и ``raw-series-crc32c`` (шаги 3 и 4): порча байта, быстрый счёт сумм.

Подставной проверяющий не поймает порчу ``frames.bin``: это умеет только настоящий. Бинари собираются командой
``cargo build -p raw-series --bins`` (см. ``raw_series_pull_real_tools``); не собрались — тест падает громко.
"""

from __future__ import annotations

import json
import shutil
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import raw_series_pull as pull  # noqa: E402  (пути к scripts/ и scripts/tests добавлены строками выше)
from raw_series_pull_app_harness import REAL_SCENE_FIXTURE, SCENE_ID, AppPullTestCase, fixture_files  # noqa: E402
from raw_series_pull_common import PullError  # noqa: E402
from raw_series_pull_crc import BinaryCrc32c, crc32c_of_file, locate_crc_binary  # noqa: E402
from raw_series_pull_manifest import file_seals  # noqa: E402
from raw_series_pull_real_tools import real_tools  # noqa: E402

CORRUPTED_FRAMES_FILE = "main-0000.frames.bin"


class RealCrcBinaryTest(unittest.TestCase):
    def test_binary_sum_equals_the_python_reference_and_the_manifest_seal_for_every_sealed_file(self) -> None:
        crc = BinaryCrc32c(real_tools().crc32c)
        seals = file_seals(json.loads((REAL_SCENE_FIXTURE / "series.json").read_text(encoding="utf-8")))
        self.assertGreater(len(seals), 30)
        for name, seal in seals.items():
            path = REAL_SCENE_FIXTURE / name
            self.assertEqual(crc(path), seal.crc32c, name)  # то же, что записал Rust-писатель
            self.assertEqual(crc(path), crc32c_of_file(path), name)  # и что считает запасной Python

    def test_binary_failure_is_an_error_with_the_reason_not_a_silent_fallback(self) -> None:
        crc = BinaryCrc32c(real_tools().crc32c)
        with self.assertRaises(PullError) as caught:
            crc(Path("/nonexistent/no-such-file.bin"))
        self.assertIn("no-such-file.bin", str(caught.exception))

    def test_crc_binary_is_found_beside_the_checker_and_absent_otherwise(self) -> None:
        tools = real_tools()
        self.assertEqual(locate_crc_binary(tools.checker), tools.crc32c)
        self.assertIsNone(locate_crc_binary(Path("/nonexistent/dir/raw-series-check")))

    def test_missing_crc_binary_leaves_python_and_says_so_in_one_line(self) -> None:
        lines: list[str] = []
        calculator = pull.choose_crc_calculator(Path("/nonexistent/dir/raw-series-check"), lines.append)
        self.assertIs(calculator, crc32c_of_file)
        self.assertEqual(len(lines), 1)
        self.assertIn("Python", lines[0])
        quiet: list[str] = []
        self.assertIsInstance(pull.choose_crc_calculator(real_tools().checker, quiet.append), BinaryCrc32c)
        self.assertEqual(quiet, [])


class RealToolsPullTest(AppPullTestCase):
    def run_with_real_tools(self, *extra: str) -> int:
        tools = real_tools()
        # checker=None: ``main`` сам берёт ``--checker`` и ищет рядом ``raw-series-crc32c``
        return self.run_cli(self.pull_argv("--checker", str(tools.checker), *extra), checker=None)

    def test_valid_scene_passes_the_real_checker_and_the_real_crc_and_is_deleted(self) -> None:
        originals = self.add_fixture_scene()
        self.assertEqual(self.run_with_real_tools(), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.server.scenes, {})
        self.assertFalse([line for line in self.output if "на Python" in line])  # быстрый счёт подхвачен

    def test_flipped_byte_in_frames_bin_is_found_by_the_checker_and_nothing_is_deleted(self) -> None:
        self.add_fixture_scene()
        damaged = bytearray(self.server.scenes[SCENE_ID].files[CORRUPTED_FRAMES_FILE])
        damaged[100] ^= 0x01  # в манифесте у frames.bin печати нет: порчу ловит только проверка бинарём
        self.server.scenes[SCENE_ID].files[CORRUPTED_FRAMES_FILE] = bytes(damaged)
        self.assertEqual(self.run_with_real_tools(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.server.requests_of("DELETE"), [])
        self.assertIn(SCENE_ID, self.server.scenes)
        row = self.row_of(SCENE_ID)
        self.assertIn("проверка вернула код", row)
        self.assertIn("Скачать заново", row)

    def test_following_the_hint_downloads_the_record_again_and_it_passes(self) -> None:
        self.add_fixture_scene()
        good_bytes = self.server.scenes[SCENE_ID].files[CORRUPTED_FRAMES_FILE]
        damaged = bytearray(good_bytes)
        damaged[100] ^= 0x01
        self.server.scenes[SCENE_ID].files[CORRUPTED_FRAMES_FILE] = bytes(damaged)
        self.assertEqual(self.run_with_real_tools(), pull.EXIT_PROBLEMS)
        # повтор команды без совета упирается в «уже на ПК»: ничего не качается, проверка снова красная, совет повторяется
        requests_before = len(self.server.requests_of("GET"))
        self.assertEqual(self.run_with_real_tools(), pull.EXIT_PROBLEMS)
        self.assertIn("Скачать заново", self.row_of(SCENE_ID))
        file_requests_after = [r for r in self.server.requests_of("GET")[requests_before:] if "/files/" in r.path and "series.json" not in r.path]
        self.assertEqual(file_requests_after, [])
        # совет: удалить каталог на ПК и повторить; телефон к тому времени отдаёт целый файл
        shutil.rmtree(self.destination / SCENE_ID)
        self.server.scenes[SCENE_ID].files[CORRUPTED_FRAMES_FILE] = good_bytes
        self.assertEqual(self.run_with_real_tools(), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), fixture_files())
        self.assertEqual(self.server.scenes, {})


if __name__ == "__main__":
    unittest.main()
