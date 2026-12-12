"""Тесты допусков чёрного ящика по типу муксера, порогов шага видео (доли периода кадра) и показов без времени.

Общие помощники (генератор журнала, ffmpeg, ``run_tool``) берутся из ``test_flight_recorder`` импортом модуля
(не имён: иначе unittest собрал бы его тесты второй раз). Проверяется результат команд: итог ``reconcile``, кадр ``at``,
перечень аномалий ``anomalies``, сводка ``summary``. Видео — настоящий файл от ``ffmpeg``; без него тесты пропускаются.
"""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import test_flight_recorder as base  # noqa: E402  (путь к tests/ добавлен строкой выше)


def with_backend(builder: base.JournalBuilder, backend: str | None, drift_us: int = 0) -> base.JournalBuilder:
    """Муксер ``backend`` в заголовке (``None`` — ключа нет) и время пакетов в файле со сдвигом ``±drift_us`` (знак чередуется)."""
    if backend is None:
        del builder.header["video"]["muxer_backend"]
    else:
        builder.header["video"]["muxer_backend"] = backend
    for number, record in enumerate(base.packet_records(builder)):
        record["file_pts_us"] += drift_us if number % 2 else -drift_us
    return builder




@unittest.skipUnless(base.HAS_FFMPEG, base.SKIP_VIDEO_REASON)
class MuxerToleranceTests(base.JournalTestCase):
    """``reconcile`` и ``at --frame-out``: допуск времени по муксеру из заголовка, личность пакета по размеру."""

    @classmethod
    def setUpClass(cls) -> None:
        cls._video_dir = tempfile.TemporaryDirectory()
        cls.video = Path(cls._video_dir.name) / "VID_test.mp4"
        base.make_video(cls.video)

    @classmethod
    def tearDownClass(cls) -> None:
        cls._video_dir.cleanup()

    def write(self, builder: base.JournalBuilder, name: str = "VID_test.journal.jsonl", **kwargs) -> Path:
        base.apply_real_packet_sizes(builder, self.video)  # журнал описывает настоящее видео: размеры пакетов — из файла
        return super().write(builder, name, **kwargs)

    def reconcile(self, builder: base.JournalBuilder) -> tuple[int, dict]:
        code, out, _ = base.run_tool(["reconcile", str(self.write(builder)), "--video", str(self.video), "--json"])
        return code, json.loads(out)

    def test_system_mp4_drift_reconciles_but_the_same_journal_of_an_own_muxer_fails(self) -> None:
        code, result = self.reconcile(with_backend(base.JournalBuilder(), "system_mp4", drift_us=300))  # у телефона замерено до 349-404 мкс
        self.assertEqual(code, 0, result["mismatches"][:2])
        self.assertEqual((result["matched"], result["max_delta_us"]), (base.FRAME_COUNT, 300))
        self.assertEqual((result["tolerance_us"], result["muxer_backend"]), (1000, "system_mp4"))
        _, text, _ = base.run_tool(["reconcile", str(self.directory / "VID_test.journal.jsonl"), "--video", str(self.video)])
        self.assertIn("допуск 1000 мкс для муксера system_mp4", text)
        for backend in ("rust_mov", "rust_mp4"):
            code, result = self.reconcile(with_backend(base.JournalBuilder(), backend, drift_us=300))
            self.assertEqual(code, 1, backend)
            self.assertEqual((result["matched"], result["tolerance_us"], result["warnings"]), (0, 12, []))
        code, result = self.reconcile(with_backend(base.JournalBuilder(), "system_mp4", drift_us=1001))  # дальше допуска
        self.assertEqual((code, result["matched"]), (1, 0))

    def test_unknown_or_absent_backend_uses_strict_tolerance_and_warns(self) -> None:
        for backend, shown in (("hardware_xyz", "'hardware_xyz'"), (None, "не указан")):
            code, result = self.reconcile(with_backend(base.JournalBuilder(), backend))  # время точное: строгий допуск проходит
            self.assertEqual((code, result["tolerance_us"]), (0, 12), backend)
            self.assertTrue(any(shown in w and "строгий допуск" in w for w in result["warnings"]), result["warnings"])
            _, text, _ = base.run_tool(["reconcile", str(self.directory / "VID_test.journal.jsonl"), "--video", str(self.video)])
            self.assertIn("ВНИМАНИЕ: video.muxer_backend", text)
            code, result = self.reconcile(with_backend(base.JournalBuilder(), backend, drift_us=300))  # со сдвигом строгий допуск не пускает
            self.assertEqual((code, result["matched"]), (1, 0), backend)

    def test_size_mismatch_is_reported_with_both_sizes_and_other_pairs_stay_aligned(self) -> None:
        builder = with_backend(base.JournalBuilder(), "system_mp4", drift_us=300)
        base.apply_real_packet_sizes(builder, self.video)
        victim = base.packet_records(builder)[10]
        real_size, victim["size_bytes"] = victim["size_bytes"], victim["size_bytes"] + 1
        builder.records.remove(base.packet_records(builder)[20])  # потерянный пакет не сдвигает остальные пары
        journal = base.JournalTestCase.write(self, builder)  # без подмены размеров на настоящие
        code, out, _ = base.run_tool(["reconcile", str(journal), "--video", str(self.video), "--json"])
        result = json.loads(out)
        self.assertEqual((code, result["ok"], result["matched"]), (1, False, base.FRAME_COUNT - 1))
        self.assertEqual(sorted(m["problem"] for m in result["mismatches"]), ["file_only", "size_mismatch"])
        size_problem = next(m for m in result["mismatches"] if m["problem"] == "size_mismatch")
        self.assertEqual((size_problem["journal_size_bytes"], size_problem["file_size_bytes"]), (real_size + 1, real_size))
        _, text, _ = base.run_tool(["reconcile", str(journal), "--video", str(self.video)])
        self.assertIn(f"в журнале {real_size + 1} байт, в файле {real_size} байт", text)

    def test_journal_packet_without_size_is_reported_not_silently_accepted(self) -> None:
        builder = base.JournalBuilder()
        base.apply_real_packet_sizes(builder, self.video)
        del base.packet_records(builder)[5]["size_bytes"]
        code, out, _ = base.run_tool(["reconcile", str(base.JournalTestCase.write(self, builder)), "--video", str(self.video), "--json"])
        self.assertEqual((code, [m["problem"] for m in json.loads(out)["mismatches"]]), (1, ["size_missing"]))

    def test_at_frame_extraction_uses_the_backend_tolerance(self) -> None:
        target, png = 30, self.directory / "frame.png"
        for backend, expected_code in (("system_mp4", 0), ("rust_mov", 1)):  # у своего муксера 300 мкс — уже не тот кадр
            png.unlink(missing_ok=True)
            journal = self.write(with_backend(base.JournalBuilder(), backend, drift_us=300))
            code, out, _ = base.run_tool(["at", str(journal), "--file-time", "0.505", "--video", str(self.video), "--frame-out", str(png), "--json"])
            self.assertEqual(code, expected_code, out)
        self.assertTrue(any("допуск 12 мкс" in problem for problem in json.loads(out)["problems"]))
        self.assertFalse(png.exists())
        journal = self.write(with_backend(base.JournalBuilder(), "system_mp4", drift_us=300))
        base.run_tool(["at", str(journal), "--file-time", "0.505", "--video", str(self.video), "--frame-out", str(png)])
        self.assertEqual(png.read_bytes(), base.reference_frame_png(self.video, target, self.directory / "ref.png"))
        journal = self.write(with_backend(base.JournalBuilder(), "hardware_xyz"))  # неизвестный муксер: предупреждение и в at
        _, out, _ = base.run_tool(["at", str(journal), "--file-time", "0.505", "--video", str(self.video), "--frame-out", str(png), "--json"])
        self.assertTrue(any("hardware_xyz" in warning for warning in json.loads(out)["warnings"]))


class StepThresholdAndPresentTests(base.JournalTestCase):
    """Пороги шага видео как доли периода кадра; показы без времени от драйвера; неровность только между подряд идущими id."""

    def test_wait_spike_over_journal_median_is_found_but_constant_lookahead_is_not(self) -> None:
        builder = base.JournalBuilder()
        for index in range(base.FRAME_COUNT):
            builder.one("video_step", index)["wait_ns"] = 69_000_000  # окно упреждения стабилизатора ждёт всегда
        builder.one("video_step", 10)["wait_ns"] = 80_000_000  # на 11 мс дольше обычного, меньше периода 16,7 мс: терпим
        builder.one("video_step", 20)["wait_ns"] = 90_000_000  # на 21 мс дольше: больше периода
        found, _ = self.anomalies(builder)
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [("slow_wait_ns", base.FIRST_SEQ + 20)])
        self.assertIn("порог 85.67 мс = обычное 69.00 мс + 1 x период кадра 16.67 мс", found[0]["text"])

    def test_gpu_time_threshold_scales_with_frame_period(self) -> None:
        for period_ns, expected in ((base.FRAME_PERIOD_NS, ["slow_gpu_total_ns"]), (2 * base.FRAME_PERIOD_NS, [])):  # 60 и 30 к/с
            builder = base.JournalBuilder(period_ns=period_ns)
            builder.one("video_step_gpu", 10)["gpu_total_ns"] = 20_000_000
            found, _ = self.anomalies(builder)
            self.assertEqual([a["kind"] for a in found], expected, f"период {period_ns} нс")
            if expected:
                self.assertIn("порог 12.50 мс = 0.75 x период кадра 16.67 мс", found[0]["text"])

    def test_checks_without_enough_data_are_skipped_with_a_warning_instead_of_guessing(self) -> None:
        builder = base.JournalBuilder()
        builder.records = [r for r in builder.records if not (r["k"] == "video_step" and r["seq"] >= base.FIRST_SEQ + 3)]  # 3 шага: мало для медианы
        builder.one("video_step", 1)["wait_ns"] = 900_000_000
        builder.one("video_step", 2)["cpu_ns"] = 20_000_000
        found, out = self.anomalies(builder)
        self.assertEqual([a["kind"] for a in found], ["slow_cpu_ns"])  # период известен: проверка процессора работает
        warnings = json.loads(out)["warnings"]
        self.assertEqual(len(warnings), 1)
        self.assertIn("wait_ns", warnings[0])
        no_period = base.JournalBuilder(frame_count=4)  # 3 интервала кадров: периода нет
        no_period.one("video_step", 1)["cpu_ns"] = 20_000_000
        found, out = self.anomalies(no_period)
        self.assertEqual(found, [])
        self.assertTrue(any("период кадра неизвестен" in w for w in json.loads(out)["warnings"]))

    def deferred_builder(self) -> base.JournalBuilder:
        """Как на телефоне: показ отложен до конца работы GPU (исход тика ``deferred``), время показа приходит записью после."""
        builder = base.JournalBuilder()
        for record in builder.records:
            if record["k"] == "screen_tick":
                record["outcome"] = "deferred"
        return builder

    def test_present_without_driver_timing_is_dropped_unknown_or_unjudged_tail(self) -> None:
        builder = self.deferred_builder()
        builder.one("screen_presented", 11)["actual_ns"] = builder.one("screen_presented", 9)["actual_ns"] + base.FRAME_PERIOD_NS
        builder.remove("screen_presented", 10)  # соседи 9 и 11 в одном такте: кадр до стекла не дошёл
        builder.remove("screen_presented", 20)  # соседи через такт: причина неизвестна
        builder.remove("screen_presented", base.FRAME_COUNT - 1)  # после последней записи времени: хвост не выгружен
        found, out = self.anomalies(builder)
        dropped = [a for a in found if a["kind"] == "screen_frame_dropped"]
        self.assertEqual([a["seq"] for a in dropped], [base.FIRST_SEQ + 10], "одиночные неизвестные и хвост аномалиями не считаются")
        self.assertIn("SurfaceFlinger", dropped[0]["text"])
        self.assertIn(f"shown_seq={base.FIRST_SEQ + 10}", dropped[0]["text"])
        self.assertIn(f"shown_sensor_ns={builder.sensor_ns(10)}", dropped[0]["text"])
        self.assertNotIn("frame_skipped_by_screen", {a["kind"] for a in found}, "отброшенный композитором тик по-прежнему считается показанным")
        warnings = [w for w in json.loads(out)["warnings"] if "без времени от драйвера" in w]
        self.assertEqual(len(warnings), 1)
        self.assertIn("1 из 59", warnings[0])  # неизвестный один; тиков без хвоста 59
        self.assertIn("показан ли кадр — неизвестно", warnings[0])
        journal = self.write(builder)
        _, out, _ = base.run_tool(["summary", str(journal), "--json"])
        self.assertEqual(json.loads(out)["present_timing"], {"shown_total": 59, "unknown": 1, "dropped_by_compositor": 1, "not_yet_drained": 1})
        for index, file_time, verdict in ((10, "0.17", "dropped_by_compositor"), (20, "0.335", "unknown"), (30, "0.505", "timed")):
            _, out, _ = base.run_tool(["at", str(journal), "--file-time", file_time, "--json"])
            screen = json.loads(out)["records"]["screen"]
            self.assertEqual([(e["tick"]["tick"], e["present_verdict"]) for e in screen], [(index, verdict)])
        _, text, _ = base.run_tool(["at", str(journal), "--file-time", "0.17"])
        self.assertIn("ОТБРОШЕН КОМПОЗИТОРОМ", text)

    def test_neighbours_of_a_missing_present_are_compared_only_within_one_swapchain_generation(self) -> None:
        for generation_after, expected in ((1, ["screen_frame_dropped"]), (2, [])):  # контроль: без смены поверхности это отброс
            builder = self.deferred_builder()
            for record in builder.records:
                if record["k"] in ("screen_tick", "screen_presented") and record.get("present_id", 0) > 40:
                    record["swapchain_gen"] = generation_after
            builder.one("screen_presented", 41)["actual_ns"] = builder.one("screen_presented", 39)["actual_ns"] + base.FRAME_PERIOD_NS
            builder.remove("screen_presented", 40)  # id 41: сосед k-1 (id 40) — из другой поверхности, когда generation_after=2
            found, _ = self.anomalies(builder)
            self.assertEqual([a["kind"] for a in found if a["kind"].startswith("screen_frame")], expected, f"gen после {generation_after}")

    def test_uneven_present_is_judged_only_between_consecutive_ids_with_timing_in_one_generation(self) -> None:
        missing = base.JournalBuilder()
        missing.remove("screen_presented", 30)  # драйвер не вернул время id 31: интервал 30 -> 32 вдвое длиннее, но это не неровность
        found, _ = self.anomalies(missing)
        self.assertEqual([a for a in found if a["kind"] == "uneven_present"], [], "дыра из-за пропавшей записи — не неровный показ")
        real = base.JournalBuilder()
        real.remove("screen_presented", 40)  # пропавшая запись рядом с настоящей неровностью не мешает её найти
        for index in (i for i in range(25, base.FRAME_COUNT) if i != 40):  # с 25-го показ на период позже: у id 25 и 26 интервал 2P
            real.one("screen_presented", index)["actual_ns"] += base.FRAME_PERIOD_NS
        found, _ = self.anomalies(real)
        uneven = [a for a in found if a["kind"] == "uneven_present"]
        self.assertEqual([a["seq"] for a in uneven], [base.FIRST_SEQ + 25])
        self.assertIn("интервал 33.33 мс при обычном 16.67 мс", uneven[0]["text"])
        self.assertIn("present_id 25 -> 26", uneven[0]["text"])
        generations = base.JournalBuilder()
        for record in generations.records:  # новая поверхность с 31-го id: время между поверхностями сравнивать нельзя
            if record["k"] in ("screen_tick", "screen_presented") and record.get("present_id", 0) > 30:
                record["swapchain_gen"] = 2
                if record["k"] == "screen_presented":
                    record["actual_ns"] += 1_000_000_000
        found, _ = self.anomalies(generations)
        self.assertEqual([a for a in found if a["kind"] == "uneven_present"], [])
