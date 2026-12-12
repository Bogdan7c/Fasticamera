"""Тесты команды ``lost``: виновник потери ищется по ЧАСАМ момента потери (раздел «в момент потери»), а не среди соседей по сенсору.

Журналы — ``SpeedJournalBuilder`` из ``test_flight_recorder_speed`` с удлинённым конвейером (как на телефоне: запись пакета
кадра k-7 идёт, когда теряется кадр k).
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402  (путь к tests/ добавлен строкой выше)
from test_flight_recorder_speed import PERIOD_NS, WRITE_NS, SpeedJournalBuilder, SpeedTestCase  # noqa: E402


class LostByClockTests(SpeedTestCase):
    """Виновник ищется по ЧАСАМ момента потери: на телефоне конвейер длинный, и запись кадра k-7 держит замок в момент потери кадра k."""

    LOST = 20  # номер потерянного кадра; конвейер удлинён на 100 мс (≈ 6 кадров при 60 к/с)

    def long_pipeline(self) -> SpeedJournalBuilder:
        builder = SpeedJournalBuilder(40)
        builder.lengthen_pipeline(100_000_000)
        return builder

    def test_write_of_frame_k_minus_7_that_holds_the_lock_at_the_moment_of_loss_is_the_suspect(self) -> None:
        builder = self.long_pipeline()
        builder.frames[self.LOST - 7]["write"].update(write_ns=40_000_000, lock_wait_ns=3_000_000)  # запись кадра 13 идёт, когда теряется кадр 20
        builder.drop_frame(self.LOST)
        _, report = self.run_json(builder, "lost")
        item = report["items"][0]
        seqs_in_table = [row["seq"] for row in item["rows"]]
        self.assertNotIn(base.FIRST_SEQ + self.LOST - 7, seqs_in_table)  # кадр 13 далеко за окном ±3 по сенсору
        suspect = item["suspect"]
        self.assertEqual((suspect["metric"], suspect["seq"]), ("muxer_write", base.FIRST_SEQ + self.LOST - 7))
        self.assertEqual((suspect["value_ns"], suspect["median_ns"]), (40_000_000, WRITE_NS))
        lost_t = item["clock"]["t"]
        self.assertLessEqual(suspect["start_ns"], lost_t)
        self.assertGreaterEqual(suspect["end_ns"], lost_t)  # запись идёт именно в момент потери
        self.assertTrue(suspect["running_at_loss"])
        _, text = self.run_text(builder, "lost")
        self.assertIn(f"Главный подозреваемый: запись в файл — запись в файл (видео) кадра seq={base.FIRST_SEQ + 13}", text)
        self.assertIn("идёт в момент потери", text)
        self.assertIn("В момент потери (по часам)", text)

    def test_slow_write_of_a_neighbour_by_sensor_that_is_nowhere_near_the_loss_by_the_clock_is_not_a_suspect(self) -> None:
        builder = self.long_pipeline()
        builder.frames[self.LOST - 2]["write"]["write_ns"] = 40_000_000  # сосед -2 по сенсору, но пишется на 0,1 с ПОЗЖЕ потери
        builder.frames[3]["write"]["write_ns"] = 40_000_000  # и запись, закончившаяся за 0,3 с до потери
        builder.drop_frame(self.LOST)
        _, report = self.run_json(builder, "lost")
        item = report["items"][0]
        self.assertIsNone(item["suspect"])
        self.assertEqual(item["clock"]["outliers"], [])
        neighbour = next(row for row in item["rows"] if row["seq"] == base.FIRST_SEQ + self.LOST - 2)
        self.assertIn("muxer_write", neighbour["outliers"])  # в таблице соседей он по-прежнему помечен звёздочкой

    def test_write_that_ended_before_the_loss_but_inside_the_window_is_named_with_its_distance(self) -> None:
        builder = self.long_pipeline()
        builder.frames[self.LOST - 9]["write"]["write_ns"] = 30_000_000  # кадр 11: запись [sensor11+117,7; +30 мс] = за 33 мс до потери
        builder.drop_frame(self.LOST)
        _, report = self.run_json(builder, "lost")
        suspect = report["items"][0]["suspect"]
        self.assertEqual(suspect["seq"], base.FIRST_SEQ + self.LOST - 9)
        self.assertFalse(suspect["running_at_loss"])
        self.assertLess(suspect["end_from_loss_ns"], 0)
        _, text = self.run_text(builder, "lost")
        self.assertIn("закончилась за", text)

    def test_audio_write_holding_the_lock_at_the_moment_of_loss_is_named_by_its_raw_pts(self) -> None:
        builder = self.long_pipeline()
        builder.audio_write(self.LOST).update(write_ns=25_000_000)  # звук рядом с потерей: [sensor20+15; +25 мс], потеря на sensor20+11
        builder.drop_frame(self.LOST)
        _, report = self.run_json(builder, "lost")
        suspect = report["items"][0]["suspect"]
        self.assertEqual((suspect["metric"], suspect["seq"], suspect["raw_pts_us"]), ("audio_muxer_write", None, builder.audio_write(self.LOST)["raw_pts_us"]))
        self.assertFalse(suspect["running_at_loss"])  # звук начался через 4 мс ПОСЛЕ потери, но внутри хвоста окна
        self.assertGreater(suspect["start_from_loss_ns"], 0)

    def test_queue_depth_and_slow_drain_are_reported_in_the_clock_window(self) -> None:
        builder = SpeedJournalBuilder(40, decoupled=True)
        builder.lengthen_pipeline(100_000_000)
        builder.frames[13]["output"]["queue_depth"] = 9
        builder.frames[14]["output"]["busy_ns"] = 60_000_000  # слив занят пакетом кадра 14 дольше нормы (0,6 мс)
        builder.drop_frame(self.LOST)
        _, report = self.run_json(builder, "lost")
        clock = report["items"][0]["clock"]
        self.assertEqual(clock["queue_depth_max"], 9)
        self.assertEqual((clock["suspect"]["metric"], clock["suspect"]["seq"]), ("drain_busy", base.FIRST_SEQ + 14))

    def test_window_width_comes_from_the_thresholds_file(self) -> None:
        builder = self.long_pipeline()
        builder.frames[self.LOST - 7]["write"]["write_ns"] = 40_000_000
        builder.drop_frame(self.LOST)
        override = self.directory / "narrow.toml"
        override.write_text("lost_clock_window_periods = 0.1\nlost_clock_tail_periods = 0.1\n", encoding="utf-8")
        code, out, _ = base.run_tool(["lost", str(self.write(builder)), "--thresholds", str(override), "--json"])
        self.assertEqual(code, 0)
        item = json.loads(out)["items"][0]
        self.assertEqual(item["clock"]["window_from_loss_ns"], [-int(0.1 * PERIOD_NS), int(0.1 * PERIOD_NS)])
        self.assertTrue(item["suspect"]["running_at_loss"])  # узкое окно: запись всё ещё идёт в момент потери, значит пересекает его


class CausalOrderTests(SpeedTestCase):
    """Задержка кодера — следствие остановки слива. Подозреваемый — причина, если слив не ждал кодек."""

    LOST = 20

    def stalled(self, indexes: range, extra_ns: int, *, dequeue_wait_ns: int = 1_000_000) -> SpeedJournalBuilder:
        """Конвейер 100 мс; пакеты кадров ``indexes`` выданы кодером на ``extra_ns`` позже (задержка кодера растёт)."""
        builder = SpeedJournalBuilder(40)
        builder.lengthen_pipeline(100_000_000)
        for index in indexes:
            records = builder.frames[index]
            for key, field in (("output", "dequeued_ns"), ("write", "write_start_ns")):
                records[key]["t"] += extra_ns
                records[key][field] += extra_ns
            records["output"]["dequeue_wait_ns"] = dequeue_wait_ns
        return builder

    def test_drain_stalled_by_flushing_buffered_audio_is_the_suspect_and_the_latency_is_marked_as_consequence(self) -> None:
        builder = self.stalled(range(11, 20), 600_000_000)  # задержка кодера следующих кадров ~700 мс, ожидание слива — 1 мс
        builder.frames[10]["output"]["busy_ns"] = 437_000_000  # слив занят 437 мс: стартовал муксер и сбрасывал буферизованные пакеты звука
        for index, write_ns in ((16, 64_000_000), (17, 100_000_000), (18, 185_000_000)):
            builder.audio_write(index).update(write_ns=write_ns, buffered_before_start=True)
        builder.audio_write(18).update(lock_wait_ns=366_000_000)  # звуковой поток ждал замок, пока слив им владел
        builder.drop_frame(self.LOST)
        _, report = self.run_json(builder, "lost")
        clock = report["items"][0]["clock"]
        suspect = report["items"][0]["suspect"]
        self.assertEqual((suspect["metric"], suspect["seq"], suspect["role"]), ("drain_busy", base.FIRST_SEQ + 10, "cause"))
        self.assertEqual(suspect["value_ns"], 437_000_000)
        latency = [o for o in clock["outliers"] if o["metric"] == "encoder_latency"]
        self.assertEqual(sorted(o["seq"] for o in latency), [base.FIRST_SEQ + i for i in range(11, 20)])
        self.assertEqual({o["role"] for o in latency}, {"consequence"})
        self.assertGreater(max(o["excess_ns"] for o in latency), suspect["excess_ns"])  # следствие «больше» причины, но не подозреваемый
        self.assertEqual(clock["consequences"]["count"], 9)
        self.assertEqual(clock["consequences"]["max_dequeue_wait_ns"], 1_000_000)  # пакеты лежали готовыми
        flush = [o for o in clock["outliers"] if o["metric"] == "audio_muxer_write"]
        self.assertTrue(flush and all(o["buffered_before_start"] for o in flush))
        _, text = self.run_text(builder, "lost")
        self.assertIn("сброс пакетов, ждавших старта муксера (звук)", text)
        self.assertIn("следствие: задержка кодера (показ -> пакет) у кадров seq=111..119 (9 шт.)", text)
        self.assertIn("слив не ждал кодек (ожидание пакета не больше 1.00 мс), пакеты лежали готовыми", text)
        self.assertIn("Главный подозреваемый: поток слива — слив кодера: занят пакетом кадра seq=110", text)

    def test_drain_that_waited_for_the_codec_makes_the_encoder_latency_the_suspect(self) -> None:
        builder = self.stalled(range(11, 20), 600_000_000, dequeue_wait_ns=600_000_000)  # слив долго ждал кодек, занятость мала
        builder.frames[14]["output"]["dequeued_ns"] += 50_000_000  # у кадра 14 самая долгая задержка
        builder.frames[14]["write"]["write_start_ns"] += 50_000_000
        builder.drop_frame(self.LOST)
        _, report = self.run_json(builder, "lost")
        clock = report["items"][0]["clock"]
        suspect = report["items"][0]["suspect"]
        self.assertEqual((suspect["metric"], suspect["seq"], suspect["role"]), ("encoder_latency", base.FIRST_SEQ + 14, "cause"))
        self.assertIsNone(clock["consequences"])
        self.assertEqual({o["role"] for o in clock["outliers"] if o["metric"] == "drain_dequeue_wait"}, {"evidence"})  # ожидание слива — доказательство, не отдельный виновник

    def test_slow_write_stays_the_suspect_when_the_encoder_latency_it_causes_is_even_bigger(self) -> None:
        builder = self.stalled(range(11, 20), 380_000_000)  # стенд F: запись 300 мс, а задержка кодера следующих кадров ~380 мс
        builder.frames[10]["write"]["write_ns"] = 300_000_000
        builder.drop_frame(self.LOST)
        _, report = self.run_json(builder, "lost")
        item = report["items"][0]
        self.assertEqual((item["suspect"]["metric"], item["suspect"]["seq"]), ("muxer_write", base.FIRST_SEQ + 10))
        self.assertEqual(item["clock"]["consequences"]["metrics"], ["encoder_latency"])
        self.assertGreater(item["clock"]["consequences"]["max_value_ns"], 300_000_000)

    def test_consequences_alone_give_no_suspect_and_say_the_cause_is_not_found(self) -> None:
        builder = self.stalled(range(11, 20), 600_000_000)
        builder.drop_frame(self.LOST)
        _, report = self.run_json(builder, "lost")
        self.assertIsNone(report["items"][0]["suspect"])
        self.assertEqual(report["items"][0]["clock"]["consequences"]["count"], 9)
        _, text = self.run_text(builder, "lost")
        self.assertIn("причина не найдена: слив не ждал кодек и других выбросов в окне нет", text)


class CameraSideLossTests(SpeedTestCase):
    """``camera_lost``: камера уронила кадр сама, ``t`` события — момент обнаружения; виновник в видеопути не называется."""

    def builder_with_long_write_near_frame_20(self) -> SpeedJournalBuilder:
        builder = SpeedJournalBuilder(40)
        builder.lengthen_pipeline(100_000_000)
        builder.frames[12]["write"]["write_ns"] = 60_000_000  # запись кадра 12 идёт [-15,6 .. +44,4 мс] от съёмки кадра 20
        return builder

    def test_camera_lost_names_no_suspect_but_shows_the_window_for_reference(self) -> None:
        builder = self.builder_with_long_write_near_frame_20()
        builder.records.append({"k": "event", "t": builder.sensor_ns(20) + 5_000_000, "event": "frame_lost", "reason": "camera_lost",
                                "lost_frames": 1, "frame_number": 20})
        _, report = self.run_json(builder, "lost")
        item = report["items"][0]
        self.assertIsNone(item["suspect"])
        self.assertIsNone(item["clock"]["suspect"])
        self.assertEqual(item["clock"]["note"], "camera_side_loss")
        self.assertEqual(item["clock"]["t_source"], "estimated_from_sensor_time")
        self.assertEqual(item["clock"]["t"], builder.sensor_ns(20) - PERIOD_NS)  # кадр после дыры минус 1 период
        self.assertEqual([o["metric"] for o in item["clock"]["outliers"]], ["muxer_write"])  # выброс показан для справки
        self.assertEqual(item["clock"]["outliers"][0]["seq"], base.FIRST_SEQ + 12)
        _, text = self.run_text(builder, "lost")
        self.assertIn("потеря на стороне камеры (camera_lost): виновник в видеопути не обязателен; активность в момент потери — для справки", text)
        self.assertNotIn("Главный подозреваемый: запись", text)

    def test_estimated_moment_shifts_back_by_the_number_of_lost_frames(self) -> None:
        builder = self.builder_with_long_write_near_frame_20()
        builder.records.append({"k": "event", "t": builder.sensor_ns(20) + 5_000_000, "event": "frame_lost", "reason": "camera_lost",
                                "lost_frames": 3, "frame_number": 20})
        _, report = self.run_json(builder, "lost")
        self.assertEqual(report["items"][0]["clock"]["t"], builder.sensor_ns(20) - 3 * PERIOD_NS)

    def test_camera_lost_without_the_frame_after_the_gap_keeps_the_event_time(self) -> None:
        builder = self.builder_with_long_write_near_frame_20()
        event_t = builder.sensor_ns(20) + 5_000_000
        builder.records.append({"k": "event", "t": event_t, "event": "frame_lost", "reason": "camera_lost", "lost_frames": 1, "frame_number": 9999})
        _, report = self.run_json(builder, "lost")
        clock = report["items"][0]["clock"]
        self.assertEqual((clock["t"], clock["t_source"], clock["note"]), (event_t, "event_t", "camera_side_loss"))
        self.assertIsNone(report["items"][0]["suspect"])

    def test_encoder_busy_in_the_same_situation_still_gets_a_suspect(self) -> None:
        builder = self.builder_with_long_write_near_frame_20()
        builder.drop_frame(20)
        _, report = self.run_json(builder, "lost")
        item = report["items"][0]
        self.assertEqual((item["suspect"]["metric"], item["suspect"]["seq"]), ("muxer_write", base.FIRST_SEQ + 12))
        self.assertNotIn("note", item["clock"])
        self.assertEqual(item["clock"]["t"], item["clock"]["suspect"]["start_ns"] - item["clock"]["suspect"]["start_from_loss_ns"])  # окно по t события


if __name__ == "__main__":
    unittest.main()
