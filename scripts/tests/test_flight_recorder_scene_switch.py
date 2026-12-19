"""Тесты смены и конца потока посреди сцены: ``scene_stream_changed`` и ``scene_stream_ended`` в ``summary``, ``anomalies``,
``at --seq`` и ``scene-reconcile``.

Результат, а не вызов: каждый тест проверяет текст, ``--json`` или код выхода и падает, если убрать проверку, которую он закрепляет.
Журнал строит ``SceneJournalBuilder`` из ``test_flight_recorder_scene`` (с паузой на стыке потоков: кадры нового потока приходят позже).
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from test_flight_recorder_scene import (  # noqa: E402
    FIRST_SEQUENCE,
    PERIOD_NS,
    SceneJournalBuilder,
    SceneTestCase,
    camera_frame,
    write_scene_directory,
)

# Раскладка сцены с двумя переворотами (кадры 120..179, всего 60).
FIRST_LAST_SEQ, FIRST_DISCARDED, FIRST_UNANSWERED, FIRST_NEW_SEQ = 139, 140, 141, 142
SECOND_LAST_SEQ, SECOND_UNANSWERED, SECOND_NEW_SEQ = 159, (160, 161), 162
FIRST_PAUSE_NS = 450_000_000
SECOND_PAUSE_NS = -10_000_000  # новая камера отдала кадр чуть РАНЬШЕ последнего кадра прежней
NOT_IN_SCENE = {FIRST_DISCARDED, FIRST_UNANSWERED, *SECOND_UNANSWERED}


def two_flips_builder(*, second_cause: str = "camera_switched", with_events: bool = True) -> SceneJournalBuilder:
    """Сцена с двумя переворотами. Первый: кадр 140 выброшен очередью, 141 не дождался ответа камеры, пауза 450 мс.
    Второй: кадры 160, 161 не дождались ответа, пауза -10 мс (обмен с тёплой камерой)."""
    builder = SceneJournalBuilder(frame_count=60)
    for number in (FIRST_UNANSWERED, *SECOND_UNANSWERED):
        builder.drop_frame_record(number)
    builder.shift_frames_from(FIRST_NEW_SEQ, FIRST_PAUSE_NS - (FIRST_NEW_SEQ - FIRST_LAST_SEQ) * PERIOD_NS)
    builder.shift_frames_from(SECOND_NEW_SEQ, SECOND_PAUSE_NS - (SECOND_NEW_SEQ - SECOND_LAST_SEQ) * PERIOD_NS)
    if with_events:
        builder.frames_discarded(FIRST_DISCARDED, FIRST_DISCARDED)
        builder.stream_changed(last_seq=FIRST_LAST_SEQ, seq=FIRST_NEW_SEQ, camera="1", discarded=1)
        builder.stream_changed(last_seq=SECOND_LAST_SEQ, seq=SECOND_NEW_SEQ, camera="0", cause=second_cause)
    builder.end("stopped", FIRST_SEQUENCE + 59)
    return builder


def scene_sequences(builder: SceneJournalBuilder) -> list[int]:
    return [FIRST_SEQUENCE + index for index in range(builder.frame_count) if FIRST_SEQUENCE + index not in NOT_IN_SCENE]


def manifest_segments(*causes: str | None, extra: bool = True) -> list[dict]:
    """Сегменты ``series.json``: открытие потока, по сегменту ``stream_changed`` на каждую причину и (``extra``) чужие сегменты —
    второй камеры, ``resumed`` и ``file_size_limit``, которые проверка не должна считать сменами основного потока."""
    segments = [{"segment": {"stream": "main", "number": 0}, "run": 0, "opening": {"kind": "stream_opened"}}]
    for number, cause in enumerate(causes, start=1):
        opening: dict = {"kind": "stream_changed"}
        if cause is not None:
            opening["cause"] = {"kind": cause}
        segments.append({"segment": {"stream": "main", "number": number}, "run": number, "opening": opening})
    if extra:
        number = len(causes) + 1
        segments += [
            {"segment": {"stream": "main", "number": number}, "run": number - 1, "opening": {"kind": "resumed"}},
            {"segment": {"stream": "main", "number": number + 1}, "run": number - 1, "opening": {"kind": "file_size_limit"}},
            {"segment": {"stream": "secondary", "number": 0}, "run": 0, "opening": {"kind": "stream_opened"}},
            {"segment": {"stream": "secondary", "number": 1}, "run": 1, "opening": {"kind": "stream_changed", "cause": {"kind": "camera_switched"}}},
        ]
    return segments


def summary_scene(case: SceneTestCase, builder: SceneJournalBuilder) -> dict:
    code, out, _ = base.run_tool(["summary", str(case.scene_journal(builder)), "--json"])
    case.assertEqual(code, 0)
    return json.loads(out)["scene"]


class StreamSwitchSummaryTests(SceneTestCase):
    def test_every_switch_is_one_russian_line_with_time_cause_camera_pause_discarded_and_unanswered(self) -> None:
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(two_flips_builder()))])
        self.assertEqual(code, 0)
        lines = [line for line in out.split("\n") if line.startswith("  Смена потока:")]
        self.assertEqual(len(lines), 2, out)
        self.assertEqual(
            lines[0],
            "  Смена потока: основной поток сменился на 0.77 с от начала сцены: камера другая (переворот или смена объектива); новая камера 1; "
            "кадры seq 139 -> 142; пауза между кадрами 450.0 мс; выброшено кадров 1; не дождались ответа камеры 1",
        )
        self.assertIn("новая камера 0; кадры seq 159 -> 162; пауза между кадрами -10.0 мс (камеры шли одновременно); выброшено кадров 0; не дождались ответа камеры 2", lines[1])

    def test_summary_json_carries_the_same_switches_with_numbers(self) -> None:
        first, second = summary_scene(self, two_flips_builder())["stream_changes"]
        self.assertEqual(
            (first["stream"], first["cause"], first["camera"], first["last_seq"], first["seq"], first["discarded"]),
            ("main", "camera_switched", "1", FIRST_LAST_SEQ, FIRST_NEW_SEQ, 1),
        )
        self.assertAlmostEqual(first["pause_ms"], 450.0)
        self.assertEqual((first["unanswered_frames"], first["unanswered_numbers"]), (1, [FIRST_UNANSWERED]))
        self.assertEqual(first["sensor_ns"] - first["last_sensor_ns"], FIRST_PAUSE_NS)
        self.assertAlmostEqual(second["pause_ms"], -10.0, msg="отрицательная пауза — не ошибка")
        self.assertEqual((second["unanswered_frames"], second["unanswered_numbers"]), (2, list(SECOND_UNANSWERED)))
        self.assertGreater(second["at_s"], first["at_s"])

    def test_a_restart_of_the_same_camera_is_named_differently_from_a_camera_switch(self) -> None:
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(two_flips_builder(second_cause="stream_restarted")))])
        self.assertEqual(code, 0)
        self.assertIn("поток пересобран, камера та же; новая камера 0", out)
        self.assertEqual(out.count("камера другая (переворот или смена объектива)"), 1)

    def test_missing_fields_are_na_not_a_crash(self) -> None:
        builder = SceneJournalBuilder()
        builder.stream_changed(last_seq=FIRST_SEQUENCE + 9, seq=FIRST_SEQUENCE + 10, camera=None, discarded=None, last_sensor_ns=None, cause=None)
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder))])
        self.assertEqual(code, 0)
        self.assertIn("причина н/д; новая камера н/д; кадры seq 129 -> 130; пауза между кадрами н/д; выброшено кадров н/д; не дождались ответа камеры 0", out)

    def test_the_end_of_the_second_camera_is_named_and_a_stream_that_gave_no_frames_says_so(self) -> None:
        builder = SceneJournalBuilder()
        builder.stream_ended(last_seq=FIRST_SEQUENCE + 5)
        builder.stream_ended(last_seq=None)
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder))])
        self.assertEqual(code, 0)
        ends = [line for line in out.split("\n") if line.startswith("  Конец потока:")]
        self.assertEqual(len(ends), 2, out)
        self.assertIn("второй поток кончился на", ends[0])
        self.assertIn("последний записанный кадр seq=125; сцена идёт дальше одной основной камерой", ends[0])
        self.assertIn("кадров не дал; сцена идёт дальше одной основной камерой", ends[1])
        scene = summary_scene(self, builder)
        self.assertEqual([end["last_seq"] for end in scene["stream_ends"]], [FIRST_SEQUENCE + 5, None])

    def test_a_return_of_the_second_camera_is_a_change_of_the_secondary_stream(self) -> None:
        builder = SceneJournalBuilder()
        builder.stream_ended(last_seq=FIRST_SEQUENCE + 5)
        builder.stream_changed(last_seq=FIRST_SEQUENCE + 5, seq=FIRST_SEQUENCE + 20, stream="secondary", camera="2")
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder))])
        self.assertEqual(code, 0)
        self.assertIn("второй поток сменился на", out)

    def test_a_journal_without_the_events_prints_exactly_the_old_scene_block_and_empty_json_lists(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder))])
        self.assertEqual(code, 0)
        self.assertNotIn("Смена потока", out)
        self.assertNotIn("Конец потока", out)
        from flight_recorder_scene import render_scene_lines, scene_summary
        from flight_recorder_log import read_journal

        expected = render_scene_lines(scene_summary(read_journal(self.scene_journal(builder))))
        lines = out.split("\n")
        start = lines.index(expected[0])
        self.assertEqual(lines[start:start + len(expected)], expected, "строки сцены те же, что до новых событий")
        scene = summary_scene(self, builder)
        self.assertEqual((scene["stream_changes"], scene["stream_ends"]), ([], []))


class StreamSwitchAnomalyTests(SceneTestCase):
    def anomalies(self, builder: SceneJournalBuilder) -> dict:
        code, out, _ = base.run_tool(["anomalies", str(self.scene_journal(builder)), "--limit", "0", "--json"])
        self.assertEqual(code, 0)
        return json.loads(out)

    def test_without_the_event_the_pause_and_the_numbers_of_a_switch_are_found_as_gaps(self) -> None:
        by_kind = self.anomalies(two_flips_builder(with_events=False))["by_kind"]
        self.assertEqual(by_kind.get("seq_gap"), 2, "кадры 141 и 160, 161 в журнале не записаны: два разрыва номеров")
        self.assertEqual(by_kind.get("sensor_gap"), 1, "пауза 450 мс — разрыв времени сенсора; отрицательная паузой не считается")

    def test_with_the_events_neither_the_switches_nor_their_gaps_are_anomalies(self) -> None:
        report = self.anomalies(two_flips_builder())
        self.assertEqual(report["by_kind"], {}, report["anomalies"])

    def test_a_gap_away_from_the_junction_is_still_found_in_a_scene_with_switches(self) -> None:
        builder = two_flips_builder()
        builder.drop_frame_record(FIRST_SEQUENCE + 5)
        by_kind = self.anomalies(builder)["by_kind"]
        self.assertEqual(by_kind, {"seq_gap": 1, "sensor_gap": 1})

    def test_the_event_explains_only_its_own_junction(self) -> None:
        # Событие стоит на стыке 139 -> 142, а пропал кадр до стыка: 137 нет, разрыв 136 -> 138 не объяснён событием.
        builder = two_flips_builder()
        builder.drop_frame_record(137)
        found = self.anomalies(builder)["anomalies"]
        self.assertEqual([(a["kind"], a["text"]) for a in found if a["kind"] == "seq_gap"], [("seq_gap", "разрыв seq: 136 -> 138 (seq 137..137 нет)")])

    def test_the_event_does_not_explain_a_gap_that_starts_before_the_last_recorded_frame(self) -> None:
        # Журнал потерял записи кадров 139 и 140: пара 138 -> 142 кончается на стыке, но начинается раньше last_seq=139.
        builder = two_flips_builder()
        builder.drop_frame_record(FIRST_LAST_SEQ)
        builder.drop_frame_record(FIRST_DISCARDED)
        found = [a for a in self.anomalies(builder)["anomalies"] if a["kind"] == "seq_gap"]
        self.assertEqual([a["text"] for a in found], ["разрыв seq: 138 -> 142 (seq 139..141 нет)"])

    def test_a_secondary_stream_event_does_not_explain_a_gap_of_the_main_frames(self) -> None:
        builder = two_flips_builder(with_events=False)
        builder.stream_changed(last_seq=FIRST_LAST_SEQ, seq=FIRST_NEW_SEQ, stream="secondary")
        by_kind = self.anomalies(builder)["by_kind"]
        self.assertEqual(by_kind.get("seq_gap"), 2, "у второй камеры номера свои: основной разрыв остаётся находкой")

    def test_the_end_of_the_second_stream_is_not_an_anomaly(self) -> None:
        builder = SceneJournalBuilder()
        builder.stream_ended()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        self.assertEqual(self.anomalies(builder)["by_kind"], {})


class StreamSwitchAtTests(SceneTestCase):
    def test_at_the_first_frame_of_the_new_stream_names_the_switch_as_a_record_about_this_frame(self) -> None:
        path = str(self.scene_journal(two_flips_builder()))
        code, out, _ = base.run_tool(["at", path, "--seq", str(FIRST_NEW_SEQ), "--json"])
        self.assertEqual(code, 0)
        events = {entry["event"]: entry for entry in json.loads(out)["window"]["events"]}
        self.assertTrue(events["scene_stream_changed"]["linked_to_frame"])
        self.assertEqual(events["scene_stream_changed"]["last_seq"], FIRST_LAST_SEQ)
        code, text, _ = base.run_tool(["at", path, "--seq", str(FIRST_NEW_SEQ)])
        self.assertIn("event:scene_stream_changed", text)

    def test_at_an_unanswered_number_says_the_camera_never_answered_it(self) -> None:
        path = str(self.scene_journal(two_flips_builder()))
        code, out, _ = base.run_tool(["at", path, "--seq", str(FIRST_UNANSWERED), "--json"])
        self.assertEqual(code, 1)
        [problem] = json.loads(out)["problems"]
        self.assertIn(f"seq={FIRST_UNANSWERED}", problem)
        self.assertIn("не дождался ответа камеры", problem)
        self.assertIn(f"seq {FIRST_LAST_SEQ} -> {FIRST_NEW_SEQ}", problem)

    def test_at_a_discarded_number_is_not_called_unanswered(self) -> None:
        # Выброшенный кадр в журнале есть (его записала камера): ``at`` его находит, объяснение «не дождался» ему не нужно.
        path = str(self.scene_journal(two_flips_builder()))
        code, out, _ = base.run_tool(["at", path, "--seq", str(FIRST_DISCARDED), "--json"])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)["problems"], [])

    def test_at_a_number_that_is_missing_without_a_switch_keeps_the_old_message(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, out, _ = base.run_tool(["at", str(self.scene_journal(builder)), "--seq", "9999", "--json"])
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["problems"], ["в журнале нет кадра камеры с seq=9999 (записи camera_frame нет)"])


class StreamSwitchReconcileTests(SceneTestCase):
    def reconcile(self, builder: SceneJournalBuilder, sequences: list[int] | None = None, *, segments: list | None = None) -> tuple[int, dict, str]:
        """Сверка по сцене с двумя переворотами: ``segments`` — сегменты манифеста (по умолчанию согласованные с журналом)."""
        journal = self.scene_journal(builder)
        causes = ("camera_switched", "camera_switched") if segments is None else None
        scene = write_scene_directory(self.directory / "scene", scene_sequences(builder) if sequences is None else sequences,
                                      segments=manifest_segments(*causes) if segments is None else segments)
        code, out, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene), "--json"])
        result = json.loads(out)
        _, text, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene)])
        return code, result, text

    def test_two_switches_are_an_explained_gap_with_code_0_and_a_reference_block(self) -> None:
        code, result, text = self.reconcile(two_flips_builder())
        self.assertEqual(code, 0, result)
        self.assertTrue(result["ok"])
        self.assertEqual(result["problems"], [])
        self.assertEqual([change["unanswered_numbers"] for change in result["stream_changes"]], [[FIRST_UNANSWERED], list(SECOND_UNANSWERED)])
        self.assertEqual([row["seq"] for row in result["discarded_on_stream_change"]], [FIRST_DISCARDED])
        self.assertIn("Справка: смены камеры посреди сцены (2) — названный пропуск, а не расхождение:", text)
        self.assertIn("  1) основной поток сменился на 0.77 с от начала сцены", text)
        self.assertIn(f"  1) номера, не дождавшиеся ответа камеры (записи camera_frame по ним нет): {FIRST_UNANSWERED}", text)
        self.assertIn("  2) номера, не дождавшиеся ответа камеры (записи camera_frame по ним нет): 160, 161", text)
        self.assertNotIn("РАСХОЖДЕНИЕ", text)
        self.assertNotIn("ПРОБЛЕМА", text)

    def test_a_scene_without_switches_prints_no_new_block(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        journal = self.scene_journal(builder)
        scene = write_scene_directory(self.directory / "scene", [FIRST_SEQUENCE + index for index in range(40)])
        code, out, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene)])
        self.assertEqual(code, 0)
        lines = out.strip().split("\n")
        self.assertEqual(lines[1], "Сошлось один к одному.")
        self.assertEqual([line for line in lines if line.startswith("Справка")], [], "для сцены без смен новых строк нет")
        code, out, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene), "--json"])
        result = json.loads(out)
        self.assertEqual((result["stream_changes"], result["stream_ends"], result["stream_change_notes"]), ([], [], []))

    # ---- проверка 1: кадры last_seq и seq события есть в сцене ----

    def test_check_1_the_last_frame_of_the_old_stream_must_be_in_the_scene(self) -> None:
        builder = two_flips_builder()
        builder.drop_frame_record(FIRST_LAST_SEQ)  # кадра нет ни в журнале, ни в сцене: другие сверки молчат
        sequences = [seq for seq in scene_sequences(builder) if seq != FIRST_LAST_SEQ]
        code, result, text = self.reconcile(builder, sequences)
        self.assertEqual(code, 1)
        self.assertEqual(result["problems"], [f"смена потока №1 (основной): кадр last_seq={FIRST_LAST_SEQ} из события scene_stream_changed отсутствует в сцене"])
        self.assertIn(f"ПРОБЛЕМА: смена потока №1 (основной): кадр last_seq={FIRST_LAST_SEQ}", text)

    def test_check_1_the_first_frame_of_the_new_stream_must_be_in_the_scene(self) -> None:
        builder = two_flips_builder()
        builder.drop_frame_record(SECOND_NEW_SEQ)
        sequences = [seq for seq in scene_sequences(builder) if seq != SECOND_NEW_SEQ]
        code, result, _ = self.reconcile(builder, sequences)
        self.assertEqual(code, 1)
        self.assertEqual(result["problems"], [f"смена потока №2 (основной): кадр seq={SECOND_NEW_SEQ} из события scene_stream_changed отсутствует в сцене"])

    # ---- проверка 2: между last_seq и seq в сцене кадров нет ----

    def test_check_2_a_scene_frame_strictly_between_last_seq_and_seq_is_a_contradiction(self) -> None:
        builder = two_flips_builder()
        # Номер 141 «не дождался ответа», но записан и в сцену, и в журнал: другие сверки сойдутся, противоречие видит только эта.
        builder.records.append({**camera_frame(FIRST_UNANSWERED)})
        sequences = sorted([*scene_sequences(builder), FIRST_UNANSWERED])
        code, result, text = self.reconcile(builder, sequences)
        self.assertEqual(code, 1)
        self.assertEqual(result["missing_in_scene"], [])
        self.assertEqual(result["missing_in_journal"], [])
        [problem] = result["problems"]
        self.assertIn(f"между last_seq={FIRST_LAST_SEQ} и seq={FIRST_NEW_SEQ}: {FIRST_UNANSWERED}", problem)
        self.assertIn("ПРОБЛЕМА: смена потока №1", text)

    def test_check_2_the_boundary_frames_themselves_are_not_between(self) -> None:
        code, result, _ = self.reconcile(two_flips_builder())
        self.assertEqual(code, 0, "кадры last_seq и seq лежат в сцене, строго между них пусто")
        self.assertEqual(result["problems"], [])

    def test_a_frame_between_with_a_journal_record_but_neither_discarded_nor_in_the_scene_stays_unexplained(self) -> None:
        # Событие не должно «объяснять» всё подряд: у номера 141 есть запись camera_frame, выброшенным он не назван, в сцене нет.
        builder = two_flips_builder()
        builder.records.append(camera_frame(FIRST_UNANSWERED))
        code, result, _ = self.reconcile(builder)
        self.assertEqual(code, 1)
        self.assertEqual(result["missing_in_scene"], [{"seq": FIRST_UNANSWERED, "reason": None}])

    # ---- проверка 3: сегменты stream_changed манифеста против событий ----

    def test_check_3_the_number_of_main_switches_must_match_the_manifest(self) -> None:
        builder = two_flips_builder()
        code, result, text = self.reconcile(builder, segments=manifest_segments("camera_switched"))
        self.assertEqual(code, 1)
        [problem] = result["problems"]
        self.assertIn("число смен основного потока не совпало", problem)
        self.assertIn("в series.json сегментов stream_changed 1", problem)
        self.assertIn("в журнале событий scene_stream_changed 2", problem)
        self.assertIn("ПРОБЛЕМА: число смен основного потока не совпало", text)
        code, result, _ = self.reconcile(builder, segments=manifest_segments("camera_switched", "camera_switched", "camera_switched"))
        self.assertEqual(code, 1)
        self.assertIn("сегментов stream_changed 3", result["problems"][0])

    def test_check_3_the_cause_of_every_main_switch_must_match_the_manifest(self) -> None:
        builder = two_flips_builder(second_cause="stream_restarted")
        code, result, _ = self.reconcile(builder, segments=manifest_segments("camera_switched", "camera_switched"))
        self.assertEqual(code, 1)
        self.assertEqual(result["problems"], ["причина смены основного потока №2 не совпала: в series.json 'camera_switched', в журнале 'stream_restarted'"])
        code, result, _ = self.reconcile(builder, segments=manifest_segments("camera_switched", "stream_restarted"))
        self.assertEqual(code, 0, result)

    def test_check_3_segments_of_other_kinds_and_of_the_second_camera_are_not_main_switches(self) -> None:
        code, result, _ = self.reconcile(two_flips_builder(), segments=manifest_segments("camera_switched", "camera_switched", extra=True))
        self.assertEqual(code, 0, result)
        self.assertEqual(result["problems"], [])

    def test_check_3_an_old_scene_without_the_event_gets_a_note_not_a_failure(self) -> None:
        builder = two_flips_builder(with_events=False)
        builder.records = [r for r in builder.records if not (r["k"] == "event" and r["event"] == "scene_stream_changed")]
        code, result, text = self.reconcile(builder, segments=manifest_segments("camera_switched", "camera_switched"))
        # Без событий кадры 140 и 141, 160 и 161 не названы никем: сверка кадров сама даст расхождения — но не проверка смен.
        self.assertTrue(all("смен" not in problem for problem in result["problems"]), result["problems"])
        self.assertEqual(
            result["stream_change_notes"],
            ["журнал снят до события scene_stream_changed: в series.json смен основного потока 2, события в журнале нет, число и причины сверить нечем"],
        )
        self.assertIn("Справка: журнал снят до события scene_stream_changed", text)

    def test_check_3_one_event_of_any_stream_turns_the_strict_comparison_on(self) -> None:
        # Событие только второй камеры в журнале есть, а две смены основного потока из манифеста им не объяснены: это уже проблема.
        builder = two_flips_builder(with_events=False)
        builder.stream_changed(last_seq=FIRST_LAST_SEQ, seq=FIRST_NEW_SEQ, stream="secondary")
        code, result, _ = self.reconcile(builder, segments=manifest_segments("camera_switched", "camera_switched"))
        self.assertEqual(code, 1)
        self.assertTrue(any("число смен основного потока не совпало" in problem for problem in result["problems"]), result["problems"])
        self.assertEqual(result["stream_change_notes"], [])

    def test_check_3_is_skipped_with_a_note_when_the_manifest_cannot_be_read(self) -> None:
        builder = two_flips_builder()
        journal = self.scene_journal(builder)
        scene = write_scene_directory(self.directory / "scene", scene_sequences(builder))  # манифест без списка сегментов
        code, out, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene), "--json"])
        result = json.loads(out)
        self.assertEqual(code, 0, result)
        self.assertEqual(len(result["stream_change_notes"]), 1)
        self.assertIn("не сверены", result["stream_change_notes"][0])
        (scene / "series.json").write_text("{не json", encoding="utf-8")
        code, out, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene), "--json"])
        self.assertEqual(code, 0, "нечитаемый series.json пропускает проверку 3, как проверку номера сцены")
        self.assertIn("не сверены", json.loads(out)["stream_change_notes"][0])

    def test_a_secondary_stream_change_is_reference_only_and_does_not_touch_main_frames(self) -> None:
        builder = SceneJournalBuilder()
        builder.stream_changed(last_seq=FIRST_SEQUENCE + 5, seq=999_999, stream="secondary", camera="2")  # номера второй камеры свои
        builder.stream_ended(last_seq=FIRST_SEQUENCE + 7)
        builder.end("stopped", FIRST_SEQUENCE + 39)
        sequences = [FIRST_SEQUENCE + index for index in range(40)]
        code, result, text = self.reconcile(builder, sequences, segments=manifest_segments(extra=True))
        self.assertEqual(code, 0, result)
        self.assertEqual([change["stream"] for change in result["stream_changes"]], ["secondary"])
        self.assertEqual([end["stream"] for end in result["stream_ends"]], ["secondary"])
        self.assertIn("второй поток кончился на", text)


class LossThenSwitchTests(SceneTestCase):
    """Рекордер потерял кадр 144, и тут же сменилась камера: кадры 140..143 выброшены из очереди, сцена кончилась на 139."""

    LAST_RECORDED, FIRST_GONE, LAST_GONE, LOST = 139, 140, 143, 144

    def builder(self) -> SceneJournalBuilder:
        builder = SceneJournalBuilder(frame_count=25)
        builder.frame_not_recorded(self.LOST)
        builder.frames_discarded(self.FIRST_GONE, self.LAST_GONE)
        builder.end("recorder_lost", self.LAST_RECORDED)
        return builder

    def test_summary_does_not_claim_that_the_scene_went_on(self) -> None:
        journal = self.scene_journal(self.builder())
        _, text, _ = base.run_tool(["summary", str(journal)])
        line = next(line for line in text.split("\n") if "Смена потока выбросила" in line)
        self.assertIn("4 кадров seq=140..143", line)
        self.assertIn("дальше сцены нет", line)
        self.assertNotIn("сцена продолжается", line)
        self.assertEqual([gap["scene_continued"] for gap in summary_scene(self, self.builder())["frames_discarded"]], [False])
        self.assertEqual([gap["scene_continued"] for gap in summary_scene(self, two_flips_builder())["frames_discarded"]], [True])

    def test_reconcile_names_every_missing_frame_and_invents_no_switch(self) -> None:
        journal = self.scene_journal(self.builder())
        scene = write_scene_directory(self.directory / "scene", list(range(FIRST_SEQUENCE, self.LAST_RECORDED + 1)), segments=manifest_segments(extra=False))
        code, out, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene), "--json"])
        result = json.loads(out)
        self.assertEqual(code, 1, "потеря рекордера — расхождение, как и раньше")
        self.assertEqual(result["problems"], [], "сегмента смены нет, и это не противоречие")
        self.assertEqual([row["seq"] for row in result["discarded_on_stream_change"]], [140, 141, 142, 143])
        self.assertEqual([row["seq"] for row in result["missing_in_scene"]], [self.LOST])
        self.assertIn("queue_overflow", result["missing_in_scene"][0]["reason"])
        _, text, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene)])
        self.assertIn("сцена на этом кончилась", text)
        self.assertNotIn("сцена на смене продолжилась", text)
        self.assertNotIn("необъяснённое", text)


if __name__ == "__main__":
    unittest.main()
