"""Тесты команд ``stab``, ``summary`` и ``at`` для слоя «Stabilization & Gyro»: результат, а не вызов.

Журнал строит ``StabJournalBuilder`` (известные числа на каждом кадре, см. его докстроку). Тест подкладывает отличие в
одну запись и проверяет то, что печатает инструмент: точные числа кадра/секунды, выбранный отрезок, связь «вход <->
выход» по ключу, а не по соседству в файле. Журнал БЕЗ слоя (сессии 01/02) читается всеми командами без падения.
"""

from __future__ import annotations

import json
import math
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import stab_journal_builder as stab  # noqa: E402
import test_flight_recorder as base  # noqa: E402
import test_flight_recorder_speed as speed  # noqa: E402

FRAMES = 170  # ~2,8 с при 60 к/с: секунды файла 0, 1 и 2
LAYER_OFF = "слой stabilization выключен"


class StabCommandTestCase(base.JournalTestCase):
    def run_json(self, builder: base.JournalBuilder, *arguments: str) -> tuple[int, dict]:
        journal = self.write(builder)
        code, out, _ = base.run_tool([*arguments[:1], str(journal), *arguments[1:], "--json"])
        return code, json.loads(out)


class RejectedInputTests(StabCommandTestCase):
    def rejected(self) -> stab.StabJournalBuilder:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.reject_input(10, "no_geometry")
        builder.reject_input(11, "bad_timing")
        return builder

    def test_summary_counts_rejected_frames_by_ingest_and_keeps_them_out_of_the_gyro_coverage(self) -> None:
        _, report = self.run_json(self.rejected(), "summary")
        section = report["stabilization"]
        self.assertEqual(section["ingest"], {"pushed": FRAMES - 2, "bad_timing": 1, "no_geometry": 1})
        self.assertEqual(section["push_coverage"], {"ok": FRAMES - 2}, "кадр без отчёта о подаче не «гироскоп молчал»")
        self.assertEqual(section["unreadable_records"], 0, "отсутствие `push` у раннего выхода — не порча записи")

    def test_per_frame_report_skips_rejected_frames_in_the_gyro_coverage(self) -> None:
        code, report = self.run_json(self.rejected(), "stab", "--per", "frame", "--seq-from", str(base.FIRST_SEQ + 8), "--seq-to", str(base.FIRST_SEQ + 14))
        self.assertEqual(code, 0)
        for row in report["rows"]:
            self.assertNotIn("None", row["push"]["coverage"], row)

    def test_at_says_the_frame_was_not_given_to_the_stabilizer(self) -> None:
        builder = self.rejected()
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(10) / 1e6:.6f}"])
        self.assertEqual(code, 0)
        self.assertIn("ingest=no_geometry", out)
        self.assertIn("стабилизатору не подан", out)
        self.assertNotIn("coverage=None", out)


class StabPerFrameTests(StabCommandTestCase):
    def test_per_frame_rows_carry_the_known_numbers_of_each_frame(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[10]["correction"] = [0.02, -0.04, 0.006]
        builder.outputs[10]["clamped"] = True
        builder.outputs[10]["edge_margin_px"] = -3.5
        code, report = self.run_json(builder, "stab", "--per", "frame", "--seq-from", str(base.FIRST_SEQ + 9), "--seq-to", str(base.FIRST_SEQ + 11))
        self.assertEqual(code, 0)
        rows = {row["seq_first"]: row for row in report["rows"]}
        self.assertEqual(sorted(rows), [base.FIRST_SEQ + 9, base.FIRST_SEQ + 10, base.FIRST_SEQ + 11])
        row = rows[base.FIRST_SEQ + 10]
        self.assertEqual(row["frames"], 1)
        self.assertAlmostEqual(row["correction_deg"]["x"]["max"], math.degrees(0.02))
        self.assertAlmostEqual(row["correction_deg"]["y"]["max"], math.degrees(0.04))  # модуль: знак у поправки отброшен
        self.assertAlmostEqual(row["correction_deg"]["z"]["mean"], math.degrees(0.006))
        self.assertEqual((row["clamped_frames"], row["edge_margin_px_min"]), (1, -3.5))
        self.assertAlmostEqual(row["auto_zoom"]["mean"], 1.05)
        self.assertAlmostEqual(row["crop_scale"]["max"], 1.2)
        self.assertAlmostEqual(row["horizon"]["applied_roll_deg_max_abs"], math.degrees(0.05))
        self.assertAlmostEqual(row["smoothed_speed_deg_s"]["mean"], math.degrees(0.4))
        self.assertEqual(row["look_ahead"]["future_frames_min"], stab.LOOK_AHEAD)
        neighbour = rows[base.FIRST_SEQ + 9]
        self.assertEqual((neighbour["clamped_frames"], neighbour["edge_margin_px_min"]), (0, 14.5))

    def test_camera_speed_is_taken_from_the_input_of_the_same_frame_id_not_from_file_neighbours(self) -> None:
        """Выход кадра ``i`` стоит в файле рядом со входом кадра ``i + LOOK_AHEAD``: скорость обязана быть от входа ``i``."""
        builder = stab.StabJournalBuilder(FRAMES)
        _, report = self.run_json(builder, "stab", "--per", "frame", "--seq-from", str(base.FIRST_SEQ + 20), "--seq-to", str(base.FIRST_SEQ + 24))
        for row in report["rows"]:
            index = row["seq_first"] - base.FIRST_SEQ
            self.assertAlmostEqual(row["camera_speed_deg_s"]["mean"], math.degrees(stab.camera_speed_rad_s(index)), places=6, msg=f"кадр {index}")

    def test_selection_by_file_time_takes_exactly_the_frames_whose_packet_is_in_the_range(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        code, report = self.run_json(builder, "stab", "--per", "frame", "--from", "1.0", "--to", "1.5")
        self.assertEqual(code, 0)
        expected = [i for i in range(FRAMES - stab.LOOK_AHEAD) if 1_000_000 <= base.file_pts_us(i) <= 1_500_000]
        self.assertEqual([row["seq_first"] - base.FIRST_SEQ for row in report["rows"]], expected)
        self.assertTrue(all(1.0 <= row["file_from_s"] <= 1.5 for row in report["rows"]))

    def test_a_frame_with_null_numbers_is_counted_not_crashed_on(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[5]["correction"] = [None, 0.5, None]
        builder.outputs[5]["auto_zoom"] = None
        code, report = self.run_json(builder, "stab", "--per", "frame", "--seq-from", str(base.FIRST_SEQ + 5), "--seq-to", str(base.FIRST_SEQ + 5))
        self.assertEqual(code, 0)
        row = report["rows"][0]
        self.assertEqual(row["non_finite_frames"], 1)
        self.assertIsNone(row["auto_zoom"])
        self.assertIsNone(row["correction_deg"]["x"])


class StabPerSecondTests(StabCommandTestCase):
    def test_second_rows_have_known_means_maxima_and_counts(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in range(10, 16):  # шесть кадров упора в первой секунде файла
            builder.outputs[index]["clamped"] = True
        builder.outputs[12]["edge_margin_px"] = -3.0
        builder.outputs[70]["auto_zoom"] = 1.25  # вторая секунда
        code, report = self.run_json(builder, "stab")
        self.assertEqual(code, 0)
        self.assertEqual(report["per"], "second")
        rows = {row["label"]: row for row in report["rows"]}
        self.assertEqual(sorted(rows), ["файл 0 с", "файл 1 с", "файл 2 с"])
        first, second = rows["файл 0 с"], rows["файл 1 с"]
        self.assertEqual(first["frames"], 60)
        self.assertEqual((first["clamped_frames"], first["edge_margin_px_min"]), (6, -3.0))
        self.assertAlmostEqual(first["clamped_share"], 0.1)
        self.assertEqual(second["clamped_frames"], 0)
        self.assertAlmostEqual(second["auto_zoom"]["max"], 1.25)
        self.assertAlmostEqual(second["auto_zoom"]["mean"], (59 * 1.05 + 1.25) / 60)
        self.assertEqual(rows["файл 2 с"]["frames"], FRAMES - stab.LOOK_AHEAD - 120)
        self.assertEqual(report["total"]["frames"], FRAMES - stab.LOOK_AHEAD)
        # Скорость камеры за первую секунду: средняя и наибольшая из известных 0,1 x (i + 1) рад/с.
        speeds = [math.degrees(stab.camera_speed_rad_s(i)) for i in range(60)]
        self.assertAlmostEqual(first["camera_speed_deg_s"]["mean"], sum(speeds) / 60, places=6)
        self.assertAlmostEqual(first["camera_speed_deg_s"]["max"], speeds[-1], places=6)

    def test_gyro_rate_and_largest_gap_come_from_the_raw_samples(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        gap_start = base.BOOT_BASE_NS + 1_200_000_000  # во второй секунде файла
        builder.cut_gyro(gap_start, gap_start + 3 * stab.GYRO_STEP_NS + 1)  # убраны три отсчёта: промежуток 4 x 2,5 = 10 мс
        _, report = self.run_json(builder, "stab")
        rows = {row["label"]: row for row in report["rows"]}
        self.assertAlmostEqual(rows["файл 0 с"]["gyro"]["max_gap_ms"], 2.5)
        self.assertAlmostEqual(rows["файл 0 с"]["gyro"]["rate_hz"], 400.0, places=1)
        self.assertAlmostEqual(rows["файл 1 с"]["gyro"]["max_gap_ms"], 10.0)

    def test_report_names_the_instance_config_and_modes(self) -> None:
        code, report = self.run_json(stab.StabJournalBuilder(FRAMES), "stab")
        self.assertEqual(code, 0)
        self.assertEqual(report["modes"], ["standard"])
        config = report["configs"][0]
        self.assertEqual((config["instance"], config["mode"], config["look_ahead_frames"]), (1, "standard", stab.LOOK_AHEAD))
        self.assertAlmostEqual(config["latency_budget_ms"], 66.0)
        self.assertEqual(config["spec"]["max_gyro_gap"], {"secs": 0, "nanos": stab.GAP_LIMIT_NS})

    def test_text_output_shows_degrees_and_the_segment(self) -> None:
        journal = self.write(stab.StabJournalBuilder(FRAMES))
        code, out, _ = base.run_tool(["stab", str(journal), "--from", "0", "--to", "0.5"])
        self.assertEqual(code, 0)
        self.assertIn("поправка ср/макс°", out)
        self.assertIn(f"x={math.degrees(0.01):.2f}", out)  # поправка 0,01 рад = 0,57° в градусах, не в радианах


class StabSelectionAndErrorsTests(StabCommandTestCase):
    def test_empty_selection_is_a_problem_with_exit_one(self) -> None:
        code, report = self.run_json(stab.StabJournalBuilder(FRAMES), "stab", "--seq-from", "5000", "--seq-to", "6000")
        self.assertEqual(code, 1)
        self.assertEqual(report["frames"], 0)
        self.assertTrue(any("нет выходных кадров" in problem for problem in report["problems"]))

    def test_file_and_seq_selection_together_is_a_usage_error(self) -> None:
        journal = self.write(stab.StabJournalBuilder(FRAMES))
        code, _, _ = base.run_tool(["stab", str(journal), "--from", "0", "--seq-to", "5"])
        self.assertEqual(code, 64)

    def test_lane_losses_are_a_warning_on_the_numbers(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.records.append({"k": "event", "t": base.BOOT_BASE_NS + 900_000_000, "event": "journal_records_lost", "count": 7, "lane": "stabilization"})
        _, report = self.run_json(builder, "stab")
        self.assertEqual(report["lane_records_lost"], 7)
        self.assertTrue(any("потеряла 7 записей" in warning for warning in report["warnings"]))

    def test_journal_without_the_layer_says_so_and_does_not_crash(self) -> None:
        journal = self.write(base.JournalBuilder(30))  # журнал сессии 01: слоя нет
        code, out, err = base.run_tool(["stab", str(journal)])
        self.assertEqual(code, 1)
        self.assertIn(LAYER_OFF, out)
        self.assertEqual(err, "")
        code, out, _ = base.run_tool(["stab", str(journal), "--per", "frame", "--json"])
        self.assertEqual(code, 1)
        self.assertFalse(json.loads(out)["layer_enabled"])


class StabSummaryAtTests(StabCommandTestCase):
    def test_summary_counts_the_layer_records_exactly(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in (20, 21, 22):
            builder.outputs[index].update(outcome="degraded", reason="gap")
        builder.outputs[30]["clamped"] = True
        builder.outputs[31]["horizon"]["at_limit"] = True
        builder.records.append({"k": "event", "t": base.BOOT_BASE_NS + 700_000_000, "event": "stabilization_degraded", "seq": base.FIRST_SEQ + 20, "sensor_ns": builder.sensor_ns(20), "cause": "gyro_gap"})
        code, report = self.run_json(builder, "summary")
        self.assertEqual(code, 0)
        section = report["stabilization"]
        self.assertTrue(section["layer_enabled"])
        self.assertEqual(section["counts"]["stab_input"], FRAMES)
        self.assertEqual(section["counts"]["stab_frame"], FRAMES - stab.LOOK_AHEAD)
        self.assertEqual(section["counts"]["stab_config"], 1)
        self.assertEqual(section["counts"]["gyro_samples"], len(builder.gyro_records))
        self.assertEqual(section["gyro_samples_total"], len(builder.gyro_times))
        self.assertEqual(section["outcomes"], {"ready": FRAMES - stab.LOOK_AHEAD - 3, "degraded": 3})
        self.assertEqual(section["degraded_reasons"], {"gap": 3})
        self.assertEqual(section["degraded_events"], {"gyro_gap": 1})
        self.assertEqual((section["clamped_frames"], section["horizon_at_limit_frames"]), (1, 1))
        self.assertEqual(section["instances"], [1])
        self.assertEqual(section["modes"], {"standard": FRAMES - stab.LOOK_AHEAD})
        self.assertEqual(report["unknown_kinds"], {})  # виды слоя инструменту известны

    def test_summary_text_reports_layer_off_for_a_journal_without_it(self) -> None:
        journal = self.write(base.JournalBuilder(30))
        code, out, _ = base.run_tool(["summary", str(journal)])
        self.assertEqual(code, 0)
        self.assertIn("Слой Stabilization & Gyro: выключен", out)

    def test_at_shows_output_input_and_the_raw_gyro_window_of_the_frame(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        index = 30
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(index) / 1e6:.6f}", "--json"])
        self.assertEqual(code, 0)
        section = json.loads(out)["records"]["stabilization"]
        self.assertTrue(section["layer_enabled"])
        self.assertEqual(len(section["outputs"]), 1)
        entry = section["outputs"][0]
        self.assertEqual(entry["frame"]["seq"], base.FIRST_SEQ + index)
        self.assertAlmostEqual(entry["correction_deg"][0], math.degrees(0.01))
        entered = entry["input"]
        self.assertEqual(entered["record"]["seq"], base.FIRST_SEQ + index)
        # Подача кадра стоит в файле на LOOK_AHEAD кадров раньше выхода (+1 мс до записи выхода).
        expected_lead_ms = (builder.outputs[index]["t"] - builder.inputs[index]["t"]) / 1e6
        self.assertAlmostEqual(entered["input_lead_ms"], expected_lead_ms)
        self.assertGreater(entered["input_lead_ms"], stab.LOOK_AHEAD * 16.0)
        window_from, window_to = entered["gyro"]["window_ns"]
        expected_samples = [ts for ts in builder.gyro_times if window_from <= ts <= window_to]
        self.assertEqual(entered["gyro"]["samples_in_journal"], len(expected_samples))
        shown = [row["ts"] for row in entered["gyro"]["rows"]]
        self.assertEqual(shown, expected_samples[: len(shown)])
        self.assertEqual(len(shown), min(len(expected_samples), section["gyro_rows_limit"]))
        self.assertEqual(entered["gyro"]["hidden_rows"], max(0, len(expected_samples) - section["gyro_rows_limit"]))
        self.assertEqual(section["events"], [])

    def test_at_lists_the_degradation_event_of_the_frame_and_prints_text(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        index = 30
        builder.outputs[index].update(outcome="degraded", reason="gap", gap_from_ns=1, gap_to_ns=31_000_001)
        builder.records.append({"k": "event", "t": builder.sensor_ns(index) + 2_000_000, "event": "stabilization_degraded", "seq": base.FIRST_SEQ + index,
                                "sensor_ns": builder.sensor_ns(index), "cause": "gyro_gap"})
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(index) / 1e6:.6f}"])
        self.assertEqual(code, 0)
        self.assertIn("stab_frame: экземпляр 1 режим standard исход degraded, причина gap", out)
        self.assertIn("stabilization_degraded: причина gyro_gap", out)
        self.assertIn("stab_input: подан за", out)

    def test_at_on_a_journal_without_the_layer_prints_one_honest_line(self) -> None:
        journal = self.write(base.JournalBuilder(30))
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(5) / 1e6:.6f}"])
        self.assertEqual(code, 0)
        self.assertIn(f"Stabilization & Gyro: слой stabilization выключен", out)


class OlderJournalTests(StabCommandTestCase):
    """Журнал сессии 02 (слой speed_encoder, слоя stabilization нет) читается всеми новыми командами без падения."""

    def test_every_command_reads_a_session_02_journal(self) -> None:
        builder = speed.SpeedJournalBuilder(30)
        journal = self.write(builder)
        for arguments, expected_code in ((["summary"], 0), (["anomalies"], 0), (["stab"], 1), (["stab", "--per", "frame"], 1),
                                         (["at", "--file-time", f"{base.file_pts_us(5) / 1e6:.6f}"], 0)):
            code, out, err = base.run_tool([arguments[0], str(journal), *arguments[1:]])
            self.assertEqual((code, err), (expected_code, ""), arguments)
            self.assertNotIn("Traceback", out)
        _, out, _ = base.run_tool(["summary", str(journal), "--json"])
        self.assertFalse(json.loads(out)["stabilization"]["layer_enabled"])
        _, out, _ = base.run_tool(["anomalies", str(journal), "--json"])
        self.assertEqual(json.loads(out)["total"], 0)


if __name__ == "__main__":
    unittest.main()
