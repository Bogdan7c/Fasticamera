"""Тесты аномалий слоя «Stabilization & Gyro» (``anomalies``): каждая находится на ПРАВИЛЬНОМ кадре и только там.

Контрольный журнал без сбоев даёт пустой результат; сбой подкладывается в одну запись, и тест проверяет вид, ``seq``,
время в файле и число находок. Порог берётся из ``flight_recorder_thresholds.toml`` (свой файл порогов меняет итог).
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

FRAMES = 60
STAB_KINDS = (
    "stab_clamp_run", "stab_horizon_limit_run", "stab_degraded_run", "stab_gyro_gap", "stab_gyro_order", "stab_correction_jump",
    "stab_non_finite_output", "stab_lane_records_lost", "stab_input_without_output", "stab_output_without_input", "stab_key_mismatch",
)


def seq_of(index: int) -> int:
    return base.FIRST_SEQ + index


# Поворот телефона за кадр по сырым отсчётам построителя: |ω| = |(0,125; -0,5; 0,0625)| рад/с за период кадра.
QUIET_PHONE_DEG_PER_FRAME = math.degrees(math.hypot(0.125, -0.5, 0.0625) * base.FRAME_PERIOD_NS / 1e9)


def spin_gyro(builder: stab.StabJournalBuilder, from_ns: int, to_ns: int, *, x_rad_s: float) -> None:
    """Сырые отсчёты в ``[from_ns, to_ns]`` получают скорость ``x_rad_s`` по оси x: телефон на этих кадрах крутится."""
    for record in builder.gyro_records:
        record["x"] = [x_rad_s if from_ns <= ts <= to_ns else x for ts, x in zip(record["ts"], record["x"])]


class StabAnomalyTestCase(base.JournalTestCase):
    def found(self, builder: base.JournalBuilder, *extra: str) -> list[dict]:
        anomalies, _ = self.anomalies(builder, *extra)
        return anomalies

    def stab_found(self, builder: base.JournalBuilder, *extra: str) -> list[dict]:
        return [a for a in self.found(builder, *extra) if a["kind"] in STAB_KINDS]

    def thresholds_file(self, text: str) -> str:
        path = self.directory / "stab_thresholds.toml"
        path.write_text(text, encoding="utf-8")
        return str(path)

    def assert_single(self, builder: base.JournalBuilder, kind: str, seq: int, *extra: str) -> dict:
        """Ровно одна находка слоя и она — нужного вида на нужном кадре (в файле видео — время пакета этого кадра)."""
        found = self.stab_found(builder, *extra)
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [(kind, seq)], found)
        index = seq - base.FIRST_SEQ
        self.assertAlmostEqual(found[0]["file_time_s"], base.file_pts_us(index) / 1e6, places=6)
        return found[0]


class ControlJournalTests(StabAnomalyTestCase):
    def test_a_clean_stabilization_journal_has_no_anomalies_at_all(self) -> None:
        self.assertEqual(self.found(stab.StabJournalBuilder(FRAMES)), [])

    def test_a_journal_without_the_layer_gets_no_stabilization_findings(self) -> None:
        self.assertEqual(self.found(base.JournalBuilder(FRAMES)), [])


class FrameRunTests(StabAnomalyTestCase):
    def test_clamp_run_is_found_at_its_first_frame_and_short_runs_are_tolerated(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in range(20, 28):  # восемь кадров подряд
            builder.outputs[index]["clamped"] = True
        for index in range(40, 43):  # три кадра: короче порога по умолчанию (6)
            builder.outputs[index]["clamped"] = True
        found = self.assert_single(builder, "stab_clamp_run", seq_of(20))
        self.assertIn("8 кадров подряд", found["text"])

    def test_clamp_run_threshold_comes_from_the_thresholds_file(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in (*range(20, 28), *range(40, 43)):
            builder.outputs[index]["clamped"] = True
        strict = self.thresholds_file("stab_clamp_run_min_frames = 3\n")
        found = self.stab_found(builder, "--thresholds", strict)
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [("stab_clamp_run", seq_of(20)), ("stab_clamp_run", seq_of(40))])

    def test_two_clamp_runs_split_by_one_clean_frame_are_two_findings(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in (*range(10, 17), *range(18, 25)):  # кадр 17 без упора
            builder.outputs[index]["clamped"] = True
        found = self.stab_found(builder)
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [("stab_clamp_run", seq_of(10)), ("stab_clamp_run", seq_of(18))])

    def test_horizon_limit_run(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in range(30, 37):
            builder.outputs[index]["horizon"]["at_limit"] = True
        self.assert_single(builder, "stab_horizon_limit_run", seq_of(30))

    def test_degraded_run_names_the_reason_and_the_gap(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in (30, 31, 32):
            builder.outputs[index].update(outcome="degraded", reason="gap", gap_from_ns=1_000, gap_to_ns=31_001_000)
        found = self.assert_single(builder, "stab_degraded_run", seq_of(30))
        self.assertIn("причина gap", found["text"])
        self.assertIn("выходных кадров 3", found["text"])
        self.assertIn("дыра гироскопа 31.0 мс", found["text"])

    def test_degraded_runs_with_different_reasons_are_separate(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[10].update(outcome="degraded", reason="no_samples")
        builder.outputs[11].update(outcome="degraded", reason="non_finite")
        found = self.stab_found(builder)
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [("stab_degraded_run", seq_of(10)), ("stab_degraded_run", seq_of(11))])

    def test_null_in_an_output_is_reported_and_does_not_also_count_as_a_jump(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[25]["correction"] = [None, 0.0, 0.0]
        found = self.assert_single(builder, "stab_non_finite_output", seq_of(25))
        self.assertIn("correction", found["text"])


class CorrectionJumpTests(StabAnomalyTestCase):
    def test_a_spike_is_one_series_that_starts_at_the_first_jump(self) -> None:
        """Всплеск одного кадра даёт два скачка подряд (туда и обратно): это ОДНА находка, а не по строке на пару."""
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[25]["correction"] = [0.05, -0.02, 0.003]  # скачок на 0,04 рад по x ≈ 2,3° при пороге 1°
        found = self.stab_found(builder)
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [("stab_correction_jump", seq_of(25))])
        self.assertIn("2.29°", found[0]["text"])
        self.assertIn(f"телефон повернулся на {QUIET_PHONE_DEG_PER_FRAME:.2f}°", found[0]["text"])  # сырые отсчёты построителя
        self.assertIn("скачков подряд 2", found[0]["text"])
        self.assertIn(f"до seq {seq_of(26)}", found[0]["text"])

    def test_two_spikes_apart_are_two_series(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in (20, 40):
            builder.outputs[index]["correction"] = [0.05, -0.02, 0.003]
        found = self.stab_found(builder)
        self.assertEqual([a["seq"] for a in found], [seq_of(20), seq_of(40)])

    def test_a_smooth_change_below_the_threshold_is_not_a_jump(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in range(20, 40):  # 0,0005 рад на кадр = 0,029°
            builder.outputs[index]["correction"] = [0.01 + 0.0005 * (index - 20), -0.02, 0.003]
        self.assertEqual(self.stab_found(builder), [])

    def test_jump_threshold_comes_from_the_thresholds_file(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[25]["correction"] = [0.05, -0.02, 0.003]
        loose = self.thresholds_file("stab_correction_jump_deg_per_frame = 3.0\n")
        self.assertEqual(self.stab_found(builder, "--thresholds", loose), [])

    def test_a_jump_the_phone_itself_made_is_not_an_anomaly(self) -> None:
        """Тот же всплеск 2,29°, но телефон на этих кадрах сам крутится со скоростью 3 рад/с (≈2,9° за кадр): поправка
        честно гасит рывок, находки нет. Сломай сравнение с гироскопом — тест упадёт."""
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[25]["correction"] = [0.05, -0.02, 0.003]
        spin_gyro(builder, builder.sensor_ns(23), builder.sensor_ns(28), x_rad_s=3.0)
        self.assertEqual(self.stab_found(builder), [])

    def test_the_motion_ratio_comes_from_the_thresholds_file(self) -> None:
        """Всплеск 2,29° при повороте телефона ≈0,50° за кадр: с долей 1,5 — находка, с долей 5 (допуск 2,48°) — нет."""
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[25]["correction"] = [0.05, -0.02, 0.003]
        loose = self.thresholds_file("stab_correction_jump_motion_ratio = 5.0\n")
        self.assertEqual(self.stab_found(builder, "--thresholds", loose), [])
        self.assertEqual([a["kind"] for a in self.stab_found(builder)], ["stab_correction_jump"])

    def test_a_jump_inside_a_gyro_hole_is_not_judged(self) -> None:
        """Между кадрами дыра в отсчётах 25 мс (допуск 20): поворот телефона неизвестен, скачок не судится, а дыру
        находит stab_gyro_gap. Отсчёты по обе стороны промежутка есть — через дыру скорость НЕ интерполируется: иначе
        соседние отсчёты «закрасили» бы неизвестное и тихий телефон обвинил бы стабилизатор."""
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[25]["correction"] = [0.05, -0.02, 0.003]
        builder.cut_gyro(builder.sensor_ns(25) - 20_000_000, builder.sensor_ns(25) + 5_000_000)
        kinds = [a["kind"] for a in self.stab_found(builder)]
        self.assertNotIn("stab_correction_jump", kinds)
        self.assertIn("stab_gyro_gap", kinds)

    def test_a_jump_next_to_a_reset_is_legitimate(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[25]["correction"] = [0.05, -0.02, 0.003]
        builder.records.append({"k": "stab_control", "t": builder.sensor_ns(25), "instance": 1, "op": "reset", "before_frame_id": builder.frame_id(25)})
        self.assertEqual(self.stab_found(builder), [])

    def test_a_degraded_neighbour_is_not_compared(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[25].update(outcome="degraded", reason="gap", correction=[0.0, 0.0, 0.0])
        found = self.stab_found(builder)
        self.assertEqual([(a["kind"], a["seq"]) for a in found], [("stab_degraded_run", seq_of(25))])


class GyroGapTests(StabAnomalyTestCase):
    GAP_FROM = base.BOOT_BASE_NS + 500_000_000

    def cut(self, builder: stab.StabJournalBuilder, length_ns: int) -> None:
        builder.cut_gyro(self.GAP_FROM, self.GAP_FROM + length_ns)

    def first_input_covering(self, builder: stab.StabJournalBuilder, gap_from: int, gap_to: int) -> int:
        return min(i for i, entered in builder.inputs.items() if entered["push"]["window_from_ns"] < gap_to and entered["push"]["window_to_ns"] > gap_from)

    def test_a_gap_the_stabilizer_did_not_see_is_marked_so(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        self.cut(builder, 30_000_000)  # дыра между GAP_FROM и GAP_FROM + 30 мс; push.coverage остался ok
        gap_to = self.GAP_FROM + 30_000_000
        index = self.first_input_covering(builder, self.GAP_FROM, gap_to)
        found = self.assert_single(builder, "stab_gyro_gap", seq_of(index))
        self.assertIn("30.0 мс", found["text"])
        self.assertIn("НЕ ВИДЕЛ", found["text"])
        self.assertIn("coverage=ok", found["text"])

    def test_a_gap_the_stabilizer_saw_is_marked_so(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        self.cut(builder, 30_000_000)
        gap_to = self.GAP_FROM + 30_000_000
        covering = [i for i, entered in builder.inputs.items() if entered["push"]["window_from_ns"] < gap_to and entered["push"]["window_to_ns"] > self.GAP_FROM]
        for index in covering:
            builder.inputs[index]["push"]["coverage"] = "gap"
        found = self.assert_single(builder, "stab_gyro_gap", seq_of(covering[0]))
        self.assertIn("ВИДЕЛ", found["text"])
        self.assertNotIn("НЕ ВИДЕЛ", found["text"])
        self.assertIn(f"на {len(covering)} из {len(covering)} кадров", found["text"])

    def test_a_gap_within_the_tolerance_is_not_reported(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        self.cut(builder, 20_000_000)  # промежуток между оставшимися соседними отсчётами ровно 20 мс = допуск: не БОЛЬШЕ
        self.assertEqual(self.stab_found(builder), [])

    def test_the_tolerance_comes_from_the_instance_spec_before_the_threshold(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        self.cut(builder, 30_000_000)
        builder.config["spec"]["max_gyro_gap"] = {"secs": 0, "nanos": 50_000_000}  # свой допуск экземпляра шире дыры
        self.assertEqual(self.stab_found(builder), [])

    def test_without_a_spec_value_the_threshold_file_decides(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        del builder.config["spec"]["max_gyro_gap"]
        self.cut(builder, 30_000_000)
        self.assertEqual(len(self.stab_found(builder)), 1)  # допуск 20 мс из toml
        wide = self.thresholds_file("stab_gyro_gap_ms = 60.0\n")
        self.assertEqual(self.stab_found(builder, "--thresholds", wide), [])

    def rearmed_builder(self) -> stab.StabJournalBuilder:
        """Перевзвод: кадры 0..24 — экземпляр 1, кадры 25..59 — экземпляр 2 (свои frame_id, свой конфиг)."""
        builder = stab.StabJournalBuilder(FRAMES)
        for index in range(25, FRAMES):
            for record in (builder.inputs[index], builder.outputs.get(index)):
                if record is not None:
                    record["instance"] = 2
        for index in range(25, FRAMES):  # перевзвод занял время: окна подач нового экземпляра начинаются позже окон старого
            builder.inputs[index]["push"]["window_from_ns"] += 100_000_000
            builder.inputs[index]["push"]["window_to_ns"] += 100_000_000
        second = dict(builder.config, instance=2, reason="created", t=builder.config["t"] + 1)
        builder.records.append(second)
        return builder

    def test_a_gap_between_two_instances_is_a_note_not_an_anomaly(self) -> None:
        builder = self.rearmed_builder()
        gap_from = builder.inputs[24]["push"]["window_to_ns"] + 2_000_000  # после окна последней подачи старого экземпляра
        gap_to = builder.inputs[25]["push"]["window_from_ns"] - 2_000_000  # до окна первой подачи нового
        self.assertGreater(gap_to - gap_from, 0)
        builder.cut_gyro(gap_from - 1, gap_to + 1)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["anomalies", str(journal), "--limit", "0", "--json"])
        self.assertEqual(code, 0)
        report = json.loads(out)
        self.assertEqual([a for a in report["anomalies"] if a["kind"] == "stab_gyro_gap"], [])
        self.assertTrue(any("между экземплярами" in warning for warning in report["warnings"]))

    def test_a_gap_inside_one_instance_life_is_still_an_anomaly_after_a_rearm(self) -> None:
        builder = self.rearmed_builder()
        inside = builder.sensor_ns(40)  # внутри жизни экземпляра 2
        builder.cut_gyro(inside, inside + 30_000_000)
        found = self.stab_found(builder)
        self.assertEqual([a["kind"] for a in found], ["stab_gyro_gap"])

    def test_a_gap_after_the_last_frame_window_is_only_a_warning(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        late = builder.sensor_ns(FRAMES - 1) + 15_000_000  # окно последнего кадра кончается на +10 мс от его сенсора
        builder.cut_gyro(late, late + 30_000_000)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["anomalies", str(journal), "--json"])
        self.assertEqual(code, 0)
        report = json.loads(out)
        self.assertEqual(report["total"], 0)
        self.assertTrue(any("вне окон всех кадров" in warning for warning in report["warnings"]))

    def append_late_gyro_record(self, builder: stab.StabJournalBuilder, times: list[int]) -> None:
        """Пачка отсчётов с меткой журнала позже всех: порядок файла = порядок по t, она идёт последней."""
        builder.records.append({"k": "gyro_samples", "t": builder.gyro_records[-1]["t"] + 10_000_000, "n": len(times), "ts": times,
                                "x": [0.0] * len(times), "y": [0.0] * len(times), "z": [0.0] * len(times)})

    def test_a_duplicated_sample_is_a_journal_fault_found_once(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        self.append_late_gyro_record(builder, [builder.gyro_times[-1]])  # тот же отсчёт второй раз
        found = self.stab_found(builder)
        self.assertEqual([a["kind"] for a in found], ["stab_gyro_order"])
        self.assertIn("дублей времени 1, шагов назад 0", found[0]["text"])
        self.assertIn("повторно записанных отсчётов в журнале 1", found[0]["text"])

    def test_a_sample_that_goes_back_in_time_is_a_journal_fault_found_once(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        self.append_late_gyro_record(builder, [builder.gyro_times[-1] - 1_000_000])
        found = self.stab_found(builder)
        self.assertEqual([a["kind"] for a in found], ["stab_gyro_order"])
        self.assertIn("дублей времени 0, шагов назад 1", found[0]["text"])

    def test_several_violations_in_one_batch_are_one_finding(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        last = builder.gyro_times[-1]
        self.append_late_gyro_record(builder, [last, last - 2_000_000, last - 1_000_000])  # дубль последнего, затем шаг назад
        found = self.stab_found(builder)
        self.assertEqual([a["kind"] for a in found], ["stab_gyro_order"])
        self.assertIn("дублей времени 1, шагов назад 1", found[0]["text"])

    def test_a_rewritten_batch_is_one_finding_for_the_batch_with_the_repeat_count(self) -> None:
        """Целая пачка отсчётов записана второй раз: один шаг назад на её границе, а повторов — вся пачка."""
        builder = stab.StabJournalBuilder(FRAMES)
        self.append_late_gyro_record(builder, builder.gyro_times[100:110])
        found = self.stab_found(builder)
        self.assertEqual([a["kind"] for a in found], ["stab_gyro_order"])
        self.assertIn("повторно записанных отсчётов в журнале 10", found[0]["text"])
        self.assertIn("шагов назад 1", found[0]["text"])


class RejectedInputTests(StabAnomalyTestCase):
    def test_a_frame_that_never_reached_the_stabilizer_is_not_a_gyro_gap_nor_an_orphan_input(self) -> None:
        """У него нет ``push``: это не «гироскоп молчал», не потерянный выход и не порча записи."""
        for ingest in ("no_geometry", "bad_timing"):
            builder = stab.StabJournalBuilder(FRAMES)
            builder.reject_input(30, ingest)
            self.assertEqual(self.stab_found(builder), [], ingest)

    def test_a_real_gyro_gap_next_to_a_rejected_frame_is_still_found(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.reject_input(30, "no_geometry")
        builder.cut_gyro(builder.sensor_ns(40) - 5_000_000, builder.sensor_ns(40) + 45_000_000)
        found = self.stab_found(builder)
        self.assertEqual([a["kind"] for a in found], ["stab_gyro_gap"], found)


class PairTests(StabAnomalyTestCase):
    def test_an_interior_input_without_output_is_found_at_its_frame(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.remove_record(builder.outputs[30])
        self.assert_single(builder, "stab_input_without_output", seq_of(30))

    def test_the_look_ahead_tail_at_the_end_is_not_an_anomaly(self) -> None:
        """Последние LOOK_AHEAD кадров подачи выхода не имеют — это норма (контрольный журнал пуст), а лишний хвост — нет."""
        builder = stab.StabJournalBuilder(FRAMES)
        for index in range(FRAMES - 2 * stab.LOOK_AHEAD - 4, FRAMES - stab.LOOK_AHEAD):  # выходы оборвались на 4 кадра раньше
            builder.remove_record(builder.outputs[index])
        found = self.stab_found(builder)
        self.assertEqual([a["kind"] for a in found], ["stab_input_without_output"])
        self.assertIn("в конце экземпляра", found[0]["text"])

    def test_frames_dropped_by_a_reset_have_no_output_legitimately(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in (28, 29):
            builder.remove_record(builder.outputs[index])
        builder.records.append({"k": "stab_control", "t": builder.sensor_ns(30), "instance": 1, "op": "reset", "before_frame_id": builder.frame_id(30)})
        self.assertEqual(self.stab_found(builder), [])

    def test_an_output_without_input_is_found_at_its_frame(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.remove_record(builder.inputs[30])
        self.assert_single(builder, "stab_output_without_input", seq_of(30))

    def test_outputs_whose_input_predates_the_recorded_window_are_not_orphans(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        for index in (0, 1):  # входы первых кадров вытеснены из предыстории
            builder.remove_record(builder.inputs[index])
        self.assertEqual(self.stab_found(builder), [])

    def test_lane_losses_turn_orphans_into_a_warning_and_report_the_loss(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.remove_record(builder.inputs[30])
        loss_t = builder.sensor_ns(35)
        builder.records.append({"k": "event", "t": loss_t, "event": "journal_records_lost", "count": 4, "lane": "stabilization"})
        journal = self.write(builder)
        code, out, _ = base.run_tool(["anomalies", str(journal), "--limit", "0", "--json"])
        self.assertEqual(code, 0)
        report = json.loads(out)
        kinds = [a["kind"] for a in report["anomalies"]]
        self.assertIn("stab_lane_records_lost", kinds)
        self.assertNotIn("stab_output_without_input", kinds)
        self.assertTrue(any("не считаются аномалиями" in warning for warning in report["warnings"]))
        lost = next(a for a in report["anomalies"] if a["kind"] == "stab_lane_records_lost")
        self.assertIn("потеряла 4 записей", lost["text"])

    def test_gaps_in_gyro_get_a_journal_loss_label_when_the_lane_lost_records(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.cut_gyro(base.BOOT_BASE_NS + 500_000_000, base.BOOT_BASE_NS + 530_000_000)
        builder.records.append({"k": "event", "t": builder.sensor_ns(35), "event": "journal_records_lost", "count": 1, "lane": "stabilization"})
        found = [a for a in self.found(builder) if a["kind"] == "stab_gyro_gap"]
        self.assertEqual(len(found), 1)
        self.assertIn("дыра журнала, а не датчика", found[0]["text"])

    def test_mismatched_seq_between_input_and_output_is_a_key_fault(self) -> None:
        builder = stab.StabJournalBuilder(FRAMES)
        builder.outputs[30]["seq"] = seq_of(30) + 500
        found = self.stab_found(builder)
        self.assertIn(("stab_key_mismatch", seq_of(30) + 500), [(a["kind"], a["seq"]) for a in found])


if __name__ == "__main__":
    unittest.main()
