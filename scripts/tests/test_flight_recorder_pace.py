"""«Время железа» (sim-11) в инструменте журнала: опоздание ответов, их судьба, намеренные пропуски и новые входы."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from flight_recorder_config import load_thresholds  # noqa: E402
from flight_recorder_frame_fate import FateIndex, fate_section_of_frame, render_fate_lines  # noqa: E402
from flight_recorder_input_kinds import input_kind_of  # noqa: E402
from flight_recorder_log import Journal  # noqa: E402
from flight_recorder_lost import collect_lost_frames  # noqa: E402
from flight_recorder_pace import pace_section, render_pace_lines  # noqa: E402
from flight_recorder_timeline import Timeline  # noqa: E402


def journal_of(records: list[dict], header: dict) -> Journal:
    return Journal(path=Path("pace.jsonl"), header=header, records=records, footer=None, warnings=[])


def taken(source: int, taken_on: int) -> dict:
    return {"k": "answers_taken", "t": 1, "source": {"seq": source, "sensor_ns": source * 10}, "taken_on": {"seq": taken_on, "sensor_ns": taken_on * 10}}


def exchange(answered_on: int, seen_on: int) -> dict:
    return {"k": "white_exchange", "t": 1, "answered_on": {"seq": answered_on, "sensor_ns": answered_on * 10},
            "seen_on": {"seq": seen_on, "sensor_ns": seen_on * 10}}


def fate(alignment: str) -> dict:
    return {"k": "answer_fate", "t": 1, "source": {"seq": 1, "sensor_ns": 10}, "metering": "submitted", "alignment": alignment,
            "shadows": "accepted", "gpu_time": "accepted"}


class PaceSummaryTest(unittest.TestCase):
    def test_answer_delay_is_counted_in_frames_and_fates_and_skips_by_name(self) -> None:
        records = [
            taken(10, 11),
            taken(11, 12),
            taken(12, 15),
            fate("accepted"),
            fate("stale"),
            {"k": "event", "t": 1, "event": "frame_skipped", "seq": 20, "sensor_ns": 200, "reason": "superseded"},
        ]
        section = pace_section(journal_of(records, {"pace_records": 1}))

        self.assertEqual(section["written"], 1)
        self.assertEqual(section["answer_delay_frames"], {"1": 2, "3": 1})
        self.assertEqual(section["fates"]["alignment"], {"accepted": 1, "stale": 1})
        self.assertEqual(section["skipped"], {"superseded": 1})
        text = "\n".join(render_pace_lines(section))
        self.assertIn("на 1 кадр(ов): 2, на 3 кадр(ов): 1", text)
        self.assertIn("alignment: accepted=1, stale=1", text)

    def test_the_white_exchange_distance_is_counted_and_shown(self) -> None:
        section = pace_section(journal_of([exchange(3, 4), exchange(9, 12), exchange(20, 21)], {"pace_records": 1}))

        self.assertEqual(section["white_exchange_frames"], {"1": 2, "3": 1})
        self.assertIn("после ответа источника: на 1 кадр(ов): 2, на 3 кадр(ов): 1", "\n".join(render_pace_lines(section)))

    def test_a_journal_without_the_record_set_has_no_section(self) -> None:
        self.assertIsNone(pace_section(journal_of([], {})))
        self.assertEqual(render_pace_lines(None), [])

    def test_a_skipped_frame_has_a_fate(self) -> None:
        records = [{"k": "event", "t": 1, "event": "frame_skipped", "seq": 7, "sensor_ns": 70, "reason": "bracket"}]
        found = FateIndex(journal_of(records, {"pace_records": 1})).fate_of(7, 70)

        self.assertTrue(found.exists)
        self.assertEqual(found.skip_reasons, ("bracket",))

    def test_only_the_queue_overflow_loss_and_the_taken_answers_are_inputs(self) -> None:
        def name_of(record: dict) -> str | None:
            name = input_kind_of(record)
            return None if name is None else name.text

        self.assertEqual(name_of(taken(1, 2)), "answers_taken")
        self.assertEqual(name_of(exchange(1, 2)), "white_exchange")
        self.assertEqual(name_of({"k": "event", "event": "frame_lost", "reason": "queue_overflow"}), "event/frame_lost/queue_overflow")
        self.assertIsNone(name_of({"k": "event", "event": "frame_lost", "reason": "encoder_busy"}))
        self.assertIsNone(name_of(fate("accepted")))

    def test_an_overflow_shows_its_place_and_only_the_camera_queue_one_is_an_input(self) -> None:
        overflow = {"k": "event", "t": 1, "event": "frame_lost", "reason": "queue_overflow"}
        camera = {**overflow, "seq": 3, "sensor_ns": 30}
        window = {**overflow, "seq": 6, "sensor_ns": 60, "place": "stabilizer_look_ahead"}
        journal = journal_of([camera, window], {"pace_records": 1})

        lost = {entry.seq: entry.overflow_place for entry in collect_lost_frames(journal, Timeline(journal, load_thresholds()))}
        self.assertEqual(lost, {3: "viewfinder_queue", 6: "stabilizer_look_ahead"})
        line = "\n".join(render_fate_lines(fate_section_of_frame(journal, 6, 60)))
        self.assertIn("queue_overflow; место: окно взгляда вперёд стабилизатора", line)
        self.assertIsNotNone(input_kind_of(camera))
        # Место, названное в записи, — в том числе незнакомое или испорченное, — не очередь камеры.
        for place in ("stabilizer_look_ahead", "some_newer_queue", 7, None):
            self.assertIsNone(input_kind_of({**camera, "place": place}), place)


if __name__ == "__main__":
    unittest.main()
