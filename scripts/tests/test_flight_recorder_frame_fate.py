"""Тесты sim-04d: судьба кадра, ``frame_discarded`` и ``stop_tail_timeout`` в ``anomalies``, ``summary``, ``at`` и ``lost``.

Результат, а не вызов: каждый тест проверяет то, что инструмент печатает человеку (номера кадров в пунктах аномалий, строки
сводки, код выхода), и падает, если убрать проверку, которую закрепляет. Журнал видео строит ``JournalBuilder`` (шаг на каждый кадр),
сбой подкладывается удалением записи; запись видео задаёт ``add_recording`` (действия ``record_start`` / ``record_stop`` с границами).
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from test_flight_recorder_scene import FIRST_SEQUENCE, SceneJournalBuilder, SceneTestCase, camera_frame  # noqa: E402

MS = 1_000_000
KIND_FATE = "frame_without_fate"


def seq_of(index: int) -> int:
    """Номер кадра с индексом ``index`` в журнале ``JournalBuilder``."""
    return base.FIRST_SEQ + index


def add_action(builder: base.JournalBuilder, name: str, boundary_ns: int, *, with_boundary: bool = True) -> None:
    record = {"k": "action", "t": boundary_ns + 9_000, "action": name}
    if with_boundary:
        record["boundary_ns"] = boundary_ns
    builder.records.append(record)


def add_recording(
    builder: base.JournalBuilder, first: int = 5, last: int = 54, *, pauses: tuple[tuple[int, int], ...] = (), stop: bool = True,
    with_boundary: bool = True,
) -> None:
    """Запись видео: в файл идут кадры ``first..last``; ``pauses`` — пары (кадр, с которого пауза; кадр, с которого запись продолжилась)."""
    add_action(builder, "record_start", builder.sensor_ns(first) - MS, with_boundary=with_boundary)
    for paused_at, resumed_at in pauses:
        add_action(builder, "record_pause", builder.sensor_ns(paused_at) - MS, with_boundary=with_boundary)
        add_action(builder, "record_resume", builder.sensor_ns(resumed_at) - MS, with_boundary=with_boundary)
    if stop:
        add_action(builder, "record_stop", builder.sensor_ns(last) + MS, with_boundary=with_boundary)


def event(builder: base.JournalBuilder, index: int, name: str, **fields) -> None:
    builder.records.append({"k": "event", "t": builder.sensor_ns(index) + 6 * MS, "event": name, **fields})


def anomalies_of_kind(case: base.JournalTestCase, builder: base.JournalBuilder, kind: str) -> list[dict]:
    found, _ = case.anomalies(builder)
    return [anomaly for anomaly in found if anomaly["kind"] == kind]


class FramesWithoutFateTests(base.JournalTestCase):
    def test_a_clean_recording_has_no_frames_without_fate(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder)
        self.assertEqual(anomalies_of_kind(self, builder, KIND_FATE), [])

    def test_missing_steps_are_found_and_consecutive_numbers_are_one_item_with_range_and_time(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder)
        for index in (10, 11, 12, 30):
            builder.remove("video_step", index)
        found = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertEqual([item["seq"] for item in found], [seq_of(10), seq_of(30)])
        self.assertIn(f"seq {seq_of(10)}..{seq_of(12)} (3 шт.)", found[0]["text"])
        self.assertIn(f"sensor_ns {builder.sensor_ns(10)}..{builder.sensor_ns(12)}", found[0]["text"])
        self.assertIn("j+", found[0]["text"], "в пункте названо время журнала")
        self.assertEqual(found[0]["sensor_ns"], builder.sensor_ns(10))
        self.assertIn(f"кадр без судьбы: seq {seq_of(30)}", found[1]["text"])

    def test_a_loss_by_seq_by_sensor_time_or_a_discard_is_a_fate(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder)
        for index in (10, 20, 30, 40):
            builder.remove("video_step", index)
        event(builder, 10, "frame_lost", reason="queue_overflow", seq=seq_of(10))
        event(builder, 20, "frame_lost", reason="encoder_busy", sensor_ns=builder.sensor_ns(20))  # потеря без seq: по времени сенсора
        event(builder, 30, "frame_discarded", seq=seq_of(30), sensor_ns=builder.sensor_ns(30), place="video_intake", cause="path_closed")
        found = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertEqual([item["seq"] for item in found], [seq_of(40)], "судьбы нет только у кадра 40")

    def test_a_discard_named_only_by_seq_or_only_by_sensor_time_is_a_fate(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder)
        for index in (10, 20, 30):
            builder.remove("video_step", index)
        event(builder, 10, "frame_discarded", seq=seq_of(10), place="video_intake", cause="path_closed")
        event(builder, 20, "frame_discarded", sensor_ns=builder.sensor_ns(20), place="video_intake", cause="path_closed")
        found = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertEqual([item["seq"] for item in found], [seq_of(30)])

    def test_a_loss_of_a_neighbour_does_not_hide_the_frame_without_fate(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder)
        builder.remove("video_step", 10)
        builder.remove("video_step", 11)
        event(builder, 10, "frame_lost", reason="queue_overflow", seq=seq_of(10))
        found = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertEqual([item["seq"] for item in found], [seq_of(11)])

    def test_frames_before_the_start_and_after_the_stop_boundary_are_not_judged(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder, first=10, last=40)
        for index in (3, 9, 41, 45):  # до границы старта и после границы стопа; шаги позже последнего кадра есть (кадры 46..59)
            builder.remove("video_step", index)
        builder.remove("video_step", 20)
        found = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertEqual([item["seq"] for item in found], [seq_of(20)])

    def test_the_frame_on_the_start_boundary_is_judged_and_the_one_before_it_is_not(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder, first=10, last=40)
        builder.remove("video_step", 9)
        builder.remove("video_step", 10)
        found = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertEqual([item["seq"] for item in found], [seq_of(10)])

    def test_a_paused_interval_is_not_judged_and_the_same_frames_outside_a_pause_are(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder, pauses=((20, 30),))
        for index in (22, 25, 35):
            builder.remove("video_step", index)
        found = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertEqual([item["seq"] for item in found], [seq_of(35)], "кадры 22 и 25 в паузе, 35 после возобновления")

    def test_the_tail_after_the_last_video_step_is_not_an_anomaly_but_a_hole_before_it_is(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder, stop=False)  # запись не закрыта: журнал оборван
        for index in (30, 57, 58, 59):
            builder.remove("video_step", index)
        found = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertEqual([item["seq"] for item in found], [seq_of(30)], "хвост 57..59 — кадры не успели дойти")

    def test_without_boundary_fields_the_time_of_the_action_is_the_boundary(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder, with_boundary=False)
        builder.remove("video_step", 20)
        builder.remove("video_step", 2)  # до старта
        found = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertEqual([item["seq"] for item in found], [seq_of(20)])

    def test_a_journal_without_a_recording_window_or_without_any_step_judges_nothing(self) -> None:
        builder = base.JournalBuilder()
        builder.remove("video_step", 20)  # окна записи нет вовсе
        self.assertEqual(anomalies_of_kind(self, builder, KIND_FATE), [])
        for index in range(base.FRAME_COUNT):
            if index != 20:
                builder.remove("video_step", index)
        add_recording(builder)  # окно есть, шагов нет совсем: точки отсчёта хвоста нет
        self.assertEqual(anomalies_of_kind(self, builder, KIND_FATE), [])

    def test_a_photo_during_the_recording_is_named_as_a_possible_cause(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder)
        builder.remove("video_step", 20)  # рядом с фото: кадр серии или вспышки видеопуть отпускает без шага
        builder.remove("video_step", 53)  # дальше полусекунды от фото
        builder.records.append({"k": "action", "t": builder.sensor_ns(20) + MS, "action": "photo_in_recording"})
        near, far = anomalies_of_kind(self, builder, KIND_FATE)
        self.assertIn("фото во время записи", near["text"])
        self.assertNotIn("фото", far["text"])


class SceneFramesWithoutFateTests(SceneTestCase):
    def scene_with_steps(self, skip: set[int]) -> SceneJournalBuilder:
        """Сцена, у каждого кадра которой есть шаг видео, кроме номеров ``skip``; конец сцены на кадре ``FIRST_SEQUENCE + 29``."""
        builder = SceneJournalBuilder()
        for index in range(builder.frame_count):
            seq = FIRST_SEQUENCE + index
            if seq not in skip:
                frame = camera_frame(seq)
                builder.records.append({"k": "video_step", "t": frame["t"] + 3 * MS, "seq": seq, "sensor_ns": frame["sensor_ns"], "slot": 0,
                                        "route": "direct", "wait_ns": 1, "cpu_ns": 1, "outcome": "submitted"})
        builder.end("stopped", FIRST_SEQUENCE + 29)
        return builder

    def fateless(self, builder: SceneJournalBuilder) -> list[dict]:
        code, out, _ = base.run_tool(["anomalies", str(self.scene_journal(builder)), "--limit", "0", "--json"])
        self.assertEqual(code, 0)
        return [item for item in json.loads(out)["anomalies"] if item["kind"] == KIND_FATE]

    def test_a_scene_with_a_step_for_every_frame_is_clean(self) -> None:
        self.assertEqual(self.fateless(self.scene_with_steps(set())), [])

    def test_a_frame_without_a_step_inside_the_scene_is_found_with_its_range(self) -> None:
        found = self.fateless(self.scene_with_steps({FIRST_SEQUENCE + 10, FIRST_SEQUENCE + 11, FIRST_SEQUENCE + 20}))
        self.assertEqual([item["seq"] for item in found], [FIRST_SEQUENCE + 10, FIRST_SEQUENCE + 20])
        self.assertIn(f"seq {FIRST_SEQUENCE + 10}..{FIRST_SEQUENCE + 11} (2 шт.)", found[0]["text"])

    def test_frames_before_the_first_scene_frame_and_after_the_end_of_the_scene_are_not_judged(self) -> None:
        # Предыстория (кадры до first_sequence) шагов не имеет; кадр после scene_ended.last_seq тоже без шага, а дальше шаги идут.
        found = self.fateless(self.scene_with_steps({FIRST_SEQUENCE + 33}))
        self.assertEqual(found, [])

    def test_a_flip_in_the_middle_of_the_scene_leaves_named_gaps_and_the_unnamed_ones_are_found(self) -> None:
        builder = self.scene_with_steps({FIRST_SEQUENCE + 12, FIRST_SEQUENCE + 13})
        builder.records.append(builder.event(camera_frame(FIRST_SEQUENCE + 12)["sensor_ns"], "frame_discarded", seq=FIRST_SEQUENCE + 12,
                                             sensor_ns=camera_frame(FIRST_SEQUENCE + 12)["sensor_ns"], place="stabilizer_look_ahead", cause="stream_ended"))
        found = self.fateless(builder)
        self.assertEqual([item["seq"] for item in found], [FIRST_SEQUENCE + 13], "12 назван выброшенным, 13 — нет")


class DiscardedFramesTests(base.JournalTestCase):
    def discarded_builder(self) -> base.JournalBuilder:
        builder = base.JournalBuilder()
        add_recording(builder)
        for index in (10, 11, 12, 13, 20):
            builder.remove("video_step", index)
        for index, cause in ((10, "stream_ended"), (11, "stream_ended"), (12, "stream_ended"), (13, "facing_changed")):
            event(builder, index, "frame_discarded", seq=seq_of(index), sensor_ns=builder.sensor_ns(index), place="stabilizer_look_ahead", cause=cause)
        event(builder, 20, "frame_discarded", seq=seq_of(20), sensor_ns=builder.sensor_ns(20), place="viewfinder_queue", cause="published_late")
        return builder

    def test_discards_are_reference_items_grouped_by_run_place_and_cause_and_not_a_loss(self) -> None:
        found, _ = self.anomalies(self.discarded_builder())
        discards = [item for item in found if item["kind"] == "frame_discarded"]
        self.assertEqual([item["seq"] for item in discards], [seq_of(10), seq_of(13), seq_of(20)])
        self.assertIn(f"3 кадров seq {seq_of(10)}..{seq_of(12)}", discards[0]["text"])
        self.assertTrue(all(item["text"].startswith("справка, не потеря скорости") for item in discards))
        self.assertIn("stream_ended", discards[0]["text"])
        self.assertIn("facing_changed", discards[1]["text"])
        self.assertIn("очередь видоискателя (viewfinder_queue)", discards[2]["text"])
        self.assertFalse([item for item in found if item["kind"] in ("event:frame_discarded", "event:frame_lost", KIND_FATE)])

    def test_summary_counts_discards_by_place_and_cause_in_text_and_json(self) -> None:
        journal = self.write(self.discarded_builder())
        code, out, _ = base.run_tool(["summary", str(journal), "--json"])
        self.assertEqual(code, 0)
        section = json.loads(out)["frame_discarded"]
        self.assertEqual(section["total"], 5)
        self.assertEqual(section["by_place"], {"stabilizer_look_ahead": 4, "viewfinder_queue": 1})
        self.assertEqual(section["by_cause"], {"stream_ended": 3, "facing_changed": 1, "published_late": 1})
        self.assertEqual(section["by_place_and_cause"]["stabilizer_look_ahead/stream_ended"], 3)
        _, text, _ = base.run_tool(["summary", str(journal)])
        self.assertIn("frame_discarded, это не потеря скорости): 5", text)
        self.assertIn("stabilizer_look_ahead/stream_ended=3", text)

    def test_a_journal_without_discards_has_no_discard_line_and_zero_counts(self) -> None:
        journal = self.write(base.JournalBuilder())
        _, text, _ = base.run_tool(["summary", str(journal)])
        self.assertNotIn("frame_discarded", text)
        _, out, _ = base.run_tool(["summary", str(journal), "--json"])
        self.assertEqual(json.loads(out)["frame_discarded"]["total"], 0)

    def test_lost_does_not_count_discards_as_losses_and_names_them_on_a_separate_line(self) -> None:
        builder = self.discarded_builder()
        event(builder, 30, "frame_lost", reason="queue_overflow", sensor_ns=builder.sensor_ns(30))
        journal = self.write(builder)
        code, out, _ = base.run_tool(["lost", str(journal), "--json"])
        self.assertEqual(code, 0)
        report = json.loads(out)
        self.assertEqual(report["lost_total"], 1, "выброшенные кадры потерями не стали")
        self.assertEqual([item["lost"]["sensor_ns"] for item in report["items"]], [builder.sensor_ns(30)])
        self.assertEqual(report["frame_discarded"]["total"], 5)
        _, text, _ = base.run_tool(["lost", str(journal)])
        self.assertIn("Выброшено видеопутём сознательно (frame_discarded): 5", text)
        self.assertIn("виновник по часам для них не ищется", text)

    def test_at_names_the_fate_of_a_discarded_frame_a_stepped_frame_and_a_frame_without_fate(self) -> None:
        builder = self.discarded_builder()
        builder.remove("video_step", 30)  # кадр 30: судьбы нет вовсе
        journal = str(self.write(builder))
        _, discarded_text, _ = base.run_tool(["at", journal, "--seq", str(seq_of(10))])
        self.assertIn("судьба кадра: выброшен видеопутём сознательно, не потеря скорости", discarded_text)
        self.assertIn("окно взгляда вперёд стабилизатора (stabilizer_look_ahead)", discarded_text)
        _, stepped_text, _ = base.run_tool(["at", journal, "--seq", str(seq_of(40))])
        self.assertIn("судьба кадра: шаг видео есть (1)", stepped_text)
        _, empty_text, _ = base.run_tool(["at", journal, "--seq", str(seq_of(30))])
        self.assertIn("в журнале нет ни video_step, ни frame_lost, ни frame_discarded", empty_text)
        self.assertIn("аномалия frame_without_fate", empty_text)
        _, out, _ = base.run_tool(["at", journal, "--seq", str(seq_of(30)), "--json"])
        fate = json.loads(out)["records"]["fate"]
        self.assertEqual((fate["has_fate"], fate["step_required"], fate["video_steps"]), (False, True, 0))

    def test_at_says_a_frame_outside_the_window_without_a_step_is_not_an_anomaly(self) -> None:
        builder = base.JournalBuilder()
        add_recording(builder, first=10, last=40)
        builder.remove("video_step", 3)
        _, text, _ = base.run_tool(["at", str(self.write(builder)), "--seq", str(seq_of(3))])
        self.assertIn("вне окна обязательных шагов", text)


class StopTailTests(base.JournalTestCase):
    def stop_tail_text(self, **fields) -> str:
        builder = base.JournalBuilder()
        event(builder, 50, "stop_tail_timeout", **fields)
        found, _ = self.anomalies(builder)
        [item] = [item for item in found if item["kind"] == "event:stop_tail_timeout"]
        return item["text"]

    def test_the_text_says_how_many_milliseconds_the_file_missed_before_the_boundary(self) -> None:
        text = self.stop_tail_text(boundary_ns=900_000_000, last_written_sensor_ns=850_000_000)
        self.assertIn("файлу не хватило 50.0 мс до границы стопа", text)
        self.assertIn("boundary_ns=900000000", text)

    def test_a_last_written_frame_after_the_boundary_is_named_not_a_negative_shortfall(self) -> None:
        text = self.stop_tail_text(boundary_ns=900_000_000, last_written_sensor_ns=912_000_000)
        self.assertIn("позже границы стопа на 12.0 мс", text)
        self.assertNotIn("не хватило", text)

    def test_one_missing_field_is_named_and_an_old_event_without_fields_reads_as_before(self) -> None:
        text = self.stop_tail_text(boundary_ns=900_000_000)
        self.assertIn("неизвестно (нет last_written_sensor_ns)", text)
        self.assertEqual(self.stop_tail_text(), "stop_tail_timeout")


if __name__ == "__main__":
    unittest.main()
