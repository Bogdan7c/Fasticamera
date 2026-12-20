"""Команда ``probe``: замер потолка канала по ``/v1/probe`` (среднее без разгона, мин/макс за секунду, байты потоков)."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import raw_series_pull as pull  # noqa: E402  (пути к scripts/ и scripts/tests добавлены строками выше)
from raw_series_pull_app_harness import AppPullTestCase  # noqa: E402
from raw_series_pull_app_http import Endpoint  # noqa: E402
from raw_series_pull_app_probe import run_probe, summarize_probe  # noqa: E402
from raw_series_pull_app_settings import ProbeSettings  # noqa: E402


class ProbeSummaryTest(unittest.TestCase):
    def test_warmup_is_excluded_and_min_max_are_per_bucket_across_streams(self) -> None:
        settings = ProbeSettings(seconds=4.0, streams=2, warmup_seconds=1.0, bucket_seconds=1.0)
        first_stream = [(0.5, 100), (1.2, 1000), (2.5, 3000), (3.5, 2000)]
        second_stream = [(1.5, 500), (3.9, 500)]
        result = summarize_probe([first_stream, second_stream], settings)
        self.assertEqual(result.per_stream_bytes, (6100, 1000))  # байты потока — с разгоном
        self.assertAlmostEqual(result.average_rate, 7000 / 3)  # (1000+500+3000+2000+500) за 3 секунды без разгона
        self.assertEqual(result.min_rate, 1500)  # окно [1,2): 1000 + 500
        self.assertEqual(result.max_rate, 3000)  # окно [2,3): 3000
        self.assertEqual(result.counted_seconds, 3.0)

    def test_samples_after_the_end_of_measurement_are_not_counted(self) -> None:
        settings = ProbeSettings(seconds=2.0, streams=1, warmup_seconds=1.0, bucket_seconds=1.0)
        result = summarize_probe([[(1.5, 400), (2.5, 9999)]], settings)
        self.assertEqual(result.average_rate, 400)
        self.assertEqual((result.min_rate, result.max_rate), (400, 400))


class ProbeAgainstFakeAppTest(AppPullTestCase):
    def test_probe_reads_every_stream_and_reports_a_positive_ceiling(self) -> None:
        settings = ProbeSettings(seconds=0.8, streams=3, warmup_seconds=0.2, bucket_seconds=0.1)
        services = self.services()
        result = run_probe(Endpoint("127.0.0.1", self.server.port), settings, services.timing, services.clock, self.output.append)
        self.assertEqual(len(result.per_stream_bytes), 3)
        self.assertTrue(all(size > 0 for size in result.per_stream_bytes), result.per_stream_bytes)
        self.assertGreater(result.average_rate, 0)
        self.assertLessEqual(result.min_rate, result.average_rate)
        self.assertGreaterEqual(result.max_rate, result.average_rate)
        self.assertEqual(len([r for r in self.server.requests_of("GET") if r.path == "/v1/probe"]), 3)

    def test_probe_command_prints_streams_and_summary_without_adb(self) -> None:
        code = self.run_cli(["probe", "--host", self.host_argument, "--seconds", "0.8", "--streams", "2"])
        self.assertEqual(code, pull.EXIT_OK)
        text = self.output[-1]
        self.assertIn("поток 1:", text)
        self.assertIn("поток 2:", text)
        self.assertIn("среднее", text)
        self.assertIn("минимум", text)
        self.assertIn("максимум", text)
        self.assertEqual(self.adb_processes(), [])

    def test_probe_with_a_too_short_time_is_a_usage_error(self) -> None:
        self.assertEqual(self.run_cli(["probe", "--host", self.host_argument, "--seconds", "0.1"]), pull.EXIT_USAGE)

    def test_probe_without_a_phone_is_exit_2(self) -> None:
        self.server.stop()
        self.assertEqual(self.run_cli(["probe", "--host", f"127.0.0.1:{self.server.port}", "--seconds", "0.8"]), pull.EXIT_NO_DEVICE_OR_TOOL)

    def test_probe_stream_that_the_phone_closes_early_is_an_honest_error(self) -> None:
        self.server.offline = True  # соединение принимается и сразу закрывается: поток замера не начался
        code = self.run_cli(["probe", "--host", self.host_argument, "--seconds", "0.8"])
        self.assertEqual(code, pull.EXIT_NO_DEVICE_OR_TOOL)  # опознание по /v1/info не прошло: телефона для замера нет


if __name__ == "__main__":
    unittest.main()
