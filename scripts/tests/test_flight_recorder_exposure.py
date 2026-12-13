"""Тесты команды ``exposure``, аномалий экспозиции и раздела экспозиции в ``at``: результат, а не вызов.

Журналы строит ``ThreeAJournalBuilder`` (эталонные строки Rust-тестов crate ``frame-journal``): подкладывается ИЗВЕСТНАЯ задержка
запроса, расхождение применённого, скачок яркости, потеря метки — и проверяется, что инструмент называет именно то, что подложено.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from three_a_journal_builder import ThreeAJournalBuilder, ThreeAToolMixin, seq_of  # noqa: E402


def two_requests(builder: ThreeAJournalBuilder, *, delay_a: int = 3, delay_b: int = 8) -> None:
    """Два авто-запроса с известными задержками: номер 1 с кадра 10 (якорь 10 - delay_a), номер 2 с кадра 30 (якорь 30 - delay_b)."""
    builder.metering(5)
    builder.proposal(10 - delay_a - 1, 5)  # предложение опубликовано до отправки запроса: вердикт ворот раньше запроса
    builder.request(1, 10, 10 - delay_a, exposure_ns=8_000_000, iso=100, measured_index=5)
    builder.metering(20)
    builder.proposal(30 - delay_b - 1, 20)
    builder.request(2, 30, 30 - delay_b, exposure_ns=8_000_000, iso=100, measured_index=20)


class ExposureReportTests(ThreeAToolMixin, base.JournalTestCase):
    def test_chain_latency_equals_the_delay_the_stand_set_for_two_different_delays(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder, delay_a=3, delay_b=8)
        chains = self.tool_json(builder, "exposure")["chains"]
        by_ticket = {entry["ticket"]: entry for entry in chains["entries"]}
        self.assertEqual((by_ticket[1]["latency_frames"], by_ticket[2]["latency_frames"]), (3, 8))
        self.assertEqual((by_ticket[1]["latency_basis"], by_ticket[1]["first_frame_seq"]), ("frame_number", seq_of(10)))
        self.assertEqual(by_ticket[2]["first_frame_seq"], seq_of(30))
        self.assertEqual(chains["latency"]["histogram"], {"3": 1, "8": 1})
        self.assertEqual((chains["latency"]["min"], chains["latency"]["max"], chains["latency"]["median"]), (3, 8, 5.5))

    def test_the_chain_links_metering_proposal_and_gate_verdict_by_keys(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        builder.metering(40, "rejected_stale")
        builder.proposal(44, 40, review="rejected_stale")
        builder.request(3, 50, 45, measured_index=40)
        entries = {entry["ticket"]: entry for entry in self.tool_json(builder, "exposure")["chains"]["entries"]}
        self.assertEqual((entries[1]["metering_verdict"], entries[1]["review_verdict"], entries[1]["proposal_seq"]), ("accepted", "accepted_replanned", seq_of(6)))
        self.assertEqual((entries[3]["metering_verdict"], entries[3]["review_verdict"], entries[3]["proposal_seq"]), ("rejected_stale", "rejected_stale", seq_of(44)))
        self.assertEqual(self.tool_json(builder, "exposure")["chains"]["complete_auto_chains"], 3)

    def test_one_proposal_and_several_resends_credit_the_verdict_to_the_first_request_only(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.metering(5)
        builder.proposal(6, 5)  # одно предложение и один вердикт ворот
        builder.request(1, 10, 7, measured_index=5)  # первый запрос после вердикта
        builder.request(2, 18, 14, measured_index=5)  # движок переотправил запрос из-за тапа, оставив прежнее предложение
        builder.request(3, 36, 32, measured_index=5)  # ...и из-за EV
        builder.request(4, 54, 50, measured_index=5)  # ...и без причины рядом (окна ±200 мс = ±12 кадров не пересекаются)
        builder.action(builder.frame_t(14), "metering_point", request=21, rect=[0.25, 0.5, 0.125, 0.125], lock="unlocked")
        builder.action(builder.frame_t(32), "exposure_bias", ev=1.0)
        chains = self.tool_json(builder, "exposure")["chains"]
        entries = {entry["ticket"]: entry for entry in chains["entries"]}
        self.assertEqual([entries[ticket]["chain_role"] for ticket in (1, 2, 3, 4)], ["fresh", "resend", "resend", "resend"])
        self.assertEqual((entries[1]["review_verdict"], entries[1]["metering_verdict"], entries[1]["proposal_seq"]), ("accepted_replanned", "accepted", seq_of(6)))
        for ticket in (2, 3, 4):
            self.assertEqual((entries[ticket]["review_verdict"], entries[ticket]["metering_verdict"], entries[ticket]["proposal_seq"]), (None, None, None))
        self.assertEqual((entries[2]["resend_causes"], entries[3]["resend_causes"], entries[4]["resend_causes"]), (["metering_point"], ["exposure_bias"], []))
        self.assertEqual(chains["review_verdicts"], {"accepted_replanned": 1}, "один вердикт — один раз")
        self.assertEqual((chains["complete_auto_chains"], chains["roles"]), (1, {"resend": 3, "fresh": 1}))

    def test_each_new_verdict_goes_to_the_first_request_sent_after_it_and_a_review_nobody_took_is_counted_apart(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.metering(5)
        builder.proposal(6, 5)
        builder.request(1, 10, 7, measured_index=5)
        builder.metering(20)
        builder.proposal(21, 20)  # новое предложение: следующий запрос с замером 20 берёт его
        builder.request(2, 30, 27, measured_index=20)
        builder.request(3, 40, 37, measured_index=20)  # переотправка замера 20
        builder.metering(45)
        builder.proposal(46, 45, review="accepted_below_threshold", shift_ev=0.0)  # ниже порога: запроса по нему нет
        chains = self.tool_json(builder, "exposure")["chains"]
        entries = {entry["ticket"]: entry for entry in chains["entries"]}
        self.assertEqual([entries[t]["chain_role"] for t in (1, 2, 3)], ["fresh", "fresh", "resend"])
        self.assertEqual((entries[2]["proposal_seq"], entries[3]["proposal_seq"]), (seq_of(21), None))
        self.assertEqual((chains["complete_auto_chains"], chains["reviews_without_request"]), (2, {"accepted_below_threshold": 1}))

    def test_a_request_sent_before_the_verdict_does_not_take_it(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.metering(5)
        builder.request(1, 10, 7, measured_index=5)  # ушёл РАНЬШЕ вердикта (его метка t меньше)
        builder.proposal(14, 5)  # вердикт ворот по замеру 5 пришёл позже
        builder.request(2, 24, 20, measured_index=5)
        entries = {entry["ticket"]: entry for entry in self.tool_json(builder, "exposure")["chains"]["entries"]}
        self.assertEqual((entries[1]["chain_role"], entries[1]["review_verdict"]), ("unreviewed", None))
        self.assertEqual((entries[2]["chain_role"], entries[2]["review_verdict"], entries[2]["proposal_seq"]), ("fresh", "accepted_replanned", seq_of(14)))

    def test_one_verdict_is_taken_once_and_two_verdicts_of_one_measurement_go_to_two_requests(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.metering(5)
        builder.proposal(6, 5, target=-9.5)
        builder.proposal(12, 5, target=-9.0, review="accepted_replanned")  # второй вердикт по тому же замеру (как на run-C: два предложения)
        builder.request(1, 20, 16, measured_index=5)  # после обоих вердиктов: берёт первый
        builder.request(2, 30, 26, measured_index=5)  # берёт второй
        builder.request(3, 40, 36, measured_index=5)  # вердиктов не осталось: переотправка
        chains = self.tool_json(builder, "exposure")["chains"]
        self.assertEqual([entry["chain_role"] for entry in chains["entries"]], ["fresh", "fresh", "resend"])
        self.assertEqual(chains["review_verdicts"], {"accepted_replanned": 2})
        self.assertEqual(chains["reviews_without_request"], {})

    def test_the_first_request_with_a_measurement_that_has_no_verdict_in_the_journal_is_unreviewed(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 10, 7, measured_index=5)  # вердикта по замеру 5 в журнале нет (ушёл до включения слоя)
        builder.request(2, 20, 17, measured_index=5)
        builder.request(3, 30, 27)  # ручной
        roles = {entry["ticket"]: entry["chain_role"] for entry in self.tool_json(builder, "exposure")["chains"]["entries"]}
        self.assertEqual(roles, {1: "unreviewed", 2: "resend", 3: "no_measurement"})

    def test_fr36_repeats_of_a_standing_request_do_not_enter_latency(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        builder.request(2, 55, 54, cause="journal_file_start", measured_index=20)  # повтор запроса в силе: якорь «сейчас», не момент отправки
        chains = self.tool_json(builder, "exposure")["chains"]
        entry = next(item for item in chains["entries"] if item["ticket"] == 2)
        self.assertEqual((entry["submitted"], entry["latency_frames"]), (True, 8), "настоящая отправка предпочтительнее повтора")
        self.assertEqual(chains["latency"]["count"], 2)

    def test_a_request_no_frame_carried_is_counted_as_not_observed_and_is_not_late(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        builder.request(9, 100, 20)  # номер ушёл в бэкенд, но кадры журнала кончились раньше: дырка в номерах — не дефект
        chains = self.tool_json(builder, "exposure")["chains"]
        entry = next(item for item in chains["entries"] if item["ticket"] == 9)
        self.assertEqual((entry["frames"], entry["latency_frames"], entry["latency_basis"]), (0, None, "no_frames"))
        self.assertEqual(chains["latency"]["not_observed"], 1)
        kinds = {a["kind"] for a in self.anomalies(builder)[0]}
        self.assertNotIn("exposure_request_late", kinds)

    def test_a_request_without_an_anchor_has_unknown_latency_not_a_guess(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 10, None)
        entry = self.tool_json(builder, "exposure")["chains"]["entries"][0]
        self.assertEqual((entry["latency_frames"], entry["latency_basis"]), (None, "anchor_unknown"))

    def latency_of(self, builder: ThreeAJournalBuilder, ticket: int = 1) -> tuple[int | None, str]:
        entry = next(item for item in self.tool_json(builder, "exposure")["chains"]["entries"] if item["ticket"] == ticket)
        return entry["latency_frames"], entry["latency_basis"]

    def test_latency_across_a_stream_restart_is_unknown_when_the_new_numbers_are_lower_or_far_higher(self) -> None:
        for first_number, label in ((0, "ниже якоря"), (1000, "намного выше якоря")):
            with self.subTest(label):
                builder = ThreeAJournalBuilder()
                builder.request(1, 22, 15)  # якорь до смены потока, первый кадр с номером — после
                for index in range(20, 60):  # новая сессия камеры: счёт frame_number начался заново
                    builder.applied(index, frame_number=first_number + (index - 20))
                self.assertEqual(self.latency_of(builder), (None, "frame_numbers_not_continuous"))
                self.assertNotIn("exposure_request_late", {a["kind"] for a in self.anomalies(builder)[0]}, "через границу потока «опоздал» не судится")
                latency = self.tool_json(builder, "exposure")["chains"]["latency"]
                self.assertEqual((latency["count"], latency["unknown"], latency["unknown_by_basis"]), (0, 1, {"frame_numbers_not_continuous": 1}))

    def test_a_dropped_frame_inside_the_path_still_gives_the_frame_number_distance(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 21, 18)
        for index in range(20, 60):  # камера потеряла один кадр на пути: номера прыгнули на 2, seq идёт подряд
            builder.applied(index, frame_number=index + 1)
        self.assertEqual(self.latency_of(builder), (4, "frame_number"), "21 + 1 - 18: расстояние по номерам кадров камеры, не по seq (там 3)")

    def test_an_anchor_that_is_not_in_the_journal_or_has_another_number_gives_no_number(self) -> None:
        missing = ThreeAJournalBuilder()
        missing.request(1, 10, 80)  # кадр-якорь за концом журнала
        self.assertEqual(self.latency_of(missing), (None, "anchor_not_in_journal"))
        wrong = ThreeAJournalBuilder()
        wrong.request(1, 10, 7, last_result={"frame_number": 99, "sensor_ns": wrong.sensor_ns(7)})  # номер якоря не тот, что у кадра камеры
        self.assertEqual(self.latency_of(wrong), (None, "anchor_mismatch"))
        backwards = ThreeAJournalBuilder()
        backwards.request(1, 5, 9)  # «якорь» позже первого кадра с номером: так не бывает, числа нет
        self.assertEqual(self.latency_of(backwards), (None, "first_before_anchor"))

    def test_requests_of_standby_and_secondary_lines_have_no_anchor_and_are_not_measured_nor_late(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        builder.request(7, 45, None, line="standby", exposure_ns=4_000_000, iso=200)  # тёплая камера повышена на кадре 45: кадры несут номер её запроса
        builder.request(8, 120, None, line="secondary")  # вторичная линия: кадров основного потока с её номером нет
        builder.request(9, 125, 118, line="standby", cause="layer_enabled")  # повтор FR36 всех линий в силе
        chains = self.tool_json(builder, "exposure")["chains"]
        entries = {entry["ticket"]: entry for entry in chains["entries"]}
        self.assertEqual((entries[7]["line"], entries[7]["latency_frames"], entries[7]["latency_basis"]), ("standby", None, "non_primary_line"))
        self.assertEqual(entries[7]["first_frame_seq"], seq_of(45), "запрос тёплой найден по номеру на кадрах после повышения")
        self.assertEqual((entries[1]["line"], entries[1]["latency_frames"]), ("primary", 3))
        latency = chains["latency"]
        self.assertEqual((latency["count"], latency["not_observed"], latency["unknown"], latency["non_primary_line"]), (2, 0, 0, 2))
        self.assertEqual(entries[9]["submitted"], False)
        self.assertNotIn("exposure_request_late", {a["kind"] for a in self.anomalies(builder)[0]})

    def test_a_journal_without_the_line_field_is_read_as_primary(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        journal = builder.write(self.directory / "old.journal.jsonl")
        rows = [json.loads(line) for line in journal.read_text().splitlines()]
        for row in rows:
            row.pop("line", None)
        journal.write_text("\n".join(json.dumps(row) for row in rows) + "\n", encoding="utf-8")
        code, out, _ = base.run_tool(["exposure", str(journal), "--json"])
        self.assertEqual([(e["line"], e["latency_frames"]) for e in json.loads(out)["chains"]["entries"]], [("primary", 3), ("primary", 8)])

    def test_mismatch_is_judged_on_frames_of_a_promoted_standby_request_too(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        builder.request(7, 30, None, line="standby", exposure_ns=8_000_000, iso=100)
        builder.applied(35, iso=25)
        mismatch = self.tool_json(builder, "exposure")["chains"]["mismatches"]
        self.assertEqual([(item["ticket"], item["seq"], item["applied_iso"]) for item in mismatch], [(7, seq_of(35), 25)])

    def test_mismatch_names_the_request_the_frame_and_requested_against_applied(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        builder.applied(35, iso=50)  # камера применила ISO 50 вместо запрошенных 100 на одном кадре запроса 2
        builder.applied(36, iso=50)
        mismatches = self.tool_json(builder, "exposure")["chains"]["mismatches"]
        self.assertEqual(len(mismatches), 1)
        item = mismatches[0]
        self.assertEqual((item["ticket"], item["seq"], item["requested_iso"], item["applied_iso"]), (2, seq_of(35), 100, 50))
        self.assertEqual((item["frames_mismatching"], item["shutter_error"]), (2, 0.0))
        self.assertAlmostEqual(item["iso_error"], 0.5)

    def test_a_difference_inside_the_tolerance_is_not_a_mismatch_and_a_vendor_request_is_not_compared(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        builder.applied(5, exposure_ns=8_040_000)  # 0,5 % при допуске 1 % (на телефоне наибольшая ошибка выдержки 0,09 %, ISO 0,54 %)
        builder.request(2, 30, 27, plan="vendor_auto")
        builder.applied(40, exposure_ns=1_000_000, iso=3200)  # у вендорского AE выдержки и ISO в запросе нет: сравнивать не с чем
        self.assertEqual(self.tool_json(builder, "exposure")["chains"]["mismatches"], [])

    def test_display_gain_is_taken_from_the_same_frame_never_a_neighbour(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        builder.ae(20, display_gain_ev=0.5)
        rows = {row["seq"]: row for row in self.tool_json(builder, "exposure", "--per", "frame")["rows"]}
        self.assertAlmostEqual(rows[seq_of(20)]["effective_log2_s_iso"] - rows[seq_of(20)]["applied_log2_s_iso"], 0.5)
        self.assertAlmostEqual(rows[seq_of(21)]["effective_log2_s_iso"], rows[seq_of(21)]["applied_log2_s_iso"])
        self.assertAlmostEqual(rows[seq_of(20)]["effective_minus_target_ev"], rows[seq_of(20)]["effective_log2_s_iso"] - (-9.5))

    def test_rows_per_second_aggregate_frame_luminance_need_target_authority_lock_and_point(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.metering(5, scene=-4.0, required=-9.0)
        builder.metering(15, scene=-2.0, required=-8.0)
        for index in range(30, 40):
            builder.ae(index, lock="locked", area={"kind": "point", "request": 4, "rect": [0.25, 0.5, 0.125, 0.125]})
        row = self.tool_json(builder, "exposure")["rows"][0]
        self.assertEqual((row["frames"], row["metering_records"], row["frame_luminance_log2_median"], row["required_log2_s_iso_median"]), (60, 2, -3.0, -8.5))
        self.assertNotIn("scene_log2_luminance_median", row, "яркость кадра в области замера не называется «сценой»")
        self.assertEqual((row["locked_frames"], row["areas"]), (10, {"whole_frame": 50, "point#4": 10}))
        self.assertEqual(row["authority"], {"automatic": 60})
        self.assertEqual((row["stats_period_last"], row["stats_periods"], row["stats"]), (3, [3], {"skipped_by_period": 40, "computed": 20}))

    def test_text_calls_the_measured_luminance_frame_luminance_and_shows_the_scene_need_separately(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.metering(5, scene=-4.0, required=-9.0)
        code, out, _ = base.run_tool(["exposure", str(self.write(builder))])
        self.assertEqual(code, 0)
        self.assertIn("яркость кадра в области замера (log2) -4.00, потребность сцены -9.00", out)
        self.assertNotIn("сцена -4.00", out)
        code, text, _ = base.run_tool(["at", str(self.write(builder, name="b.journal.jsonl")), "--file-time", f"{base.file_pts_us(5) / 1e6:.6f}"])
        self.assertIn("яркость кадра в области замера (log2) -4.0, потребность сцены (log2 с·ISO) -9.0", text)

    def test_no_anomaly_judges_the_scene_by_the_frame_luminance(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        for index, scene in ((5, -4.0), (10, 3.0), (15, -8.0), (20, 6.0)):  # «яркость кадра» скачет на ±10 EV: сцена тут ни при чём
            builder.metering(index, scene=scene)
        kinds = {anomaly["kind"] for anomaly in self.anomalies(builder)[0]}
        self.assertEqual({kind for kind in kinds if kind.startswith(("exposure_", "three_a_"))}, set())

    def test_selection_by_seq_limits_frames_and_chains(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        report = self.tool_json(builder, "exposure", "--seq-from", str(seq_of(25)), "--seq-to", str(seq_of(40)))
        self.assertEqual(report["frames"], 16)
        self.assertEqual([entry["ticket"] for entry in report["chains"]["entries"]], [2], "в отрезке первый кадр только у запроса 2")

    def test_actions_of_the_person_are_listed_with_the_nearest_frame(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.action(builder.frame_t(20), "exposure_bias", ev=-0.5)
        builder.action(builder.frame_t(30), "metering_point", request=7, rect=[0.25, 0.5, 0.125, 0.125], lock="unlocked")
        builder.action(builder.frame_t(31), "white_take", source="phone", transition={"kind": "immediate"})  # белое — в команде white
        actions = self.tool_json(builder, "exposure")["actions"]
        self.assertEqual([(entry["action"], entry["nearest_seq"]) for entry in actions], [("exposure_bias", seq_of(20)), ("metering_point", seq_of(30))])
        self.assertEqual(actions[0]["details"], {"ev": -0.5})

    def test_stamp_states_and_lost_frames_are_counted(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.lose_stamp(12)
        builder.lose_stamp(13)
        stamps = self.tool_json(builder, "exposure")["stamps"]
        self.assertEqual(stamps["states"], {"echoed_from_target": 58, "lost": 2})
        self.assertEqual(stamps["lost_frames"], [seq_of(12), seq_of(13)])

    def test_layer_off_says_so_and_still_reports_camera_numbers_and_actions(self) -> None:
        builder = ThreeAJournalBuilder(layers=())
        builder.action(builder.frame_t(20), "exposure_bias", ev=1.0)
        builder.applied(10, exposure_ns=4_000_000, iso=200)
        report = self.tool_json(builder, "exposure", "--per", "frame")
        self.assertFalse(report["layer_enabled"])
        self.assertTrue(any("слой exposure выключен" in note for note in report["notes"]))
        self.assertEqual((report["chains"], report["metering"], report["stamps"]), (None, None, None))
        row = next(item for item in report["rows"] if item["seq"] == seq_of(10))
        self.assertEqual((row["exposure_ns"], row["iso"], row["ticket"]), (4_000_000, 200, None))
        self.assertEqual([entry["action"] for entry in report["actions"]], ["exposure_bias"])

    def test_text_output_shows_the_latency_and_the_mismatch_lines(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        builder.applied(35, exposure_ns=2_000_000)
        code, out, _ = base.run_tool(["exposure", str(self.write(builder))])
        self.assertEqual(code, 0)
        self.assertIn("распределение 3=1, 8=1", out)
        self.assertIn("запрос #2, кадр seq=135: выдержка, мс: запрошено 8.000, применено 2.000", out)
        self.assertIn("замер accepted, ворота accepted_replanned", out)

    def test_empty_selection_is_a_problem_with_exit_code_one(self) -> None:
        builder = ThreeAJournalBuilder()
        code, out, _ = base.run_tool(["exposure", str(self.write(builder)), "--seq-from", "9999"])
        self.assertEqual(code, 1)
        self.assertIn("нет кадров камеры", out)

    def test_segment_by_time_and_by_seq_cannot_be_mixed(self) -> None:
        journal = self.write(ThreeAJournalBuilder())
        code, _, err = base.run_tool(["exposure", str(journal), "--from", "0", "--seq-from", "1"])
        self.assertEqual(code, 64)
        self.assertIn("ИЛИ", err)


class ExposureAnomalyTests(ThreeAToolMixin, base.JournalTestCase):
    def kinds(self, builder: ThreeAJournalBuilder) -> dict[str, list[dict]]:
        found: dict[str, list[dict]] = {}
        for anomaly in self.anomalies(builder)[0]:
            found.setdefault(anomaly["kind"], []).append(anomaly)
        return found

    def test_mismatch_anomaly_names_frame_request_requested_and_applied(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        builder.applied(35, iso=50)
        mismatch = self.kinds(builder)["exposure_applied_mismatch"]
        self.assertEqual(len(mismatch), 1)
        self.assertEqual(mismatch[0]["seq"], seq_of(35))
        self.assertIn("запрос #2", mismatch[0]["text"])
        self.assertIn("запрошено выдержка 8.000 мс, ISO 100", mismatch[0]["text"])
        self.assertIn("применено выдержка 8.000 мс, ISO 50", mismatch[0]["text"])

    def test_a_clean_recording_has_no_exposure_findings(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        found = {kind for kind in self.kinds(builder) if kind.startswith(("exposure_", "white_", "focus_", "three_a_"))}
        self.assertEqual(found, set())

    def test_late_request_is_named_with_its_latency_and_anchor(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 20, 20 - 12)  # 12 кадров при пороге 10
        builder.request(2, 40, 40 - 10)  # ровно порог — ещё не поздно
        late = self.kinds(builder)["exposure_request_late"]
        self.assertEqual(len(late), 1)
        self.assertEqual(late[0]["seq"], seq_of(20))
        self.assertIn("запрос #1 дошёл до кадров через 12 кадров", late[0]["text"])

    def test_a_new_request_that_jumps_the_brightness_is_found_with_the_request_named_as_the_cause(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        builder.request(2, 30, 27, exposure_ns=16_000_000, iso=100)  # +1 EV одним шагом при пороге 0,5
        jump = self.kinds(builder)["exposure_brightness_jump"]
        self.assertEqual(len(jump), 1)
        self.assertEqual(jump[0]["seq"], seq_of(30))
        self.assertIn("+1.00 EV", jump[0]["text"])
        self.assertIn("смена запроса #1 → #2", jump[0]["text"])

    def test_a_gradual_change_is_not_a_jump_but_a_fast_ramp_is_one_staged_finding(self) -> None:
        slow = ThreeAJournalBuilder()
        slow.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        for index in range(10, 60):  # 0,03 EV за кадр (обычная сходимость AE на телефоне ≤ 0,031): 1,2 EV за 40 кадров, но за 12 кадров 0,36 EV
            slow.applied(index, exposure_ns=round(8_000_000 * 2 ** (0.03 * (min(index, 50) - 9))))
        found = self.kinds(slow)
        self.assertNotIn("exposure_brightness_jump", found)
        self.assertIn("exposure_applied_mismatch", found, "а вот расхождение с запрошенной выдержкой запроса 1 видно")
        fast = ThreeAJournalBuilder()
        fast.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        for index in range(10, 60):  # 0,2 EV за кадр десять кадров: каждый шаг ниже порога 0,25, а за окно 2 EV
            fast.applied(index, exposure_ns=round(8_000_000 * 2 ** (0.2 * (min(index, 19) - 9))))
        jumps = self.kinds(fast)["exposure_brightness_jump"]
        self.assertEqual(len(jumps), 1)
        self.assertIn("ступенчатое изменение", jumps[0]["text"])
        self.assertIn("+2.00 EV", jumps[0]["text"])

    def test_one_stop_split_into_two_half_stops_ten_frames_apart_is_one_finding_with_both_steps(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        builder.ae(30, display_gain_ev=0.5)  # подтяжка ISP на одном кадре (+0,5 EV)...
        for index in range(31, 40):
            builder.ae(index, display_gain_ev=0.5)
        for index in range(40, 60):  # ...и новый запрос с выдержкой в два раза больше на другом, подтяжка уходит (+1 EV итого)
            builder.applied(index, exposure_ns=16_000_000)
        jumps = self.kinds(builder)["exposure_brightness_jump"]
        self.assertEqual(len(jumps), 1)
        self.assertIn("шагов выше порога 2", jumps[0]["text"])
        self.assertIn("+1.00 EV", jumps[0]["text"])
        self.assertEqual(jumps[0]["seq"], seq_of(30))

    def test_a_half_stop_step_between_neighbours_is_found(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        for index in range(30, 60):
            builder.applied(index, exposure_ns=11_313_708)  # +0,5 EV одним шагом: прежний порог «больше 0,5» его не видел
        self.assertEqual(len(self.kinds(builder)["exposure_brightness_jump"]), 1)

    def test_a_jump_with_a_human_action_nearby_names_the_action(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        for index in range(30, 60):
            builder.applied(index, exposure_ns=16_000_000)  # тот же запрос, но камера применила вдвое больше
        builder.action(builder.frame_t(30), "exposure_bias", ev=1.0)
        text = self.kinds(builder)["exposure_brightness_jump"][0]["text"]
        self.assertIn("действие человека рядом", text)
        self.assertIn("exposure_bias", text)

    def test_a_scene_change_action_is_named_as_the_cause_of_a_jump(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        for index in range(30, 60):
            builder.applied(index, exposure_ns=16_000_000)
        builder.action(builder.frame_t(29), "lens_switched", lens="ultra_wide")
        self.assertIn("действие человека рядом (±200 мс): lens_switched", self.kinds(builder)["exposure_brightness_jump"][0]["text"])

    def jump_text(self, builder: ThreeAJournalBuilder) -> str:
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        for index in range(30, 60):
            builder.applied(index, exposure_ns=16_000_000)  # ступенька яркости без нового запроса
        return self.kinds(builder)["exposure_brightness_jump"][0]["text"]

    def test_the_torch_action_is_named_as_the_cause_of_a_brightness_step(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.action(builder.frame_t(29), "torch", mode="on")
        self.assertIn("действие человека рядом (±200 мс): torch", self.jump_text(builder))

    def test_a_torch_that_lit_itself_at_record_start_is_a_cause_but_one_that_stayed_dark_is_not(self) -> None:
        lit = ThreeAJournalBuilder()
        lit.action(lit.frame_t(29), "torch_auto_latched", lit=True)
        self.assertIn("torch_auto_latched", self.jump_text(lit))
        dark = ThreeAJournalBuilder()
        dark.action(dark.frame_t(29), "torch_auto_latched", lit=False)
        self.assertIn("причина: не найдена", self.jump_text(dark))

    def test_pairs_that_cannot_be_judged_are_counted_in_a_warning(self) -> None:
        builder = ThreeAJournalBuilder()
        for index in range(10, 16):
            builder.drop("ae_frame", index)  # шесть кадров подряд без ae_frame: пар с ними 7 (6 внутри и на краях)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["anomalies", str(journal), "--json"])
        warnings = json.loads(out)["warnings"]
        self.assertTrue(any("7 пар соседних кадров не судились" in warning for warning in warnings), warnings)

    def test_a_jump_with_no_cause_says_the_cause_was_not_found(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        for index in range(30, 60):
            builder.applied(index, exposure_ns=16_000_000)
        text = self.kinds(builder)["exposure_brightness_jump"][0]["text"]
        self.assertIn("причина: не найдена", text)

    def test_a_pure_display_gain_jump_is_named_as_the_isp_gain(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        for index in range(30, 60):
            builder.ae(index, display_gain_ev=1.0)
        text = self.kinds(builder)["exposure_brightness_jump"][0]["text"]
        self.assertIn("изменилась только остаточная подтяжка ISP", text)

    def test_a_pair_without_the_same_frames_ae_record_is_not_judged(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        builder.request(2, 30, 27, exposure_ns=16_000_000, iso=100)
        builder.drop("ae_frame", 30)  # у кадра 30 нет подтяжки: подтяжка соседа к нему не примеряется, пара пропущена
        self.assertNotIn("exposure_brightness_jump", self.kinds(builder))

    def test_one_lost_stamp_is_one_finding_and_not_a_second_generic_event(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.lose_stamp(20)
        found = self.kinds(builder)
        self.assertEqual(len(found["exposure_stamp_lost_run"]), 1)
        self.assertEqual(found["exposure_stamp_lost_run"][0]["seq"], seq_of(20))
        self.assertNotIn("event:exposure_stamp_lost", found)

    def test_consecutive_lost_stamps_are_one_run_named_with_its_length(self) -> None:
        builder = ThreeAJournalBuilder()
        for index in (20, 21, 22):
            builder.lose_stamp(index)
        builder.lose_stamp(40)
        runs = self.kinds(builder)["exposure_stamp_lost_run"]
        self.assertEqual([(run["seq"], "на 3 кадрах подряд" in run["text"]) for run in runs], [(seq_of(20), True), (seq_of(40), False)])

    def test_lost_stamps_are_found_from_base_events_with_the_layer_off(self) -> None:
        builder = ThreeAJournalBuilder(layers=())
        builder.lose_stamp(20)
        runs = self.kinds(builder)["exposure_stamp_lost_run"]
        self.assertEqual((len(runs), runs[0]["seq"]), (1, seq_of(20)))

    def test_exposure_checks_are_silent_when_the_layer_is_off(self) -> None:
        builder = ThreeAJournalBuilder(layers=())
        builder.request(1, 0, None, exposure_ns=8_000_000, iso=100)
        for index in range(30, 60):
            builder.applied(index, exposure_ns=16_000_000)
        self.assertEqual({kind for kind in self.kinds(builder) if kind.startswith("exposure_")}, set())

    def test_lane_loss_is_a_finding_and_the_report_warns(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.lane_loss(25, count=7)
        found = self.kinds(builder)["three_a_lane_records_lost"]
        self.assertEqual(len(found), 1)
        self.assertIn("потеряла 7 записей", found[0]["text"])
        warnings = self.tool_json(builder, "exposure")["warnings"]
        self.assertTrue(any("three_a потеряла 7 записей" in warning for warning in warnings))


class ExposureAtTests(ThreeAToolMixin, base.JournalTestCase):
    def at(self, builder: ThreeAJournalBuilder, index: int) -> dict:
        journal = self.write(builder)
        code, out, err = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(index) / 1e6:.6f}", "--json"])
        self.assertEqual(code, 0, err + out)
        return json.loads(out)["records"]["exposure"]

    def test_the_frame_shows_its_request_chain_and_the_mismatch(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        builder.applied(35, iso=50)
        section = self.at(builder, 35)
        self.assertEqual(section["exposure_frame"]["ticket"], 2)
        self.assertEqual((section["chain"]["ticket"], section["chain"]["latency_frames"]), (2, 8))
        self.assertEqual((section["mismatch"]["requested_iso"], section["mismatch"]["applied_iso"]), (100, 50))
        self.assertEqual(section["applied"]["iso"], 50)
        self.assertEqual(section["proposal_in_force"]["review"]["verdict"], "accepted_replanned", "последнее опубликованное предложение — по замеру кадра 20")

    def test_a_measured_frame_shows_its_metering(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.metering(20, scene=-4.5)
        section = self.at(builder, 20)
        self.assertEqual(section["metering"]["measurement"]["scene_log2_luminance"], -4.5)
        self.assertIsNone(self.at(builder, 21)["metering"])

    def test_text_names_the_request_and_the_layer_off_case(self) -> None:
        builder = ThreeAJournalBuilder()
        two_requests(builder)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(35) / 1e6:.6f}"])
        self.assertIn("запрос #2: выдержка 8.000 мс, ISO 100, источник auto", out)
        self.assertIn("задержка 8 кадров (frame_number)", out)
        off = ThreeAJournalBuilder(layers=())
        code, out, _ = base.run_tool(["at", str(self.write(off, name="off.journal.jsonl")), "--file-time", f"{base.file_pts_us(35) / 1e6:.6f}"])
        self.assertIn("Exposure: слой exposure выключен", out)

    def test_a_ticket_without_a_request_record_is_said_not_invented(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.request(5, 0, None)
        journal = builder.write(self.directory / "x.journal.jsonl")
        lines = [json.loads(line) for line in journal.read_text().splitlines()]
        kept = [line for line in lines if line.get("k") != "ae_request"]  # запись запроса потеряна полосой
        journal.write_text("\n".join(json.dumps(line) for line in kept) + "\n", encoding="utf-8")
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(10) / 1e6:.6f}"])
        self.assertIn("записи ae_request с этим номером в журнале нет", out)


class AeTilesTests(ThreeAToolMixin, base.JournalTestCase):
    def test_zones_command_reads_the_automatic_grid_without_changes(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.ae_tiles(20, [7 * zone for zone in range(32 * 24)])
        journal = self.write(builder)
        code, out, err = base.run_tool(["zones", str(journal), "--stage", "ae_tiles", "--field", "sum_g", "--seq", str(seq_of(20)), "--json"])
        self.assertEqual(code, 0, err + out)
        result = json.loads(out)
        self.assertEqual((result["grid"], result["group"]), ([32, 24], [1, 1]))
        self.assertEqual([zone["raw"] for zone in result["zones"]], [7 * zone for zone in range(768)], "числа по зонам те же, что записаны в плитках")
        self.assertEqual(result["zones"][33]["rect"], [5, 4, 10, 8], "прямоугольник зоны (колонка 1, строка 1) — по формуле сводок")

    def test_the_summary_counts_tiles_and_the_stage_is_not_unknown(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.ae_tiles(20, [1] * 768)
        code, out, _ = base.run_tool(["summary", str(self.write(builder)), "--json"])
        payload = json.loads(out)
        self.assertEqual(payload["three_a"]["ae_tiles_summaries"], 1)
        self.assertEqual(payload["shader_summaries"], {"ae_tiles": 1})


if __name__ == "__main__":
    unittest.main()
