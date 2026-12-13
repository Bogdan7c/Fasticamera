"""Тесты ``stab-export`` и ``stab-replay``: вырезка берёт ровно нужное окно и ВСЕ отсчёты внутри; обёртка собирает команду.

Окно в тесте считается НЕЗАВИСИМО от кода инструмента (прямо из формулы документа: ``[начало - 0,6 с - охват look-ahead -
120 мс, конец + охват look-ahead + 40 мс]``), а вырезка читается теми же командами инструмента (``summary``, ``stab``).
"""

from __future__ import annotations

import argparse
import io
import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import flight_recorder_stab_replay as replay  # noqa: E402
import stab_journal_builder as stab  # noqa: E402
import test_flight_recorder as base  # noqa: E402

FRAMES = 150  # ~2,5 с: окно в середине записи не упирается в её края
FIRST, LAST = 70, 80  # кадры отрезка (индексы); выходы есть у кадров 0 .. FRAMES - LOOK_AHEAD - 1
WARMUP_NS = 800_000_000  # stab_export_warmup_s: как у повтора (0,6 с окна фильтра + 0,2 запас)
BEFORE_NS, AFTER_NS = 120_000_000, 40_000_000


def expected_window(builder: stab.StabJournalBuilder) -> tuple[int, int]:
    """Окно сенсора вырезки по формуле документа (охват look-ahead — как у выходных кадров builder)."""
    span = stab.LOOK_AHEAD_SPAN_NS
    return builder.sensor_ns(FIRST) - WARMUP_NS - span - BEFORE_NS, builder.sensor_ns(LAST) + span + AFTER_NS


class ExportTestCase(base.JournalTestCase):
    def export(self, builder: base.JournalBuilder, *arguments: str) -> tuple[int, dict, list[dict], list[str]]:
        """Запускает ``stab-export --json``; возвращает код, отчёт, записи вырезки и её строки."""
        journal = self.write(builder)
        cut = self.directory / "cut.jsonl"
        code, out, _ = base.run_tool(["stab-export", str(journal), *arguments, "--out", str(cut), "--json"])
        lines = cut.read_text(encoding="utf-8").splitlines() if cut.exists() else []
        return code, json.loads(out), [json.loads(line) for line in lines], lines

    def by_seq(self, builder: base.JournalBuilder) -> tuple[int, dict, list[dict], list[str]]:
        return self.export(builder, "--seq-from", str(base.FIRST_SEQ + FIRST), "--seq-to", str(base.FIRST_SEQ + LAST))


class ExportWindowTests(ExportTestCase):
    def test_the_cut_holds_exactly_the_frames_and_all_gyro_samples_of_the_window(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        code, report, records, _ = self.by_seq(builder)
        self.assertEqual(code, 0)
        low, high = expected_window(builder)
        self.assertEqual(report["window"]["sensor_window_ns"], [low, high])
        inputs = [r for r in records if r["k"] == "stab_input"]
        outputs = [r for r in records if r["k"] == "stab_frame"]
        expected_inputs = [builder.inputs[i]["frame_id"] for i in range(FRAMES) if low <= builder.sensor_ns(i) <= high]
        last_input = max(i for i in range(FRAMES) if low <= builder.sensor_ns(i) <= high)
        # Выход кадра i рождается в вызове подачи кадра i + LOOK_AHEAD: после последней вошедшей подачи выходов нет.
        expected_outputs = [builder.outputs[i]["frame_id"] for i in builder.outputs if low <= builder.sensor_ns(i) <= high and i + stab.LOOK_AHEAD <= last_input]
        self.assertEqual([r["frame_id"] for r in inputs], expected_inputs)
        self.assertEqual([r["frame_id"] for r in outputs], expected_outputs)
        self.assertEqual(report["window"]["selected_frames"], LAST - FIRST + 1)
        # Каждый отсчёт гироскопа в окне присутствует (пачки берутся целыми, значит могут быть и лишние на краях).
        shipped = sorted(ts for r in records if r["k"] == "gyro_samples" for ts in r["ts"])
        gyro_low, gyro_high = report["window"]["gyro_window_ns"]
        needed = [ts for ts in builder.gyro_times if gyro_low <= ts <= gyro_high]
        self.assertTrue(set(needed) <= set(shipped))
        self.assertEqual(len(shipped), len(set(shipped)), "ни один отсчёт не продублирован")
        self.assertEqual(report["gyro"]["samples_in_window"], len(needed))
        self.assertEqual(report["gyro"]["samples_outside_window"], len(shipped) - len(needed))

    def test_nothing_outside_the_window_is_in_the_cut(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        _, report, records, _ = self.by_seq(builder)
        low, high = expected_window(builder)
        for record in records:
            if record["k"] in ("stab_input", "stab_frame"):
                self.assertTrue(low <= record["sensor_ns"] <= high, record)
            if record["k"] == "gyro_samples":  # пачка без единого отсчёта окна в вырезку не попадает
                gyro_low, gyro_high = report["window"]["gyro_window_ns"]
                self.assertTrue(any(gyro_low <= ts <= gyro_high for ts in record["ts"]))
        total_gyro_records = len(builder.gyro_records)
        cut_gyro_records = sum(1 for r in records if r["k"] == "gyro_samples")
        self.assertLess(cut_gyro_records, total_gyro_records)
        self.assertEqual(report["counts"]["stab_input"], len([r for r in records if r["k"] == "stab_input"]))

    def test_outputs_born_after_the_last_included_input_are_cut_off_and_listed(self) -> None:
        """Граница вырезки — граница вызова: выход кадра X рождается в вызове подачи X + глубина look-ahead."""
        builder = stab.StabJournalBuilder(FRAMES)
        _, report, records, _ = self.by_seq(builder)
        low, high = expected_window(builder)
        last_input = max(i for i in range(FRAMES) if low <= builder.sensor_ns(i) <= high)
        out_ids = [r["frame_id"] for r in records if r["k"] == "stab_frame"]
        in_ids = [r["frame_id"] for r in records if r["k"] == "stab_input"]
        self.assertEqual(in_ids[-1], builder.frame_id(last_input))
        # Последний выход — рождённый в вызове ПОСЛЕДНЕЙ вошедшей подачи: он остаётся; следующий (родился бы в подаче вне вырезки) — нет.
        self.assertEqual(out_ids[-1], builder.frame_id(last_input - stab.LOOK_AHEAD))
        self.assertTrue(all(out_id + stab.LOOK_AHEAD <= in_ids[-1] for out_id in out_ids), "у каждого выхода в вырезке есть подача его вызова")
        in_window_outputs = [i for i in builder.outputs if low <= builder.sensor_ns(i) <= high]
        expected_dropped = [builder.frame_id(i) for i in in_window_outputs if i + stab.LOOK_AHEAD > last_input]
        self.assertEqual([d["frame_id"] for d in report["dropped_tail_outputs"]], expected_dropped)
        self.assertGreater(len(expected_dropped), 0)
        self.assertTrue(all(set(d) == {"instance", "frame_id", "seq", "sensor_ns"} for d in report["dropped_tail_outputs"]))

    def test_an_output_written_right_after_the_last_included_input_is_cut_off(self) -> None:
        """Выход следующего вызова, стоящий в файле вплотную за последней подачей вырезки, тоже за границей вызова."""
        builder = stab.StabJournalBuilder(FRAMES)
        low, high = expected_window(builder)
        last_input = max(i for i in range(FRAMES) if low <= builder.sensor_ns(i) <= high)
        born_next_call = last_input - stab.LOOK_AHEAD + 1
        builder.outputs[born_next_call]["t"] = builder.inputs[last_input]["t"] + 1
        _, report, records, _ = self.by_seq(builder)
        self.assertNotIn(builder.frame_id(born_next_call), [r["frame_id"] for r in records if r["k"] == "stab_frame"])
        self.assertIn(builder.frame_id(born_next_call), [d["frame_id"] for d in report["dropped_tail_outputs"]])

    def test_a_cut_that_reaches_the_end_of_the_instance_keeps_its_tail_and_the_flush(self) -> None:
        """У конца экземпляра новых подач нет: выходы и flush после последней подачи остаются, иначе повтор их не выдаст."""
        builder = stab.StabJournalBuilder(40)
        last = 39
        flush_t = builder.inputs[last]["t"] + 5_000_000
        builder.records.append({"k": "stab_control", "t": flush_t, "instance": 1, "op": "flush", "before_frame_id": builder.frame_id(last) + 1})
        for index in range(40 - stab.LOOK_AHEAD, 40):  # выходы хвоста рождены flush-ем уже после последней подачи
            builder.outputs[index] = builder._output(index, after_input=last)
            builder.outputs[index]["t"] = flush_t + 1_000 * (index - 40 + stab.LOOK_AHEAD + 1)
            builder.records.append(builder.outputs[index])
        _, report, records, _ = self.export(builder, "--seq-from", str(base.FIRST_SEQ + 30), "--seq-to", str(base.FIRST_SEQ + 39))
        self.assertEqual(report["dropped_tail_outputs"], [])
        self.assertEqual([r["frame_id"] for r in records if r["k"] == "stab_frame"][-2:], [builder.frame_id(38), builder.frame_id(39)])
        self.assertEqual([r["op"] for r in records if r["k"] == "stab_control"], ["flush"])

    def test_window_edges_are_inclusive_to_the_nanosecond(self) -> None:
        """Записи ровно на границах окна входят, на нс снаружи — нет (границы считает тест, не инструмент)."""
        builder = stab.StabJournalBuilder(FRAMES)
        low, high = expected_window(builder)
        for number, sensor_ns in enumerate((low - 1, low, high, high + 1)):
            builder.records.append({"k": "stab_grid", "t": builder.sensor_ns(60) + number, "instance": 1, "frame_id": 1000 + number, "seq": 5000 + number,
                                    "sensor_ns": sensor_ns, "cols": 1, "rows": 1, "uv": [0.0, 0.0]})
        _, _, records, _ = self.by_seq(builder)
        self.assertEqual(sorted(r["sensor_ns"] for r in records if r["k"] == "stab_grid"), [low, high])

    def test_lines_are_copied_verbatim_and_the_config_of_the_instance_comes_along(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        journal_lines = self.write(builder).read_text(encoding="utf-8").splitlines()
        _, _, records, lines = self.by_seq(builder)
        self.assertEqual(lines[0], journal_lines[0], "заголовок дословно")
        source = set(journal_lines)
        for text in lines[1:-1]:
            self.assertIn(text, source, "запись вырезки — дословная строка исходного журнала")
        self.assertEqual([r["k"] for r in records].count("stab_config"), 1)
        self.assertEqual(records[0]["k"], "header")
        self.assertEqual(records[-1]["k"], "footer")

    def test_the_cut_is_a_readable_journal_for_the_tool_itself(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        self.by_seq(builder)
        cut = self.directory / "cut.jsonl"
        code, out, _ = base.run_tool(["summary", str(cut), "--json"])
        self.assertEqual(code, 0)
        summary = json.loads(out)
        self.assertTrue(summary["complete"], "у вырезки есть итог")
        self.assertEqual(summary["unknown_kinds"], {})
        code, out, _ = base.run_tool(["stab", str(cut), "--per", "frame", "--json"])
        self.assertEqual(code, 0)
        report = json.loads(out)
        self.assertGreaterEqual(report["frames"], 1)
        self.assertTrue(report["layer_enabled"])

    def test_selection_by_file_time_cuts_around_the_same_frames(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        start = base.file_pts_us(FIRST) / 1e6
        end = base.file_pts_us(LAST) / 1e6
        code, report, records, _ = self.export(builder, "--from", f"{start:.6f}", "--to", f"{end:.6f}")
        self.assertEqual(code, 0)
        self.assertEqual(report["window"]["selected_frames"], LAST - FIRST + 1)
        self.assertEqual(report["window"]["selected_sensor_ns"], [builder.sensor_ns(FIRST), builder.sensor_ns(LAST)])

    def test_the_orientation_state_before_the_window_is_carried_onto_the_first_input_of_the_cut(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.records.append({"k": "stab_control", "t": builder.sensor_ns(3), "instance": 1, "op": "orientation_freeze", "orientation": "portrait90", "before_frame_id": builder.frame_id(3)})
        builder.records.append({"k": "stab_control", "t": builder.sensor_ns(5), "instance": 1, "op": "flush", "before_frame_id": builder.frame_id(5)})
        _, report, records, _ = self.by_seq(builder)
        controls = [r for r in records if r["k"] == "stab_control"]
        self.assertEqual([c["op"] for c in controls], ["orientation_freeze"], "смена ориентации до окна нужна повтору; чужой flush — нет")
        first_input = next(r for r in records if r["k"] == "stab_input")
        # Повтор применяет операцию перед подачей с этим frame_id; чужой frame_id сделал бы её «хвостовой» (после всех кадров).
        self.assertEqual(controls[0]["before_frame_id"], first_input["frame_id"])
        self.assertEqual(controls[0]["orientation"], "portrait90")
        self.assertEqual(report["carried_controls"], [{"instance": 1, "op": "orientation_freeze", "original_before_frame_id": builder.frame_id(3), "before_frame_id": first_input["frame_id"]}])

    def test_a_control_inside_the_window_is_copied_verbatim_and_not_moved(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        control = {"k": "stab_control", "t": builder.sensor_ns(75), "instance": 1, "op": "orientation_live", "orientation": "landscape0", "before_frame_id": builder.frame_id(75)}
        builder.records.append(control)
        _, report, records, _ = self.by_seq(builder)
        self.assertEqual([c for c in records if c["k"] == "stab_control"], [control])
        self.assertEqual(report["carried_controls"], [])

    def test_the_gyro_window_follows_push_windows_shifted_by_the_clock_offset(self) -> None:
        """Время гироскопа сдвинуто относительно сенсора (clock_offset): отсчёты берутся по окнам подачи, а не по окну сенсора."""
        builder = stab.StabJournalBuilder(FRAMES)
        shift_ns = 400_000_000
        for index in range(FRAMES):
            push = builder.inputs[index]["push"]
            push["window_from_ns"] += shift_ns
            push["window_to_ns"] += shift_ns
            builder.inputs[index]["gyro_hwm_ns"] += shift_ns - 15_000_000  # «высокая вода» отстаёт от конца окна подачи
        builder.gyro_times = list(range(base.BOOT_BASE_NS, builder.sensor_ns(FRAMES) + shift_ns + 50_000_000, stab.GYRO_STEP_NS))
        builder.rebuild_gyro()
        _, report, records, _ = self.by_seq(builder)
        low, high = expected_window(builder)
        windows = [(builder.inputs[i]["push"]["window_from_ns"], builder.inputs[i]["push"]["window_to_ns"]) for i in range(FRAMES) if low <= builder.sensor_ns(i) <= high]
        needed_to = max(window_to for _, window_to in windows)
        shipped = {ts for r in records if r["k"] == "gyro_samples" for ts in r["ts"]}
        self.assertGreater(needed_to, high, "окно подачи вышло за окно сенсора")
        self.assertTrue(all(ts in shipped for ts in builder.gyro_times if min(w for w, _ in windows) <= ts <= needed_to))
        self.assertGreaterEqual(report["window"]["gyro_window_ns"][1], needed_to)

    def test_every_gyro_sample_up_to_the_high_water_mark_of_each_input_is_in_the_cut(self) -> None:
        """Повтор отдаёт стабилизатору отсчёты до gyro_hwm_ns каждой подачи: «высокая вода» дальше окна подачи расширяет вырезку."""
        builder = stab.StabJournalBuilder(FRAMES)
        for index in range(FRAMES):
            builder.inputs[index]["gyro_hwm_ns"] = builder.inputs[index]["push"]["window_to_ns"] + 150_000_000
        _, report, records, _ = self.by_seq(builder)
        low, high = expected_window(builder)
        needed_to = max(builder.inputs[i]["gyro_hwm_ns"] for i in range(FRAMES) if low <= builder.sensor_ns(i) <= high)
        shipped = {ts for r in records if r["k"] == "gyro_samples" for ts in r["ts"]}
        self.assertTrue(all(ts in shipped for ts in builder.gyro_times if report["window"]["gyro_window_ns"][0] <= ts <= needed_to))
        self.assertGreaterEqual(report["window"]["gyro_window_ns"][1], needed_to)
        self.assertGreater(needed_to, high)

    def test_the_gyro_history_reaches_back_by_one_gap_tolerance_before_the_first_window(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        _, report, _, _ = self.by_seq(builder)
        low, _ = expected_window(builder)
        first_window_from = min(builder.inputs[i]["push"]["window_from_ns"] for i in range(FRAMES) if builder.sensor_ns(i) >= low)
        self.assertEqual(report["window"]["gyro_window_ns"][0], min(low, first_window_from) - 20_000_000)


class ExportRejectedInputTests(ExportTestCase):
    def test_a_rejected_frame_inside_the_window_is_copied_as_it_is_and_the_cut_stays_readable(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.reject_input(75, "no_geometry")
        code, _, records, _ = self.by_seq(builder)
        self.assertEqual(code, 0)
        rejected = [r for r in records if r["k"] == "stab_input" and r["ingest"] == "no_geometry"]
        self.assertEqual([r["frame_id"] for r in rejected], [builder.frame_id(75)])
        self.assertNotIn("push", rejected[0])
        self.assertNotIn("geometry", rejected[0])


class ExportLossAndProblemTests(ExportTestCase):
    def test_lane_losses_inside_the_cut_are_carried_and_flagged_and_nothing_is_invented(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.records.append({"k": "event", "t": builder.sensor_ns(75), "event": "journal_records_lost", "count": 5, "lane": "stabilization"})
        builder.records.append({"k": "event", "t": builder.sensor_ns(5), "event": "journal_records_lost", "count": 9, "lane": "stabilization"})  # далеко от окна
        builder.remove_record(builder.inputs[74])
        code, report, records, _ = self.by_seq(builder)
        self.assertEqual(code, 0)
        losses = [r for r in records if r["k"] == "event"]
        self.assertEqual([r["count"] for r in losses], [5])
        self.assertEqual(records[-1]["records_lost"], 5)
        self.assertEqual(report["frame_id_holes"], [{"instance": 1, "after_frame_id": builder.frame_id(73), "before_frame_id": builder.frame_id(75)}])
        self.assertEqual(len([r for r in records if r["k"] == "stab_input" and r["frame_id"] == builder.frame_id(74)]), 0, "потерянная запись не выдумана")
        self.assertTrue(any("потери полосы stabilization" in warning for warning in report["warnings"]))
        self.assertTrue(any("дыры в frame_id" in warning for warning in report["warnings"]))

    def test_journal_without_the_layer_says_so_and_writes_nothing(self) -> None:
        journal = self.write(base.JournalBuilder(40))
        cut = self.directory / "cut.jsonl"
        code, out, err = base.run_tool(["stab-export", str(journal), "--seq-from", "100", "--seq-to", "110", "--out", str(cut)])
        self.assertEqual(code, 1)
        self.assertIn("слой stabilization выключен", out)
        self.assertEqual(err, "")
        self.assertFalse(cut.exists())

    def test_no_segment_is_a_problem_and_writes_nothing(self) -> None:
        journal = self.write(stab.StabJournalBuilder(FRAMES))
        cut = self.directory / "cut.jsonl"
        code, out, _ = base.run_tool(["stab-export", str(journal), "--out", str(cut)])
        self.assertEqual(code, 1)
        self.assertIn("нужен отрезок", out)
        self.assertFalse(cut.exists())

    def test_empty_segment_and_overwriting_the_source_are_refused(self) -> None:
        journal = self.write(stab.StabJournalBuilder(FRAMES))
        before = journal.read_text(encoding="utf-8")
        code, out, _ = base.run_tool(["stab-export", str(journal), "--seq-from", "9000", "--seq-to", "9100", "--out", str(self.directory / "cut.jsonl")])
        self.assertEqual(code, 1)
        self.assertIn("нет выходных кадров", out)
        code, out, _ = base.run_tool(["stab-export", str(journal), "--seq-from", str(base.FIRST_SEQ), "--seq-to", str(base.FIRST_SEQ + 5), "--out", str(journal)])
        self.assertEqual(code, 1)
        self.assertEqual(journal.read_text(encoding="utf-8"), before, "исходный журнал не тронут")


class ReplayWrapperTests(base.JournalTestCase):
    """Обёртка ``stab-replay``: собранная команда и проброс кода выхода (настоящий cargo не запускается)."""

    def setUp(self) -> None:
        super().setUp()
        self.calls: list[tuple[list[str], Path]] = []
        self.repository = self.directory / "repo"
        (self.repository / "crates" / "stab-replay").mkdir(parents=True)
        (self.repository / "crates" / "stab-replay" / "Cargo.toml").write_text("[package]\nname = \"stab-replay\"\n", encoding="utf-8")

    def run_wrapper(self, journal: Path, *flags: str, exit_code: int = 0, repository: Path | None = None) -> tuple[int, str]:
        def runner(command, working_directory) -> int:
            self.calls.append((list(command), working_directory))
            return exit_code

        parser = argparse.ArgumentParser()
        replay.add_replay_arguments(parser)
        args = parser.parse_args([str(journal), *flags])
        err = io.StringIO()
        code = replay.run_stab_replay(args, err, runner, repository or self.repository)
        return code, err.getvalue()

    def test_the_command_passes_every_given_option_through_and_the_exit_code_comes_back(self) -> None:
        journal = self.write(stab.StabJournalBuilder(30))
        spec = self.directory / "spec.json"
        for exit_code in (0, 1, 2):
            self.calls.clear()
            code, err = self.run_wrapper(journal, "--instance", "3", "--json", "--tolerances", "exact", "--spec-override", str(spec), "--frames-out", "frames.jsonl",
                                         "--warm-up-ms", "500", "--no-memory-restore", exit_code=exit_code)
            self.assertEqual(code, exit_code, "код выхода crate-а возвращается как есть")
            self.assertEqual(err, "")
            (command, working_directory), = self.calls
            self.assertEqual(command[:6], ["cargo", "run", "--release", "-p", "stab-replay", "--"])
            self.assertEqual(command[6], str(journal.resolve()))
            self.assertEqual(command[7:], ["--instance", "3", "--json", "--tolerances", "exact", "--spec-override", str(spec.resolve()),
                                           "--frames-out", str(Path("frames.jsonl").resolve()), "--warm-up-ms", "500", "--no-memory-restore"])
            self.assertEqual(working_directory, self.repository)

    def test_a_tolerances_file_path_is_made_absolute_but_the_keywords_are_not(self) -> None:
        """cargo идёт из корня репозитория: относительный путь к файлу допусков туда не дойдёт, слова phone/exact — не пути."""
        journal = self.write(stab.StabJournalBuilder(30))
        self.run_wrapper(journal, "--tolerances", "my_tolerances.json")
        self.run_wrapper(journal, "--tolerances", "phone")
        self.assertEqual(self.calls[0][0][-1], str(Path("my_tolerances.json").resolve()))
        self.assertEqual(self.calls[1][0][-2:], ["--tolerances", "phone"])

    def test_options_not_given_are_not_passed(self) -> None:
        journal = self.write(stab.StabJournalBuilder(30))
        self.run_wrapper(journal)
        self.assertEqual(self.calls[0][0][6:], [str(journal.resolve())])

    def test_missing_crate_is_said_honestly_and_nothing_runs(self) -> None:
        journal = self.write(stab.StabJournalBuilder(30))
        empty_repository = self.directory / "empty"
        empty_repository.mkdir()
        code, err = self.run_wrapper(journal, repository=empty_repository)
        self.assertEqual(code, 2)
        self.assertIn("нет crate stab-replay", err)
        self.assertEqual(self.calls, [])

    def test_journal_without_the_layer_is_refused_before_cargo(self) -> None:
        journal = self.write(base.JournalBuilder(30))
        code, err = self.run_wrapper(journal)
        self.assertEqual(code, 2)
        self.assertIn("слой stabilization выключен", err)
        self.assertEqual(self.calls, [])

    def test_through_main_a_journal_without_the_layer_gives_exit_two_and_never_starts_a_process(self) -> None:
        journal = self.write(base.JournalBuilder(30))
        started: list[list[str]] = []
        out, err = io.StringIO(), io.StringIO()
        code = base.tool.main(["stab-replay", str(journal)], run_command=lambda command, directory: started.append(list(command)) or 0, out=out, err=err)
        self.assertEqual(code, 2)
        self.assertEqual(started, [])
        self.assertIn("слой stabilization выключен", err.getvalue())

    def test_through_main_the_runner_gets_the_command_and_its_code_is_returned(self) -> None:
        if not (replay.REPOSITORY_ROOT / replay.CRATE_MANIFEST).is_file():
            self.skipTest("crate stab-replay ещё нет в репозитории: проброс через main проверен тестами с подменой корня выше")
        journal = self.write(stab.StabJournalBuilder(30))
        started: list[list[str]] = []

        def runner(command, directory) -> int:
            started.append(list(command))
            return 1

        code = base.tool.main(["stab-replay", str(journal), "--instance", "2"], run_command=runner, out=io.StringIO(), err=io.StringIO())
        self.assertEqual(code, 1)
        self.assertEqual(started[0][-2:], ["--instance", "2"])

    def test_unreadable_journal_is_an_error_not_a_crash(self) -> None:
        code, err = self.run_wrapper(self.directory / "missing.jsonl")
        self.assertEqual(code, 2)
        self.assertIn("не читается", err)


if __name__ == "__main__":
    unittest.main()
