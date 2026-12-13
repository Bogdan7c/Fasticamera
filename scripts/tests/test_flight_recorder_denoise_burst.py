"""Тесты находки «история отвергнута» (``denoise_history_rejected_burst``) и её места в ``denoise`` и ``at``.

Провал истории без сброса виден только по сводке ``denoise_temporal``: процессор продолжает складывать кадр, видеокарта сказала
«запасной гироскоп», а шейдер отверг почти всё. Проверяется то, что печатает инструмент: нужный кадр, время его пакета в файле,
число находок, а главное — что нормальное движение (предмет в части кадра) находкой НЕ становится.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from denoise_journal_builder import DenoiseJournalBuilder, DenoiseToolMixin, seq_of  # noqa: E402

KIND = "denoise_history_rejected_burst"
FRAMES = 60
QUIET = [0.01] * 4  # фон: на стенде нормальный кадр отвергает 1-3 % истории
BURST_AT = 30


def recording(*, burst: dict[int, list[float]], frames: int = FRAMES) -> DenoiseJournalBuilder:
    """Журнал со сводкой временного слоя на каждом кадре, кроме первого (там нет истории); ``burst`` — доли отказов по зонам кадров."""
    builder = DenoiseJournalBuilder(frame_count=frames)
    builder.cpu_restart(0, "first_frame")
    for index in range(1, frames):
        builder.temporal_summary(index, burst.get(index, QUIET))
    return builder


class RejectedBurstAnomalyTests(DenoiseToolMixin, base.JournalTestCase):
    def burst_findings(self, builder: base.JournalBuilder, *extra: str) -> list[dict]:
        anomalies, _ = self.anomalies(builder, *extra)
        return [anomaly for anomaly in anomalies if anomaly["kind"] == KIND]

    def test_a_scene_jump_without_a_reset_is_found_at_its_frame_with_the_file_time_of_that_frame(self) -> None:
        builder = recording(burst={BURST_AT: [0.95, 0.9, 0.92, 0.88]})
        builder.align(BURST_AT, status="fallback_gyro", model="none", usable_tiles=0, inlier_tiles=0)
        found = self.burst_findings(builder)
        self.assertEqual([(item["kind"], item["seq"]) for item in found], [(KIND, seq_of(BURST_AT))])
        self.assertAlmostEqual(found[0]["file_time_s"], base.file_pts_us(BURST_AT) / 1e6, places=6)
        text = found[0]["text"]
        self.assertIn("92%", text, "доля отвергнутых ячеек на кадре: (0.95+0.9+0.92+0.88)/4")
        self.assertIn("fallback_gyro", text, "что сказала видеокарта на этом кадре")
        self.assertIn("folded", text, "процессор сброса не объявлял: кадр сложен")
        self.assertIn("c0r0 95%", text, "самые затронутые зоны названы")

    def test_a_moving_object_in_part_of_the_frame_is_not_a_burst(self) -> None:
        # Предмет занимает одну зону из четырёх и отвергается там целиком: на кадре 25 % — нормальное движение, а не провал.
        builder = recording(burst={index: [1.0, 0.0, 0.0, 0.0] for index in range(10, 50)})
        self.assertEqual(self.burst_findings(builder), [])

    def test_a_small_object_at_the_edge_of_the_threshold_decides_exactly_by_the_threshold(self) -> None:
        just_under, just_over = [0.39] * 4, [0.41] * 4
        self.assertEqual(self.burst_findings(recording(burst={BURST_AT: just_under})), [])
        self.assertEqual([item["seq"] for item in self.burst_findings(recording(burst={BURST_AT: just_over}))], [seq_of(BURST_AT)])

    def test_consecutive_bad_frames_are_one_finding_at_the_first_and_far_apart_ones_are_two(self) -> None:
        bad = [0.9] * 4
        one_run = recording(burst={30: bad, 31: bad, 32: bad, 34: bad})  # разрыв в один кадр — та же серия
        found = self.burst_findings(one_run)
        self.assertEqual([item["seq"] for item in found], [seq_of(30)])
        self.assertIn(f"seq {seq_of(30)}..{seq_of(34)}", found[0]["text"])
        self.assertIn("4 кадров", found[0]["text"])
        two_runs = recording(burst={20: bad, 40: bad})
        self.assertEqual([item["seq"] for item in self.burst_findings(two_runs)], [seq_of(20), seq_of(40)])

    def test_a_frame_with_almost_no_history_is_not_judged(self) -> None:
        # Первый кадр после сброса: оценённых ячеек мало (история только начинается), доля отказов на них не говорит ни о чём.
        builder = recording(burst={})
        builder.temporal_summary(BURST_AT, [1.0] * 4, evaluated_per_zone=100)  # 400 из 3136 ячеек оценено — меньше четверти площади
        self.assertEqual(self.burst_findings(builder), [])

    def test_a_burst_on_a_frame_already_called_a_gpu_reset_is_not_reported_twice(self) -> None:
        builder = recording(burst={BURST_AT: [0.9] * 4})
        builder.gpu_reset(BURST_AT)
        anomalies, _ = self.anomalies(builder)
        kinds = [(anomaly["kind"], anomaly["seq"]) for anomaly in anomalies if anomaly["kind"] in (KIND, "denoise_gpu_fallback_run")]
        self.assertEqual(kinds, [("denoise_gpu_fallback_run", seq_of(BURST_AT))], "сброс на видеокарте называет проверка сбросов; дубля нет")

    def test_the_layer_off_gives_no_burst_and_no_crash(self) -> None:
        builder = DenoiseJournalBuilder(layers=("processing_zoom",))
        self.assertEqual(self.burst_findings(builder), [])

    def test_a_frame_without_the_temporal_summary_is_skipped_not_counted_as_good_or_bad(self) -> None:
        builder = recording(burst={BURST_AT: [0.9] * 4})
        builder.permanent = [record for record in builder.permanent if not (record.get("stage") == "denoise_temporal" and record["seq"] == seq_of(BURST_AT + 1))]
        self.assertEqual([item["seq"] for item in self.burst_findings(builder)], [seq_of(BURST_AT)])

    def test_a_lower_threshold_from_a_file_turns_a_milder_jump_into_a_finding(self) -> None:
        builder = recording(burst={BURST_AT: [0.3] * 4})
        self.assertEqual(self.burst_findings(builder), [])
        path = self.directory / "burst_thresholds.toml"
        path.write_text("denoise_burst_rejected_share = 0.25\n", encoding="utf-8")
        self.assertEqual([item["seq"] for item in self.burst_findings(builder, "--thresholds", str(path))], [seq_of(BURST_AT)])


class RejectedBurstReportTests(DenoiseToolMixin, base.JournalTestCase):
    def test_the_denoise_command_lists_the_burst_at_its_frame_with_the_file_time(self) -> None:
        builder = recording(burst={BURST_AT: [0.9] * 4})
        builder.align(BURST_AT, status="fallback_gyro", model="none", usable_tiles=0, inlier_tiles=0, required_inliers=12)
        report = self.tool_json(builder, "denoise")
        bursts = report["history_bursts"]
        self.assertEqual(bursts["count"], 1)
        entry = bursts["list"][0]
        self.assertEqual(entry["seq"], seq_of(BURST_AT))
        self.assertAlmostEqual(entry["file_time_s"], base.file_pts_us(BURST_AT) / 1e6, places=6)
        self.assertAlmostEqual(entry["rejected_share_first"], 0.9, delta=0.001)
        self.assertEqual(entry["alignment"]["status"], "fallback_gyro")
        self.assertEqual(entry["cpu_outcome"], "folded")
        self.assertEqual(entry["zones_over_threshold"], 4)
        journal = self.directory / "VID_test.journal.jsonl"
        code, out, _ = base.run_tool(["denoise", str(journal)])
        self.assertEqual(code, 0)
        line = next(line for line in out.splitlines() if f"seq={seq_of(BURST_AT)}" in line and "история отвергнута" in line)
        self.assertIn(f"файл {base.file_pts_us(BURST_AT) / 1e6:.3f} с", line)

    def test_the_denoise_command_keeps_a_burst_on_a_reset_frame_marked_as_such(self) -> None:
        builder = recording(burst={BURST_AT: [0.9] * 4})
        builder.gpu_reset(BURST_AT)
        entry = self.tool_json(builder, "denoise")["history_bursts"]["list"][0]
        self.assertEqual(entry["reset_on_first_frame"], "gpu_fallback_reset")

    def test_a_quiet_recording_lists_no_bursts(self) -> None:
        self.assertEqual(self.tool_json(recording(burst={}), "denoise")["history_bursts"], {"threshold": 0.4, "count": 0, "list": []})

    def test_the_segment_selection_keeps_only_bursts_inside_it(self) -> None:
        builder = recording(burst={20: [0.9] * 4, 45: [0.9] * 4})
        report = self.tool_json(builder, "denoise", "--seq-from", str(seq_of(40)), "--seq-to", str(seq_of(55)))
        self.assertEqual([entry["seq"] for entry in report["history_bursts"]["list"]], [seq_of(45)])

    def test_at_names_the_burst_on_its_frame_and_stays_silent_on_a_neighbour(self) -> None:
        builder = recording(burst={BURST_AT: [0.9] * 4})
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(BURST_AT) / 1e6:.6f}", "--json"])
        self.assertEqual(code, 0, out)
        bursts = json.loads(out)["records"]["denoise"]["history_bursts"]
        self.assertEqual([entry["seq"] for entry in bursts], [seq_of(BURST_AT)])
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(BURST_AT) / 1e6:.6f}"])
        self.assertIn("провал истории: ЭТОТ кадр входит в серию", out)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(BURST_AT - 1) / 1e6:.6f}"])
        self.assertNotIn("провал истории", out)


if __name__ == "__main__":
    unittest.main()
