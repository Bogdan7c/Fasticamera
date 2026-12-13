"""Тесты аномалий слоя «Denoise & Motion» (``anomalies``): каждая находится на ПРАВИЛЬНОМ кадре и только там.

Контрольный журнал без сбоев даёт пустой результат; сбой подкладывается одним вызовом построителя, и тест проверяет вид,
``seq``, время в файле и число находок. Порог берётся из ``flight_recorder_thresholds.toml`` (свой файл порогов меняет итог).
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from denoise_journal_builder import DenoiseJournalBuilder, seq_of  # noqa: E402

DENOISE_ANOMALY_KINDS = (
    "denoise_reset_run", "denoise_gpu_fallback_run", "denoise_history_rejected_burst", "denoise_short_history_run", "denoise_refused", "denoise_reset_unexplained",
    "processing_lane_records_lost",
)
ANCHOR_ECHO = {"anchor_missing": "gpu_fallback_reset", "motion": "different_stream"}


class DenoiseAnomalyTestCase(base.JournalTestCase):
    def found(self, builder: base.JournalBuilder, *extra: str, kinds: tuple[str, ...] = DENOISE_ANOMALY_KINDS) -> list[dict]:
        anomalies, _ = self.anomalies(builder, *extra)
        return [anomaly for anomaly in anomalies if anomaly["kind"] in kinds]

    def thresholds_file(self, text: str) -> str:
        path = self.directory / "denoise_thresholds.toml"
        path.write_text(text, encoding="utf-8")
        return str(path)

    def assert_single(self, builder: base.JournalBuilder, kind: str, seq: int, *extra: str) -> dict:
        """Ровно одна находка слоя, она нужного вида на нужном кадре, а время в файле — время пакета этого кадра."""
        found = self.found(builder, *extra)
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [(kind, seq)], found)
        self.assertAlmostEqual(found[0]["file_time_s"], base.file_pts_us(seq - base.FIRST_SEQ) / 1e6, places=6)
        return found[0]


class QuietJournalTests(DenoiseAnomalyTestCase):
    def test_a_clean_recording_with_only_the_first_frame_reset_has_no_denoise_findings(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        self.assertEqual(self.found(builder), [])
        anomalies, _ = self.anomalies(builder)
        self.assertEqual([a["kind"] for a in anomalies if a["kind"].startswith("event:denoise")], [], "base-события шумодава общей строкой не дублируются")

    def test_one_clean_reset_does_not_make_a_short_history_run(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        builder.cpu_restart(30, "requested", cause="lens_changed")  # после сброса честно остаются 8 коротких кадров — это не серия
        self.assertEqual(self.found(builder), [])

    def test_resets_explained_by_a_named_cause_are_not_unexplained(self) -> None:
        builder = DenoiseJournalBuilder(frame_count=300)  # 5 секунд: сбросы редкие, частота в норме
        builder.cpu_restart(0, "first_frame")
        builder.cpu_restart(70, "stream_changed")
        builder.cpu_restart(140, "requested", cause="explicit")
        builder.cpu_restart(210, "requested", cause="recreated_new_extent")
        builder.cpu_restart(280, "motion_unavailable")
        builder.zoom_changed(280)  # смена плана зума рядом объясняет «нет движения»
        self.assertEqual(self.found(builder), [])


class ResetRunTests(DenoiseAnomalyTestCase):
    def test_resets_every_five_frames_are_one_run_at_its_first_reset(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        for index in range(5, 60, 5):
            builder.cpu_restart(index, "requested", cause="explicit")  # объяснены: остаётся только частота
        runs = self.found(builder, kinds=("denoise_reset_run",))
        self.assertEqual([(a["kind"], a["seq"]) for a in runs], [("denoise_reset_run", seq_of(5))])
        self.assertIn("11 сбросов", runs[0]["text"])
        self.assertIn("requested=11", runs[0]["text"])

    def test_three_resets_in_a_second_stay_quiet_and_four_make_a_run(self) -> None:
        builder = DenoiseJournalBuilder()
        for index in (10, 20, 30):
            builder.cpu_restart(index, "requested", cause="explicit")
        self.assertEqual(self.found(builder, kinds=("denoise_reset_run",)), [])
        builder.cpu_restart(40, "requested", cause="explicit")
        self.assertEqual([a["seq"] for a in self.found(builder, kinds=("denoise_reset_run",))], [seq_of(10)])

    def test_first_frame_with_a_named_cause_counts_as_a_real_reset(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")  # настоящий старт цепочки: не считается
        for index in (10, 20, 30, 40):  # пересоздание шумодава посреди записи: first_frame с причиной — настоящие сбросы
            builder.cpu_restart(index, "first_frame", cause="recreated_new_extent")
        self.assertEqual([a["seq"] for a in self.found(builder, kinds=("denoise_reset_run",))], [seq_of(10)])

    def test_the_gpu_reset_and_its_cpu_echo_count_once(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        for index in (10, 20, 30):  # три НАСТОЯЩИХ сброса видеокарты; эхо каждого — запись процессора, второго сброса нет
            builder.gpu_reset(index)
            builder.cpu_restart(index + 2, "motion_unavailable", **ANCHOR_ECHO)
        self.assertEqual(self.found(builder, kinds=("denoise_reset_run",)), [], "6 записей процессора+видеокарты дали бы серию, 3 настоящих сброса — нет")

    def test_the_threshold_comes_from_the_file(self) -> None:
        builder = DenoiseJournalBuilder()
        for index in (10, 20):
            builder.cpu_restart(index, "requested", cause="explicit")
        strict = self.thresholds_file("denoise_reset_run_per_second = 1.0\n")
        self.assertEqual([a["seq"] for a in self.found(builder, "--thresholds", strict, kinds=("denoise_reset_run",))], [seq_of(10)])

    def test_prehistory_resets_are_ignored(self) -> None:
        builder = DenoiseJournalBuilder()
        for number in range(6):  # предыстория: шумодав взводится дважды, много first_frame/сбросов до нажатия «Запись»
            moment = base.BOOT_BASE_NS - 900_000_000 + number * 10_000_000
            builder.permanent.append({"k": "denoise_frame", "t": moment, "seq": 50 + number, "sensor_ns": moment - 5_000_000, "outcome": "restarted",
                                      "restart": {"reason": "motion_unavailable"}, "history": {"frames_held": 0, "limit": 16}})
        self.assertEqual(self.found(builder), [])


class GpuAndHistoryTests(DenoiseAnomalyTestCase):
    def test_gpu_fallback_clusters_name_the_gpu_frame_and_the_echo_delay(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20, usable_tiles=3, inlier_tiles=1, required_inliers=6)
        builder.gpu_reset(22)
        builder.cpu_restart(24, "motion_unavailable", **ANCHOR_ECHO)
        builder.gpu_reset(45)
        runs = self.found(builder, kinds=("denoise_gpu_fallback_run",))
        self.assertEqual([a["seq"] for a in runs], [seq_of(20), seq_of(45)])
        self.assertIn("2 раз", runs[0]["text"])
        self.assertIn("плиток годных 3, согласных 1, нужно 6", runs[0]["text"])
        self.assertIn("через 2..2 кадров", runs[0]["text"])
        self.assertIn("эха на процессоре нет", runs[1]["text"])
        only_clusters = self.thresholds_file("denoise_gpu_fallback_run_min_count = 2\n")
        self.assertEqual([a["seq"] for a in self.found(builder, "--thresholds", only_clusters, kinds=("denoise_gpu_fallback_run",))], [seq_of(20)])

    def test_gpu_resets_named_by_a_fallback_run_are_not_repeated_as_unexplained(self) -> None:
        # На стенде быстрой панорамы видеокарта сбрасывает память 36 раз: каждый сброс обязан быть назван ОДИН раз (серией со своими
        # числами решателя), а не ещё и 36 раз «необъяснённым».
        builder = DenoiseJournalBuilder()
        for index in (20, 22, 24, 26):
            builder.gpu_reset(index, usable_tiles=0, inlier_tiles=0, required_inliers=12)
        found = self.found(builder, kinds=("denoise_gpu_fallback_run", "denoise_reset_unexplained"))
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [("denoise_gpu_fallback_run", seq_of(20))])
        self.assertIn("4 раз", found[0]["text"])

    def test_follow_up_verdicts_are_one_reset_in_the_run_and_the_frequency(self) -> None:
        builder = DenoiseJournalBuilder()
        for index in (20, 24):  # соседние сбросы одной серии (не дальше denoise_cluster_gap_frames)
            builder.gpu_reset(index, usable_tiles=0, inlier_tiles=0, required_inliers=12)
            builder.gpu_follow_up(index + 1)
        found = self.found(builder, kinds=("denoise_gpu_fallback_run", "denoise_reset_unexplained", "denoise_reset_run"))
        self.assertEqual([a["kind"] for a in found], ["denoise_gpu_fallback_run"])
        self.assertIn("2 раз", found[0]["text"], "две серии по одному сбросу, а не четыре")
        self.assertIn("ещё 2 хвостовых вердиктов", found[0]["text"])

    def test_a_gpu_reset_below_the_run_threshold_is_still_told_as_unexplained(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20)
        builder.gpu_reset(22)
        builder.gpu_reset(45)  # одиночный: серии из двух не образует
        only_clusters = self.thresholds_file("denoise_gpu_fallback_run_min_count = 2\n")
        found = self.found(builder, "--thresholds", only_clusters, kinds=("denoise_gpu_fallback_run", "denoise_reset_unexplained"))
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [("denoise_gpu_fallback_run", seq_of(20)), ("denoise_reset_unexplained", seq_of(45))])

    def test_resets_one_after_another_make_a_short_history_run(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        for index in range(5, 60, 5):  # память никогда не копится дальше 4 кадров
            builder.cpu_restart(index, "requested", cause="explicit")
        found = self.found(builder, kinds=("denoise_short_history_run",))
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [("denoise_short_history_run", seq_of(0))])
        self.assertIn("60 кадров подряд", found[0]["text"])
        self.assertIn("наибольшая 4", found[0]["text"])

    def test_refusals_group_consecutive_frames_of_one_label(self) -> None:
        builder = DenoiseJournalBuilder()
        for index in (20, 21, 22):
            builder.frame(index, outcome="refused", refusal="facts_missing")
        builder.frame(40, outcome="failed", refusal="extent_mismatch")
        found = self.found(builder, kinds=("denoise_refused",))
        self.assertEqual([(a["seq"]) for a in found], [seq_of(20), seq_of(40)])
        self.assertIn("refused 3 кадров подряд", found[0]["text"])
        self.assertIn("facts_missing", found[0]["text"])
        self.assertIn("failed 1 кадров подряд", found[1]["text"])


class ThresholdSanityTests(DenoiseAnomalyTestCase):
    def test_a_run_threshold_not_above_the_short_history_limit_is_warned_about(self) -> None:
        builder = DenoiseJournalBuilder()
        loose = self.thresholds_file("denoise_short_history_run_min_frames = 5\n")
        journal = self.write(builder)
        code, out, _ = base.run_tool(["anomalies", str(journal), "--limit", "0", "--json", "--thresholds", loose])
        self.assertEqual(code, 0)
        self.assertTrue(any("denoise_short_history_run_min_frames" in warning for warning in json.loads(out)["warnings"]))
        code, out, _ = base.run_tool(["anomalies", str(journal), "--limit", "0", "--json"])
        self.assertEqual(json.loads(out)["warnings"], [], "умолчания согласованы: предупреждений нет")


class UnexplainedAndLaneTests(DenoiseAnomalyTestCase):
    def test_a_reset_with_no_named_cause_and_nothing_nearby_is_unexplained(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        builder.cpu_restart(25, "motion_unreliable", motion="blur")
        found = self.assert_single(builder, "denoise_reset_unexplained", seq_of(25))
        self.assertIn("reason=motion_unreliable", found["text"])
        self.assertIn("motion=blur", found["text"])

    def test_unknown_labels_and_failure_causes_do_not_explain_and_are_shown(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(10, "from_the_future", cause="new_cause")
        builder.cpu_restart(30, "requested", cause="processing_failed")
        builder.cpu_restart(50, "requested", cause="other_new_cause")
        found = self.found(builder, kinds=("denoise_reset_unexplained",))
        self.assertEqual([a["seq"] for a in found], [seq_of(10), seq_of(30), seq_of(50)])
        self.assertIn("reason=from_the_future cause=new_cause", found[0]["text"])
        self.assertIn("cause=processing_failed", found[1]["text"])
        self.assertIn("cause=other_new_cause", found[2]["text"])

    def test_a_gpu_reset_beside_a_lens_switch_is_explained_but_still_a_gpu_run(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20)
        builder.action(builder.frame_t(20) - 20_000_000, "lens_switched", camera="1")
        found = self.found(builder)
        self.assertEqual([a["kind"] for a in found], ["denoise_gpu_fallback_run"])

    def test_lost_processing_lane_is_reported_and_marks_unexplained_resets(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(25, "motion_unavailable")
        builder.event(builder.frame_t(40), "journal_records_lost", lane="processing", count=7)
        builder.event(builder.frame_t(41), "journal_records_lost", lane="summary", count=3)  # чужая полоса — не наша находка
        found = self.found(builder)
        lost_findings = [a for a in found if a["kind"] == "processing_lane_records_lost"]
        self.assertEqual([a["t"] for a in lost_findings], [builder.frame_t(40)], "одна находка — про полосу processing, не про summary")
        lost = lost_findings[0]
        self.assertIn("потеряла 7 записей", lost["text"])
        unexplained = next(a for a in found if a["kind"] == "denoise_reset_unexplained")
        self.assertIn("потери полосы processing", unexplained["text"])


class UnexplainedRunsTests(DenoiseAnomalyTestCase):
    def test_neighbouring_unexplained_resets_are_one_finding_and_distant_ones_are_separate(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        for index in (20, 22, 24, 26):  # через 2 кадра друг от друга: одна серия (склейка — denoise_cluster_gap_frames = 5)
            builder.cpu_restart(index, "motion_unreliable", motion="blur")
        builder.cpu_restart(45, "motion_unavailable", motion="too_large")
        found = self.found(builder, kinds=("denoise_reset_unexplained",))
        self.assertEqual([a["seq"] for a in found], [seq_of(20), seq_of(45)])
        self.assertIn("4 необъяснённых сбросов подряд (seq %d..%d)" % (seq_of(20), seq_of(26)), found[0]["text"])
        self.assertIn("сброс процессора reason=motion_unreliable motion=blur=4", found[0]["text"], "в тексте серии — что это за сбросы и сколько")
        self.assertIn("reason=motion_unavailable motion=too_large", found[1]["text"], "одиночный сброс — прежний текст")

    def test_a_run_with_one_explained_member_is_split_by_it(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(20, "motion_unreliable", motion="blur")
        builder.cpu_restart(40, "motion_unreliable", motion="blur")
        builder.zoom_changed(40)  # объяснён сменой плана: в находки не входит
        self.assertEqual([a["seq"] for a in self.found(builder, kinds=("denoise_reset_unexplained",))], [seq_of(20)])

    def test_a_gpu_reset_in_the_prehistory_is_judged_by_its_frame_not_by_the_late_verdict(self) -> None:
        builder = DenoiseJournalBuilder()
        # Старт записи между отправкой кадра 5 и вердиктом видеокарты по нему (через 3 кадра): кадр — предыстория, сброс не находка.
        builder.header["started_ns"] = builder.frame_t(5) + 20_000_000
        builder.gpu_reset(5)
        builder.gpu_reset(30)
        found = self.found(builder, kinds=("denoise_gpu_fallback_run",))
        self.assertEqual([a["seq"] for a in found], [seq_of(30)])


class LayerOffTests(DenoiseAnomalyTestCase):
    def test_layer_off_resets_explained_by_a_cause_or_nearby_events_stay_quiet(self) -> None:
        builder = DenoiseJournalBuilder(layers=())
        builder.cpu_restart(0, "first_frame")
        builder.cpu_restart(10, "requested", cause="lens_changed")  # причина названа
        builder.cpu_restart(20, "first_frame", cause="recreated_new_extent")
        builder.cpu_restart(30, "requested", cause="returned_from_background")
        builder.cpu_restart(40, "motion_unavailable")  # причины нет, но сразу после смены объектива
        builder.action(builder.frame_t(40) - 30_000_000, "lens_switched", camera="ultra_wide")
        builder.gpu_reset(50)  # сброс видеокарты рядом с остановкой потока камеры
        builder.action(builder.frame_t(50) - 30_000_000, "camera_stream_inactive")
        anomalies, _ = self.anomalies(builder)
        self.assertEqual([a["kind"] for a in anomalies if a["kind"].startswith("event:denoise")], [], "нормальная запись с переключениями тиха")

    def test_layer_off_only_the_unexplained_resets_are_reported_and_grouped(self) -> None:
        builder = DenoiseJournalBuilder(layers=())
        builder.cpu_restart(10, "requested", cause="lens_changed")  # объяснён
        for index in (20, 22, 24):
            builder.cpu_restart(index, "motion_unreliable")  # три необъяснённых подряд
        builder.cpu_restart(40, "motion_unavailable", cause="processing_failed")  # причина-сбой не объясняет
        anomalies, _ = self.anomalies(builder)
        denoise = [(a["kind"], a["seq"]) for a in anomalies if a["kind"].startswith("event:denoise")]
        self.assertEqual(denoise, [("event:denoise_reset_run", seq_of(20)), ("event:denoise_reset", seq_of(40))])


    def test_layer_off_is_silent_for_denoise_checks_and_a_flood_of_reset_events_is_one_run(self) -> None:
        builder = DenoiseJournalBuilder(layers=())
        builder.cpu_restart(0, "first_frame")  # штатный старт цепочки: общей «аномалией» не становится
        for index in range(5, 60, 5):
            builder.cpu_restart(index, "motion_unavailable")
        builder.gpu_reset(20)
        self.assertEqual(self.found(builder), [])
        anomalies, _ = self.anomalies(builder)
        self.assertEqual(sum(1 for a in anomalies if a["kind"] in ("event:denoise_reset", "event:denoise_gpu_reset")), 0, "по одному не печатаются")
        runs = [a for a in anomalies if a["kind"] == "event:denoise_reset_run"]
        self.assertEqual([a["seq"] for a in runs], [seq_of(5)], "одна находка на серию, на её первом сбросе")
        self.assertIn("12 сбросов памяти шумодава", runs[0]["text"])
        self.assertIn("denoise_gpu_reset=1", runs[0]["text"])
        self.assertIn("denoise_reset=11", runs[0]["text"])
        self.assertIn("motion_unavailable=11", runs[0]["text"])
        self.assertIn(f"seq {seq_of(5)}..{seq_of(55)}", runs[0]["text"])

    def test_isolated_reset_events_stay_separate_findings_when_the_layer_is_off(self) -> None:
        builder = DenoiseJournalBuilder(layers=())
        builder.cpu_restart(10, "motion_unavailable")
        builder.cpu_restart(40, "motion_unreliable")  # дальше окна склейки: другая серия
        anomalies, _ = self.anomalies(builder)
        singles = [(a["kind"], a["seq"]) for a in anomalies if a["kind"].startswith("event:denoise")]
        self.assertEqual(singles, [("event:denoise_reset", seq_of(10)), ("event:denoise_reset", seq_of(40))])

    def test_a_lost_lane_is_reported_even_when_the_layer_is_off(self) -> None:
        builder = DenoiseJournalBuilder(layers=("processing_zoom",))
        builder.event(builder.frame_t(10), "journal_records_lost", lane="processing", count=2)
        self.assertEqual([(a["kind"], a["t"]) for a in self.found(builder)], [("processing_lane_records_lost", builder.frame_t(10))])


if __name__ == "__main__":
    unittest.main()
