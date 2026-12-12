"""Тесты слоя «Speed & Encoder»: запись и замок считаются без связи с ``encoder_output``; ``seq`` потерянного кадра берётся по ``sensor_ns``.

Журналы — ``SpeedJournalBuilder`` из ``test_flight_recorder_speed``.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402  (путь к tests/ добавлен строкой выше)
from test_flight_recorder_speed import LOCK_WAIT_NS, PERIOD_NS, WRITE_NS, SpeedJournalBuilder, SpeedTestCase  # noqa: E402


class LinkIndependenceTests(SpeedTestCase):
    """Запись и замок считаются по самим ``muxer_write`` и не требуют связи показ -> ``encoder_output`` (ПК-стенд, спорная связь)."""

    def without_encoder_outputs(self) -> SpeedJournalBuilder:
        builder = SpeedJournalBuilder()
        builder.records = [r for r in builder.records if r["k"] != "encoder_output"]
        return builder

    def test_time_counts_every_write_and_lock_when_there_is_no_encoder_output_at_all(self) -> None:
        _, report = self.run_json(self.without_encoder_outputs(), "time")
        self.assertNotIn("encoder_latency", report["stats"])  # цепочки нет: задержки кодера честно нет
        self.assertEqual((report["stats"]["muxer_write"]["count"], report["stats"]["muxer_write"]["p50_ns"]), (30, WRITE_NS))
        self.assertEqual((report["stats"]["muxer_lock_wait"]["count"], report["stats"]["muxer_lock_wait"]["p50_ns"]), (30, LOCK_WAIT_NS))
        self.assertEqual(report["stats"]["audio_muxer_write"]["count"], 30)

    def test_time_counts_writes_even_when_neither_chain_nor_file_packets_link_them_to_frames(self) -> None:
        builder = self.without_encoder_outputs()
        builder.records = [r for r in builder.records if r["k"] not in ("muxer_packet", "encoder_submit")]  # пакетов файла и подач нет
        _, report = self.run_json(builder, "time")
        self.assertEqual((report["stats"]["muxer_write"]["count"], report["stats"]["muxer_write"]["p50_ns"]), (30, WRITE_NS))
        self.assertEqual(report["stats"]["muxer_lock_wait"]["count"], 30)

    def test_time_keeps_writes_of_frames_whose_output_link_is_ambiguous(self) -> None:
        builder = SpeedJournalBuilder()
        output = builder.frames[5]["output"]
        builder.records.append(dict(output, raw_pts_us=output["raw_pts_us"] + 1))
        _, report = self.run_json(builder, "time")
        self.assertEqual(report["stats"]["encoder_latency"]["count"], 29)  # задержку спорного кадра не назначаем
        self.assertEqual(report["stats"]["muxer_write"]["count"], 30)  # а его запись в файл считаем: она найдена по пакету файла

    def test_lost_window_shows_the_write_of_a_neighbour_without_encoder_output(self) -> None:
        builder = self.without_encoder_outputs()
        builder.frames[11]["write"]["write_ns"] = 40_000_000
        builder.drop_frame(12)
        _, report = self.run_json(builder, "lost")
        row = next(r for r in report["items"][0]["rows"] if r["seq"] == base.FIRST_SEQ + 11)
        self.assertEqual(row["metrics"]["muxer_write"], 40_000_000)
        self.assertIn("muxer_write", row["outliers"])

    def test_at_prints_the_write_without_encoder_output(self) -> None:
        builder = self.without_encoder_outputs()
        arguments = ("at", "--file-time", f"{base.file_pts_us(9) / 1e6:.6f}")
        _, at = self.run_json(builder, *arguments)
        write = at["records"]["speed_encoder"]["write"]
        self.assertEqual((write["write_ns"], write["lock_wait_ns"]), (WRITE_NS, LOCK_WAIT_NS))
        self.assertIsNone(at["records"]["speed_encoder"]["chain"]["output"])
        _, text = self.run_text(builder, *arguments)
        self.assertIn("замок 0.02 мс, запись 0.30 мс", text)


class LostSeqTests(SpeedTestCase):
    def test_displaced_frame_without_seq_in_the_event_gets_it_from_its_camera_frame(self) -> None:
        builder = SpeedJournalBuilder()
        builder.records.append({"k": "event", "t": builder.sensor_ns(12) + 11_000_000, "event": "frame_lost", "reason": "queue_overflow",
                                "sensor_ns": builder.sensor_ns(12)})  # событие без seq: так пишет владелец очереди
        _, report = self.run_json(builder, "lost")
        self.assertEqual(report["items"][0]["lost"]["seq"], base.FIRST_SEQ + 12)
        _, text = self.run_text(builder, "lost")
        self.assertIn(f"seq={base.FIRST_SEQ + 12} sensor_ns={builder.sensor_ns(12)}", text)

    def test_seq_is_found_from_pts_ns_alone_through_the_submit(self) -> None:
        builder = SpeedJournalBuilder()
        builder.records.append({"k": "event", "t": builder.sensor_ns(7) + 11_000_000, "event": "frame_lost", "reason": "encoder_busy", "pts_ns": 7 * PERIOD_NS})
        _, report = self.run_json(builder, "lost")
        lost = report["items"][0]["lost"]
        self.assertEqual((lost["seq"], lost["sensor_ns"]), (base.FIRST_SEQ + 7, builder.sensor_ns(7)))

    def test_camera_loss_keeps_seq_null_because_the_lost_frame_has_none(self) -> None:
        builder = SpeedJournalBuilder()
        builder.records.append({"k": "event", "t": builder.sensor_ns(8) + 4_000_000, "event": "frame_lost", "reason": "camera_lost", "lost_frames": 1, "frame_number": 8})
        _, report = self.run_json(builder, "lost")
        self.assertIsNone(report["items"][0]["lost"]["seq"])


if __name__ == "__main__":
    unittest.main()
