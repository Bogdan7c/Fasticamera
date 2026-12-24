"""Тесты команды ``table``: значения по известному журналу, номер кадра материала, судьба кадра, итоги и отказы.

Ожидаемые числа (выдержки, средние, p95) записаны руками или посчитаны из констант построителя журнала, а не кодом инструмента.
"""

from __future__ import annotations

import csv
import json
import math
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import stab_journal_builder as stab  # noqa: E402
import test_flight_recorder as base  # noqa: E402
from denoise_journal_builder import DenoiseJournalBuilder  # noqa: E402
from three_a_journal_builder import ThreeAJournalBuilder  # noqa: E402

PERIOD_S = base.FRAME_PERIOD_NS / 1e9


def graded_builder(frame_count: int = 5) -> base.JournalBuilder:
    """Кадр ``i``: выдержка ``8 + i`` мс, ISO ``100 + 10 * i`` (числа, по которым итоги проверяются руками)."""
    builder = base.JournalBuilder(frame_count)
    for index in range(frame_count):
        camera = builder.one("camera_frame", index)
        camera["exposure_ns"], camera["iso"] = (8 + index) * 1_000_000, 100 + 10 * index
    return builder


class TableTestCase(base.JournalTestCase):
    def table(self, path: Path, *extra: str) -> dict:
        output = self.directory / "table.json"
        code, text, errors = base.run_tool(["table", str(path), "--json", str(output), *extra])
        self.assertEqual(code, 0, errors + text)
        return json.loads(output.read_text(encoding="utf-8"))

    def failed(self, path: Path, *extra: str) -> tuple[int, str]:
        code, _, errors = base.run_tool(["table", str(path), *extra])
        return code, errors


class ValueTests(TableTestCase):
    def test_rows_carry_the_journal_values_and_totals_are_right(self) -> None:
        report = self.table(self.write(graded_builder()), "--columns", "row,camera,cpu_ms,gpu_ms")

        rows = report["rows"]
        self.assertEqual([row["seq"] for row in rows], [100, 101, 102, 103, 104])
        self.assertEqual([row["exposure_ms"] for row in rows], [8.0, 9.0, 10.0, 11.0, 12.0])
        self.assertEqual([row["iso"] for row in rows], [100, 110, 120, 130, 140])
        self.assertAlmostEqual(rows[3]["time_s"], 3 * PERIOD_S)
        self.assertAlmostEqual(rows[2]["file_pts_s"], 0.033333)
        self.assertAlmostEqual(rows[2]["encoder_pts_s"], 2 * PERIOD_S)
        self.assertEqual({row["fate"] for row in rows}, {"записан"})
        self.assertEqual((rows[0]["cpu_ms"], rows[0]["gpu_ms"]), (2.0, 6.0))
        exposure = report["totals"]["exposure_ms"]
        self.assertEqual((exposure["count"], exposure["missing"], exposure["min"], exposure["max"]), (5, 0, 8.0, 12.0))
        self.assertEqual((exposure["mean"], exposure["median"]), (10.0, 10.0))
        self.assertAlmostEqual(exposure["p95"], 11.8)  # ранг 0.95 * 4 = 3.8 между 11 и 12
        self.assertEqual(report["totals"]["fate"]["values"], {"записан": 5})
        self.assertNotIn("seq", report["totals"])

    def test_range_by_seq_and_by_time_limits_rows_and_totals(self) -> None:
        path = self.write(graded_builder())

        by_seq = self.table(path, "--seq", "101..102")
        by_time = self.table(path, "--time", f"{3 * PERIOD_S - 0.001}..1")

        self.assertEqual([row["seq"] for row in by_seq["rows"]], [101, 102])
        self.assertEqual(by_seq["totals"]["exposure_ms"]["mean"], 9.5)
        self.assertEqual([row["seq"] for row in by_time["rows"]], [103, 104])

    def test_missing_value_is_empty_not_zero_and_counted(self) -> None:
        builder = graded_builder()
        del builder.one("camera_frame", 1)["iso"]
        output = self.directory / "table.csv"

        report = self.table(self.write(builder), "--csv", str(output))

        self.assertIsNone(report["rows"][1]["iso"])
        self.assertEqual((report["totals"]["iso"]["count"], report["totals"]["iso"]["missing"]), (4, 1))
        self.assertEqual(report["totals"]["iso"]["min"], 100)
        with output.open(encoding="utf-8", newline="") as stream:
            written = list(csv.DictReader(stream))
        self.assertEqual([row["iso"] for row in written], ["100", "", "120", "130", "140"])

    def test_screen_is_cut_by_limit_but_totals_cover_the_whole_range(self) -> None:
        code, text, errors = base.run_tool(["table", str(self.write(graded_builder())), "--columns", "iso", "--limit", "2"])

        self.assertEqual(code, 0, errors)
        self.assertIn("показано 2 из 5", text)
        self.assertNotIn("130  ", text.split("Итоги")[0])
        self.assertRegex(text, r"iso\s+ISO\s+5\s+0\s+120\s")


class SystemColumnTests(TableTestCase):
    def test_denoise_columns_show_the_reset_and_history(self) -> None:
        builder = DenoiseJournalBuilder(6)
        builder.cpu_restart(3, reason="requested")
        builder.without_frame_record.add(5)

        report = self.table(self.write(builder), "--columns", "denoise,zoom")

        rows = report["rows"]
        self.assertEqual([row["denoise_outcome"] for row in rows], ["folded", "folded", "folded", "restarted", "folded", None])
        self.assertEqual([row["denoise_frames_held"] for row in rows], [1, 2, 3, 0, 1, None])
        self.assertEqual(rows[3]["denoise_restart"], "requested")
        self.assertEqual(rows[0]["denoise_align"], "applied_image_fit")
        self.assertEqual(rows[0]["denoise_inlier_tiles"], 18)
        self.assertEqual(rows[0]["zoom_factor"], 1.0)
        self.assertEqual(report["totals"]["denoise_outcome"], {"count": 5, "missing": 1, "values": {"folded": 4, "restarted": 1}})

    def test_exposure_and_focus_values_come_from_their_records(self) -> None:
        builder = ThreeAJournalBuilder(6, layers=("exposure", "focus"))
        builder.metering(2, scene=-4.5, required=-8.0)
        builder.focus(1, focus_distance_diopters=2.5)

        report = self.table(self.write(builder), "--columns", "luminance_log2,need_log2,focus_diopters,white_mired")

        rows = report["rows"]
        self.assertEqual([row["luminance_log2"] for row in rows], [None, None, -4.5, None, None, None])
        self.assertEqual(rows[2]["need_log2"], -8.0)
        self.assertEqual(rows[1]["focus_diopters"], 2.5)
        self.assertIn("колонки white_mired пусты: слой white выключен", report["notes"])
        self.assertEqual((report["totals"]["white_mired"]["count"], report["totals"]["white_mired"]["missing"]), (0, 6))

    def test_stabilizer_values_are_degrees_of_the_recorded_radians(self) -> None:
        report = self.table(self.write(stab.StabJournalBuilder(8)), "--columns", "stab")

        row = report["rows"][4]
        self.assertAlmostEqual(row["stab_x_deg"], abs(math.degrees(stab.CORRECTION_RAD[0])))
        self.assertAlmostEqual(row["stab_roll_deg"], abs(math.degrees(stab.CORRECTION_RAD[2])))
        self.assertAlmostEqual(row["camera_speed_deg_s"], math.degrees(stab.camera_speed_rad_s(4)))

    def test_layer_on_without_records_is_named(self) -> None:
        builder = base.JournalBuilder(4)
        builder.header["layers"] = ["white"]

        report = self.table(self.write(builder), "--columns", "white_mired")

        self.assertIn("колонки white_mired пусты: в отрезке нет значений из white_frame", report["notes"])


class FateTests(TableTestCase):
    def test_every_kind_of_fate_is_named_with_its_reason(self) -> None:
        builder = base.JournalBuilder(8)
        builder.remove_packet(1)  # подача принята, пакета в файле нет
        for index, event, fields in (
            (2, "frame_lost", {"reason": "queue_overflow"}),
            (3, "frame_discarded", {"place": "somewhere", "cause": "path_closed"}),
        ):
            builder.records.append({"k": "event", "t": builder.sensor_ns(index) + 1, "event": event, "seq": base.FIRST_SEQ + index,
                                    "sensor_ns": builder.sensor_ns(index), **fields})
        for kind in ("encoder_submit", "video_step", "muxer_packet"):  # кадр 4: от него остался только пропуск
            if kind == "muxer_packet":
                builder.remove_packet(4)
            else:
                builder.remove(kind, 4)
        builder.records.append({"k": "event", "t": builder.sensor_ns(4) + 1, "event": "frame_skipped", "seq": base.FIRST_SEQ + 4, "reason": "burst"})
        builder.remove("encoder_submit", 5)  # кадр 5: шаг есть, кодеру не отдан
        builder.remove_packet(5)
        builder.remove("encoder_submit", 6)  # кадр 6: вообще ничего
        builder.remove("video_step", 6)
        builder.remove_packet(6)
        # Потерянный кадр, у которого нет camera_frame: строка всё равно есть.
        lost_sensor = builder.sensor_ns(7) + 1_000
        builder.records.append({"k": "event", "t": lost_sensor, "event": "frame_lost", "seq": 200, "sensor_ns": lost_sensor, "reason": "no_buffer"})

        report = self.table(self.write(builder), "--columns", "fate,fate_reason,exposure_ms")

        rows = {row["seq"]: row for row in report["rows"]}
        self.assertEqual(
            {seq: rows[seq]["fate"] for seq in sorted(rows)},
            {100: "записан", 101: "отдан кодеру", 102: "потерян", 103: "выброшен", 104: "пропущен", 105: "не записан",
             106: "без шага", 107: "записан", 200: "потерян"},
        )
        self.assertEqual(rows[102]["fate_reason"], "frame_lost:queue_overflow")
        self.assertEqual(rows[103]["fate_reason"], "somewhere: path_closed")
        self.assertEqual(rows[104]["fate_reason"], "burst")
        self.assertIn("route=isp", rows[105]["fate_reason"])
        self.assertIsNone(rows[200]["exposure_ms"])


class RunDirectoryTests(TableTestCase):
    """Папка прогона: материал из replay.jsonl, порядок записей по ``n``, суммы картинок."""

    def make_run(self) -> Path:
        builder = base.JournalBuilder(4)
        builder.header["schema"] = 3
        builder.header["layers"] = ["processing_zoom"]
        builder.records = [record for record in builder.records if record["k"] != "muxer_packet"]
        for ordinal, record in enumerate(sorted(builder.records, key=lambda item: item["t"])):
            record["n"] = ordinal + 1
        # Два плана зума одного кадра: верный — с большим n, а в файле стоит первым (порядок строк — не порядок записей).
        sensor = builder.sensor_ns(2)
        later = {"k": "zoom_plan", "t": sensor, "n": 1000, "sensor_ns": sensor, "zoom": 3.0, "kind": "sharp"}
        earlier = {"k": "zoom_plan", "t": sensor + 1, "n": 500, "sensor_ns": sensor, "zoom": 2.0, "kind": "wide"}
        builder.records += [later, earlier]
        run = self.directory / "run"
        run.mkdir()
        builder.write(run / "run.journal.jsonl")
        # Кадр 0 подан дважды (стоп-кадр до прогона и сам прогон), кадр материала 2 — четвёртый кадр камеры.
        frames = [
            {"kind": "frame", "role": "primary", "scene": "s", "scene_stream": "main", "lap": 1, "index": index,
             "pc_ns": builder.sensor_ns(number), "outcome": "delivered"}
            for number, index in enumerate((0, 0, 1, 2))
        ]
        secondary = dict(frames[0], role="secondary", index=77)
        (run / "replay.jsonl").write_text("\n".join(json.dumps(line) for line in [*frames, secondary]) + "\n", encoding="utf-8")
        sums = [{"pts_ns": index * base.FRAME_PERIOD_NS, "sum": 1000 + index} for index in range(4)]
        (run / "video-sums.jsonl").write_text("\n".join(json.dumps(line) for line in sums) + "\n", encoding="utf-8")
        (run / "summary.json").write_text(json.dumps({"stop_problems": []}), encoding="utf-8")
        return run

    def test_material_numbers_sums_and_ordinal_order(self) -> None:
        report = self.table(self.make_run(), "--columns", "frame,fate,picture_sum,zoom_factor,file_pts_s")

        rows = report["rows"]
        self.assertEqual([row["frame"] for row in rows], [0, 0, 1, 2])
        self.assertEqual([row["picture_sum"] for row in rows], [1000, 1001, 1002, 1003])
        self.assertEqual(rows[2]["zoom_factor"], 3.0)  # запись с большим n — последняя, хотя в файле она раньше
        self.assertEqual({row["fate"] for row in rows}, {"отдан кодеру"})
        self.assertEqual({row["file_pts_s"] for row in rows}, {None})
        self.assertTrue(any("повторных подач одного кадра материала: 1" in note for note in report["notes"]), report["notes"])
        self.assertTrue(any("нет пакетов файла" in note for note in report["notes"]), report["notes"])

    def test_frames_selects_by_material_number(self) -> None:
        report = self.table(self.make_run(), "--frames", "1..2")

        self.assertEqual([(row["seq"], row["frame"]) for row in report["rows"]], [(102, 1), (103, 2)])

    def test_directory_without_a_journal_is_refused(self) -> None:
        code, errors = self.failed(self.directory)

        self.assertEqual(code, 2, errors)
        self.assertIn("run.journal.jsonl", errors)


class RefusalTests(TableTestCase):
    def test_unknown_column_is_a_usage_error(self) -> None:
        code, errors = self.failed(self.write(graded_builder()), "--columns", "iso,nope")

        self.assertEqual(code, 64)
        self.assertIn("nope", errors)

    def test_empty_range_is_an_error_not_an_empty_table(self) -> None:
        output = self.directory / "table.csv"

        code, errors = self.failed(self.write(graded_builder()), "--seq", "500..600", "--csv", str(output))

        self.assertEqual(code, 1, errors)
        self.assertFalse(output.exists())

    def test_frames_need_a_run_directory_and_ranges_must_be_ordered(self) -> None:
        path = self.write(graded_builder())

        self.assertEqual(self.failed(path, "--frames", "0..1")[0], 1)
        self.assertEqual(self.failed(path, "--seq", "5..1")[0], 64)
        self.assertEqual(self.failed(path, "--time", "1")[0], 64)

    def test_unsupported_schema_is_refused(self) -> None:
        builder = graded_builder()
        builder.header["schema"] = 9

        self.assertEqual(self.failed(self.write(builder))[0], 3)

    def test_prehistory_frames_are_left_out_and_said_so(self) -> None:
        builder = graded_builder()
        builder.header["started_ns"] = builder.one("camera_frame", 2)["t"]

        report = self.table(self.write(builder))

        self.assertEqual([row["seq"] for row in report["rows"]], [102, 103, 104])
        self.assertTrue(any("предыстории (до начала записи): 2" in note for note in report["notes"]), report["notes"])

    def test_list_columns_needs_no_journal(self) -> None:
        code, text, errors = base.run_tool(["table", "--list-columns"])

        self.assertEqual(code, 0, errors)
        self.assertRegex(text, r"exposure_ms\s+camera\s+мс")


if __name__ == "__main__":
    unittest.main()
