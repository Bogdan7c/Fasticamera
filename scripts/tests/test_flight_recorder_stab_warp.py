"""Тесты сводки ``video_warp`` (min/max по зонам), запасной сетки и счётчиков для сверки со старой диагностикой.

Журнал — ``StabJournalBuilder`` плюс записи ``shader_summary`` стадии ``video_warp`` с известными числами по зонам
(``summary_record`` из тестов сводок). Итог кадра по полям ``_min``/``_max`` — наименьшее/наибольшее ПО ЗОНАМ, по остальным —
сумма, как раньше; тесты проверяют именно эти числа, а не сам факт вызова.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import stab_journal_builder as stab  # noqa: E402
import test_flight_recorder as base  # noqa: E402
import test_flight_recorder_summary_zones as zones_tests  # noqa: E402
from flight_recorder_zones import FieldKind, aggregate_over_zones, classify_field  # noqa: E402

FRAMES = 150
ZONES = 16
PIXELS = zones_tests.PIXELS


def warp_zones(frame: int) -> dict[str, list[int]]:
    """Числа по 16 зонам кадра ``frame``: у каждого поля свой экстремум в известной зоне (зона 5 — минимум запаса 37 + frame)."""
    return {
        "edge_px": [10 * z for z in range(ZONES)],  # сумма 1200
        "edge_margin_q4_min": [200 + z if z != 5 else 37 + frame for z in range(ZONES)],
        "edge_overrun_q4_max": [0 if z != 9 else 64 + frame for z in range(ZONES)],
        "still_shift_q4_max": [20 + z if z != 12 else 90 + frame for z in range(ZONES)],
        "still_shift_q4_sum": [1_000_000 * (z + 1) for z in range(ZONES)],  # сумма 136_000_000
    }


def stab_builder_with_warp(frames: int = FRAMES) -> stab.StabJournalBuilder:
    builder = stab.StabJournalBuilder(frames)
    builder.records.extend(zones_tests.summary_record(builder, i, stage="video_warp", variant="warp_dual_lut", zones=warp_zones(i)) for i in range(frames))
    return builder


class WarpSummaryTestCase(base.JournalTestCase):
    def at_json(self, builder: base.JournalBuilder, index: int) -> dict:
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(index) / 1e6:.6f}", "--json"])
        self.assertEqual(code, 0)
        return json.loads(out)

    def at_digest(self, builder: base.JournalBuilder, index: int) -> dict:
        digests = self.at_json(builder, index)["records"]["shader_summary"]
        return next(d for d in digests if d["stage"] == "video_warp")


class FieldAggregationTests(unittest.TestCase):
    def test_min_max_and_sum_fields_are_told_apart_by_suffix(self) -> None:
        self.assertIs(classify_field("edge_margin_q4_min").kind, FieldKind.MIN)
        self.assertIs(classify_field("edge_overrun_q4_max").kind, FieldKind.MAX)
        self.assertIs(classify_field("still_shift_q4_sum").kind, FieldKind.Q_SUM)  # q4_sum остаётся суммой со средним
        self.assertIs(classify_field("edge_px").kind, FieldKind.COUNT)
        self.assertIs(classify_field("clipped_px").kind, FieldKind.COUNT)

    def test_the_single_aggregation_place_gives_min_max_and_sum(self) -> None:
        values = [5, 3, 9]
        self.assertEqual(aggregate_over_zones("edge_margin_q4_min", values), 3)
        self.assertEqual(aggregate_over_zones("still_shift_q4_max", values), 9)
        self.assertEqual(aggregate_over_zones("edge_px", values), 17)
        self.assertEqual(aggregate_over_zones("luma_q1023_sum", values), 17)


class WarpAtTests(WarpSummaryTestCase):
    def test_frame_totals_are_min_and_max_over_zones_and_sums_as_before(self) -> None:
        index = 40
        digest = self.at_digest(stab_builder_with_warp(), index)
        zones = warp_zones(index)
        self.assertEqual(digest["totals"]["edge_margin_q4_min"], 37 + index)  # НЕ сумма зон
        self.assertEqual(digest["totals"]["edge_overrun_q4_max"], 64 + index)
        self.assertEqual(digest["totals"]["still_shift_q4_max"], 90 + index)
        self.assertEqual(digest["totals"]["edge_px"], sum(zones["edge_px"]))
        self.assertEqual(digest["totals"]["still_shift_q4_sum"], sum(zones["still_shift_q4_sum"]))
        self.assertEqual(digest["aggregates"], {"edge_margin_q4_min": "min", "edge_overrun_q4_max": "max", "still_shift_q4_max": "max"})
        self.assertNotIn("edge_margin_q4_min", digest["fractions"])
        self.assertNotIn("edge_margin_q4_min", digest["means"])

    def test_the_warp_digest_is_in_sensor_pixels(self) -> None:
        index = 40
        digest = self.at_digest(stab_builder_with_warp(), index)
        warp = digest["warp"]
        self.assertAlmostEqual(warp["edge_margin_px_min"], (37 + index) / 4)
        self.assertAlmostEqual(warp["edge_overrun_px_max"], (64 + index) / 4)
        self.assertAlmostEqual(warp["still_shift_px_max"], (90 + index) / 4)
        self.assertAlmostEqual(warp["still_shift_px_mean"], 136_000_000 / (4 * PIXELS))

    def test_at_text_prints_the_warp_line_and_marks_min_max_fields(self) -> None:
        index = 40
        builder = stab_builder_with_warp()
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(index) / 1e6:.6f}"])
        self.assertEqual(code, 0)
        self.assertIn(f"edge_margin_q4_min={37 + index} (наименьшее по зонам)", out)
        self.assertIn(f"edge_overrun_q4_max={64 + index} (наибольшее по зонам)", out)
        self.assertIn(f"наименьший запас до края {(37 + index) / 4:g}, наибольший вылет {(64 + index) / 4:g}", out)
        self.assertIn(f"наибольший {(90 + index) / 4:g}", out)

    def test_video_tail_sums_are_unchanged_next_to_the_warp_stage(self) -> None:
        builder = stab_builder_with_warp()
        builder.records.extend(zones_tests.summary_record(builder, i) for i in range(FRAMES))  # video_tail: clipped_px, luma_q1023_sum
        digests = self.at_json(builder, 40)["records"]["shader_summary"]
        tail = next(d for d in digests if d["stage"] == "video_tail")
        self.assertEqual(tail["totals"]["clipped_px"], sum(zones_tests.clipped_default(z) for z in range(ZONES)))
        self.assertEqual(tail["totals"]["luma_q1023_sum"], 16 * 66_205_375)
        self.assertEqual(tail["aggregates"], {})
        self.assertIsNone(tail["warp"])
        self.assertAlmostEqual(tail["fractions"]["clipped_px"], 120_000 / PIXELS)


class WarpZonesTests(WarpSummaryTestCase):
    def test_zone_table_shows_the_minimum_over_zones_not_a_sum(self) -> None:
        index = 40
        journal = self.write(stab_builder_with_warp())
        code, out, _ = base.run_tool(["zones", str(journal), "--stage", "video_warp", "--field", "edge_margin_q4_min", "--seq", str(base.FIRST_SEQ + index), "--json"])
        self.assertEqual(code, 0)
        result = json.loads(out)
        self.assertEqual([zone["raw"] for zone in result["zones"]], warp_zones(index)["edge_margin_q4_min"])
        self.assertTrue(all(zone["value"] is None for zone in result["zones"]), "у минимума нет доли и среднего")
        code, text, _ = base.run_tool(["zones", str(journal), "--stage", "video_warp", "--field", "edge_margin_q4_min", "--seq", str(base.FIRST_SEQ + index)])
        self.assertIn(f"Наименьшее по зонам: {37 + index}", text)
        self.assertNotIn("Сумма по кадру", text)

    def test_max_field_table_label(self) -> None:
        journal = self.write(stab_builder_with_warp())
        _, text, _ = base.run_tool(["zones", str(journal), "--stage", "video_warp", "--field", "still_shift_q4_max", "--seq", str(base.FIRST_SEQ + 3)])
        self.assertIn(f"Наибольшее по зонам: {93}", text)

    def test_series_takes_min_of_mins_max_of_maxes_and_sum_of_sums_per_second(self) -> None:
        journal = self.write(stab_builder_with_warp())

        def series(field: str) -> dict[int, dict]:
            code, out, _ = base.run_tool(["zones", str(journal), "--stage", "video_warp", "--field", field, "--series", "--json"])
            self.assertEqual(code, 0)
            return {row["second"]: row for row in json.loads(out)["seconds"]}

        first_second = [i for i in range(FRAMES) if base.file_pts_us(i) < 1_000_000]
        margin = series("edge_margin_q4_min")
        self.assertEqual(margin[0]["total"], 37 + min(first_second))  # наименьшее по кадрам секунды
        self.assertEqual(series("still_shift_q4_max")[0]["total"], 90 + max(first_second))  # наибольшее по кадрам секунды
        self.assertEqual(series("edge_px")[0]["total"], sum(warp_zones(0)["edge_px"]) * len(first_second))  # сумма, как раньше
        self.assertIsNone(margin[0]["value"])
        _, text, _ = base.run_tool(["zones", str(journal), "--stage", "video_warp", "--field", "edge_margin_q4_min", "--series"])
        self.assertIn(f"наименьшее={37 + min(first_second)}", text)


class FallbackGridAndCountersTests(base.JournalTestCase):
    def anomalies_json(self, builder: base.JournalBuilder) -> dict:
        journal = self.write(builder)
        code, out, _ = base.run_tool(["anomalies", str(journal), "--limit", "0", "--json"])
        self.assertEqual(code, 0)
        return json.loads(out)

    def test_a_fallback_grid_series_is_found_at_its_first_frame_with_its_length(self) -> None:
        builder = stab.StabJournalBuilder(60)
        for index in (20, 21, 22):
            builder.outputs[index]["grid_source"] = "fallback_identity"
        builder.outputs[40]["grid_source"] = "unsolved"  # не запасная сетка: не находка
        found = [(a["kind"], a["seq"], a["text"]) for a in self.anomalies_json(builder)["anomalies"]]
        self.assertEqual([(k, s) for k, s, _ in found], [("stab_fallback_grid", base.FIRST_SEQ + 20)])
        self.assertIn("3 кадров подряд", found[0][2])

    def test_report_counts_grid_boundary_flag_separately_from_clamped(self) -> None:
        builder = stab.StabJournalBuilder(60)
        for index in (10, 11):
            builder.outputs[index]["clamped"] = True
        builder.outputs[12]["grid_boundary_flag"] = True  # предел горизонта: флаг сетки есть, упора поправки нет
        builder.outputs[13].update(grid_boundary_flag=True, clamped=True)
        builder.outputs[14]["grid_source"] = "fallback_identity"
        journal = self.write(builder)
        code, out, _ = base.run_tool(["stab", str(journal), "--json"])
        self.assertEqual(code, 0)
        total = json.loads(out)["total"]
        self.assertEqual((total["clamped_frames"], total["grid_boundary_frames"], total["fallback_grid_frames"]), (3, 2, 1))

    def test_summary_counters_for_the_old_diagnostics_are_per_recording_window_and_whole_journal(self) -> None:
        builder = stab.StabJournalBuilder(80)
        window_from, window_to = builder.sensor_ns(20), builder.sensor_ns(50)
        builder.records.append({"k": "action", "t": window_from, "action": "record_start", "boundary_ns": window_from})
        builder.records.append({"k": "action", "t": window_to, "action": "record_stop", "boundary_ns": window_to})
        for index in (3, 4, 25, 26, 27, 60):  # кадры 3, 4 и 60 вне окна по метке t выхода
            builder.outputs[index]["grid_boundary_flag"] = True
        builder.outputs[26]["horizon"]["at_limit"] = True
        builder.outputs[5]["horizon"]["at_limit"] = True
        for t_offset, cause in ((-5, "gyro_gap"), (+1, "gyro_gap"), (+2, "no_geometry"), (+300, "gyro_no_samples")):
            builder.records.append({"k": "event", "t": window_from + 1_000_000 * t_offset * 4, "event": "stabilization_degraded", "cause": cause})
        journal = self.write(builder)
        code, out, _ = base.run_tool(["summary", str(journal), "--json"])
        self.assertEqual(code, 0)
        counters = json.loads(out)["stabilization"]["legacy_counters"]
        in_window = [i for i, o in builder.outputs.items() if window_from <= o["t"] <= window_to]
        self.assertEqual(counters["recording_window"]["output_frames"], len(in_window))
        self.assertEqual(counters["recording_window"]["grid_boundary_flag_frames"], len([i for i in in_window if i in (25, 26, 27)]))
        self.assertEqual(counters["recording_window"]["horizon_at_limit_frames"], 1)
        self.assertEqual(counters["recording_window"]["degraded_events"], {"gyro_gap": 1, "no_geometry": 1})
        self.assertEqual(counters["whole_journal"]["output_frames"], 78)
        self.assertEqual(counters["whole_journal"]["grid_boundary_flag_frames"], 6)
        self.assertEqual(counters["whole_journal"]["horizon_at_limit_frames"], 2)
        self.assertEqual(counters["whole_journal"]["degraded_events"], {"gyro_gap": 2, "gyro_no_samples": 1, "no_geometry": 1})
        _, text, _ = base.run_tool(["summary", str(journal)])
        self.assertIn("за окно записи (record_start..record_stop)", text)
        self.assertIn("grid_boundary_flag 3", text)

    def test_without_a_record_start_the_window_counters_say_so(self) -> None:
        journal = self.write(stab.StabJournalBuilder(40))
        _, out, _ = base.run_tool(["summary", str(journal), "--json"])
        counters = json.loads(out)["stabilization"]["legacy_counters"]
        self.assertIsNone(counters["recording_window"])
        self.assertEqual(counters["whole_journal"]["output_frames"], 38)
        _, text, _ = base.run_tool(["summary", str(journal)])
        self.assertIn("окна записи в журнале нет", text)


if __name__ == "__main__":
    unittest.main()
