"""Тесты слоя «Speed & Encoder» в инструменте «чёрного ящика»: команды ``lost`` и ``time``, связи, аномалии, сводка, ``at``.

Журналы строит ``SpeedJournalBuilder``: это ``JournalBuilder`` сессии 01 плюс записи слоя на каждый кадр с ИЗВЕСТНЫМИ
числами (константы ниже). Тест подкладывает сбой в одну строку и проверяет то, что печатает инструмент: названный
кадр, подозреваемый, точные p50/p95/max, ровно подложенные аномалии. Поломка логики (не та связь, не та формула,
порог не из файла) меняет эти числа, и тест падает.
"""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402  (путь к tests/ добавлен строкой выше)

# Числа слоя на каждом кадре (нс). Подложенный сбой меняет одно из них у одного кадра.
STAGE_NS = {"collect_ns": 100_000, "prepare_ns": 400_000, "record_ns": 600_000, "encoder_ns": 200_000, "submit_ns": 150_000, "finish_ns": 150_000}
UNACCOUNTED_NS = 400_000  # base cpu_ns кадра (2 мс у JournalBuilder) минус сумма стадий (1,6 мс)
SUBMIT_TO_PRESENT_NS = 2_000_000  # encoder_present.t - encoder_submit.t (подача у JournalBuilder на +10 мс от сенсора)
ENCODER_LATENCY_NS = 5_000_000  # encoder_output.dequeued_ns - encoder_present.t
DEQUEUE_TO_WRITE_NS = 700_000  # inline: слив начал запись через 0,7 мс после выдачи
HANDOFF_WAIT_NS = 200_000
QUEUE_WAIT_NS = 1_500_000  # decoupled: писатель взял пакет через 1,5 мс после постановки в очередь
WRITE_NS = 300_000
LOCK_WAIT_NS = 20_000
PERIOD_NS = base.FRAME_PERIOD_NS
SPEED_KINDS = ("video_step_cpu", "encoder_present", "encoder_output", "muxer_write", "performance_hint")
SPEED_ANOMALY_KINDS = (
    "slow_muxer_write", "long_muxer_lock_wait", "encoder_latency_excess", "writer_queue_backlog",
    "encoder_present_failed", "performance_hint_failed", "speed_link_ambiguous",
)


class SpeedJournalBuilder(base.JournalBuilder):
    """Журнал сессии 01 + слой ``speed_encoder``: на каждый кадр шаг по стадиям, показ кодеру, пакет кодера, запись, подсказка."""

    def __init__(self, frame_count: int = 30, *, decoupled: bool = False, **kwargs) -> None:
        super().__init__(frame_count, **kwargs)
        self.decoupled = decoupled
        self.header["layers"] = ["speed_encoder"]
        self.header["performance_hint"] = {"mode": "video_step", "target_fraction": 0.8}
        self.header["power_at_start"] = {"charging": "charging", "power_source": "usb", "battery_temp_dc": 305, "battery_level_pct": 81}
        self.header["video"]["muxer_backend"] = "rust_mov" if decoupled else "system_mp4"
        self.frames: dict[int, dict[str, dict]] = {}  # кадр -> его записи слоя (их правят тесты)
        for index in range(frame_count):
            self.frames[index] = self._speed_records(index)
            self.records.extend(self.frames[index].values())
            self.records.append(self._audio_write(index))

    def _backend(self) -> str:
        return "rust_mov" if self.decoupled else "system_mp4"

    def _speed_records(self, index: int) -> dict[str, dict]:
        sensor, seq = self.sensor_ns(index), base.FIRST_SEQ + index
        pts_ns = index * self.period_ns
        raw_pts_us = base.packet_records(self)[index]["raw_pts_us"]  # время пакета, как его отдал кодек (с округлением)
        present_t = sensor + 12_000_000
        dequeued = present_t + ENCODER_LATENCY_NS
        output = {"k": "encoder_output", "t": dequeued + 600_000, "backend": self._backend(), "write_mode": "decoupled" if self.decoupled else "inline",
                  "raw_pts_us": raw_pts_us, "dequeued_ns": dequeued, "dequeue_wait_ns": 1_000_000, "busy_ns": 600_000, "release_ns": 50_000}
        if self.decoupled:
            output.update(handoff_wait_ns=HANDOFF_WAIT_NS, queue_depth=1)
            write_start = dequeued + HANDOFF_WAIT_NS + QUEUE_WAIT_NS
        else:
            write_start = dequeued + DEQUEUE_TO_WRITE_NS
        write = {"k": "muxer_write", "t": write_start + WRITE_NS, "backend": self._backend(), "track": "video", "raw_pts_us": raw_pts_us,
                 "write_start_ns": write_start, "write_ns": WRITE_NS, "buffered_before_start": False}
        if not self.decoupled:
            write["lock_wait_ns"] = LOCK_WAIT_NS
        return {
            "cpu": {"k": "video_step_cpu", "t": sensor + 8_000_000, "seq": seq, "sensor_ns": sensor, "slot": index % 3, **STAGE_NS,
                    "queued_frames": 1, "encoder_images_in_flight": 2, "encoder_images_held": 3},
            "present": {"k": "encoder_present", "t": present_t, "seq": seq, "sensor_ns": sensor, "pts_ns": pts_ns, "kind": "live",
                        "present_id": index + 1, "outcome": "presented", "present_call_ns": 50_000, "in_flight_after": 1},
            "output": output,
            "write": write,
            "hint": {"k": "performance_hint", "t": sensor + 31_000_000, "seq": seq, "sensor_ns": sensor, "target_ns": 13_000_000,
                     "actual_ns": 8_000_000, "cpu_ns": 2_000_000, "gpu_ns": 6_000_000, "report": "sent", "target_update": "unchanged"},
        }

    def _audio_write(self, index: int) -> dict:
        """Запись звука рядом с кадром: звук держит тот же замок, поэтому его запись и замок — такие же, как у видео."""
        write_start = self.sensor_ns(index) + 15_000_000
        record = {"k": "muxer_write", "t": write_start + WRITE_NS, "backend": self._backend(), "track": "audio", "raw_pts_us": 5_000_000 + index * 21_333,
                  "write_start_ns": write_start, "write_ns": WRITE_NS, "buffered_before_start": False}
        if not self.decoupled:
            record["lock_wait_ns"] = LOCK_WAIT_NS
        return record

    def audio_write(self, index: int) -> dict:
        return next(r for r in self.records if r["k"] == "muxer_write" and r["track"] == "audio" and r["write_start_ns"] == self.sensor_ns(index) + 15_000_000)

    def lengthen_pipeline(self, extra_ns: int) -> None:
        """Длинный конвейер телефона: пакет кодера выдаётся и пишется на ``extra_ns`` позже (задержка кодера растёт у ВСЕХ кадров)."""
        for records in self.frames.values():
            for key, start_field in (("output", "dequeued_ns"), ("write", "write_start_ns")):
                records[key]["t"] += extra_ns
                records[key][start_field] += extra_ns

    def drop_frame(self, index: int, reason: str = "encoder_busy") -> None:
        """Кадр потерян: его подача, показ кодеру, пакет кодера, запись и пакет файла исчезли, добавлено событие потери."""
        sensor, seq = self.sensor_ns(index), base.FIRST_SEQ + index
        pts_ns = index * self.period_ns
        self.remove("encoder_submit", index)
        self.remove_packet(index)
        doomed = list(self.frames.pop(index).values())
        doomed = [r for r in doomed if r["k"] != "video_step_cpu" and r["k"] != "performance_hint"]
        self.records = [r for r in self.records if not any(r is d for d in doomed)]
        self.records.append({"k": "event", "t": sensor + 11_000_000, "event": "frame_lost", "reason": reason, "seq": seq, "sensor_ns": sensor, "pts_ns": pts_ns})

    def add_power_samples(self, rows: list[tuple[int, str, float, int, int]]) -> None:
        """Показания монитора нагрева: ``(кадр, статус, запас, температура батареи в десятых °C, заряд %)``, зарядка идёт."""
        for index, status, headroom, temp_dc, level in rows:
            self.records.append({"k": "power_sample", "t": self.sensor_ns(index) + 2_000_000, "thermal_status": status, "headroom": headroom,
                                 "battery_temp_dc": temp_dc, "charging": "charging", "power_source": "usb", "battery_level_pct": level})


class SpeedTestCase(base.JournalTestCase):
    def run_json(self, builder: base.JournalBuilder, *arguments: str, name: str = "VID_test.journal.jsonl") -> tuple[int, dict]:
        code, out, _ = base.run_tool([arguments[0], str(self.write(builder, name)), *arguments[1:], "--json"])
        return code, json.loads(out)

    def run_text(self, builder: base.JournalBuilder, *arguments: str) -> tuple[int, str]:
        code, out, _ = base.run_tool([arguments[0], str(self.write(builder)), *arguments[1:]])
        return code, out


class LostCommandTests(SpeedTestCase):
    def test_long_write_of_frame_k_is_named_suspect_of_encoder_busy_loss_of_frame_k_plus_2(self) -> None:
        builder = SpeedJournalBuilder()
        builder.frames[10]["write"].update(write_ns=40_000_000, lock_wait_ns=25_000_000)  # пакет кадра 10 пишется 40 мс, из них замок 25
        builder.drop_frame(12)
        code, report = self.run_json(builder, "lost")
        self.assertEqual(code, 0)
        self.assertEqual(report["lost_total"], 1)
        item = report["items"][0]
        self.assertEqual(item["lost"]["sensor_ns"], builder.sensor_ns(12))
        self.assertEqual(item["lost"]["seq"], base.FIRST_SEQ + 12)
        self.assertEqual(item["lost"]["reasons"], ["frame_lost:encoder_busy"])
        self.assertFalse(item["in_file"])
        self.assertEqual([row["offset"] for row in item["rows"]], [-3, -2, -1, 0, 1, 2, 3])
        self.assertEqual([row["seq"] for row in item["rows"]], [base.FIRST_SEQ + i for i in range(9, 16)])
        self.assertEqual([row["offset"] for row in item["rows"] if row["is_lost"]], [0])
        suspect = item["suspect"]
        self.assertEqual((suspect["cause"], suspect["metric"], suspect["seq"]), ("запись в файл", "muxer_write", base.FIRST_SEQ + 10))
        self.assertEqual(suspect["value_ns"], 40_000_000)
        self.assertEqual(suspect["median_ns"], WRITE_NS)
        self.assertAlmostEqual(suspect["period_share"], (40_000_000 - WRITE_NS) / PERIOD_NS, places=9)
        outliers = {row["offset"]: sorted(row["outliers"]) for row in item["rows"] if row["outliers"]}
        self.assertEqual(outliers, {-2: ["muxer_lock_wait", "muxer_write"]})  # выбивается только кадр 10: остальные строки ровные
        lost_row = item["rows"][3]
        self.assertEqual(lost_row["metrics"], {"cpu_total": 2_000_000, "gpu_total": 6_000_000, **{f"cpu_{n[:-3]}": v for n, v in STAGE_NS.items()}, "cpu_unaccounted": UNACCOUNTED_NS})

    def test_text_names_the_lost_frame_the_window_and_the_suspect(self) -> None:
        builder = SpeedJournalBuilder()
        builder.frames[10]["write"]["write_ns"] = 40_000_000
        builder.drop_frame(12)
        code, text = self.run_text(builder, "lost", "--frames", "2")
        self.assertEqual(code, 0)
        self.assertIn(f"seq={base.FIRST_SEQ + 12} sensor_ns={builder.sensor_ns(12)}", text)
        self.assertIn("frame_lost:encoder_busy", text)
        self.assertIn("ПОТЕРЯН", text)
        self.assertIn("40.00*", text)  # значение, выбивающееся из медианы, помечено звёздочкой
        self.assertIn("Главный подозреваемый: запись в файл", text)
        self.assertEqual(sum(1 for line in text.splitlines() if line.strip().startswith(("-2 ", "-1 ", "+0 ", "+1 ", "+2 "))), 5)  # --frames 2

    def test_slow_audio_write_in_the_window_is_the_suspect_because_audio_holds_the_same_lock(self) -> None:
        builder = SpeedJournalBuilder()
        builder.audio_write(11).update(write_ns=30_000_000)
        builder.drop_frame(12)
        _, report = self.run_json(builder, "lost")
        item = report["items"][0]
        self.assertEqual(item["suspect"]["cause"], "запись в файл (звук)")
        self.assertEqual(item["suspect"]["raw_pts_us"], builder.audio_write(11)["raw_pts_us"])
        self.assertEqual(item["suspect"]["value_ns"], 30_000_000)
        self.assertEqual(item["audio_writes"]["count"], 7)  # звук окна кадров 9..15 с учётом сдвига «съёмка -> запись» (17,7 мс)
        self.assertEqual(item["audio_writes"]["max_write_ns"], 30_000_000)

    def test_slow_gpu_step_is_the_suspect_when_nothing_else_stands_out(self) -> None:
        builder = SpeedJournalBuilder()
        next(r for r in builder.records if r["k"] == "video_step_gpu" and r["seq"] == base.FIRST_SEQ + 11)["gpu_total_ns"] = 20_000_000
        builder.drop_frame(12)
        _, report = self.run_json(builder, "lost")
        suspect = report["items"][0]["suspect"]
        self.assertEqual((suspect["cause"], suspect["seq"], suspect["value_ns"]), ("видеокарта", base.FIRST_SEQ + 11, 20_000_000))

    def test_flat_window_has_no_suspect(self) -> None:
        builder = SpeedJournalBuilder()
        builder.drop_frame(12)
        _, report = self.run_json(builder, "lost")
        self.assertIsNone(report["items"][0]["suspect"])
        _, text = self.run_text(builder, "lost")
        self.assertIn("Главный подозреваемый: нет", text)

    def test_camera_loss_without_seq_is_named_by_frame_number_and_the_window_straddles_the_gap(self) -> None:
        builder = SpeedJournalBuilder()
        builder.records.append({"k": "event", "t": builder.sensor_ns(8) + 4_000_000, "event": "frame_lost", "reason": "camera_lost", "lost_frames": 3, "frame_number": 8})
        _, report = self.run_json(builder, "lost")
        item = report["items"][0]
        self.assertEqual((item["lost"]["seq"], item["lost"]["sensor_ns"], item["lost"]["frame_number"], item["lost"]["lost_frames"]), (None, None, 8, 3))
        self.assertIn("frame_number=8", item["lost"]["name"])
        self.assertEqual([row["offset"] for row in item["rows"]], [-3, -2, -1, 1, 2, 3])
        self.assertEqual([row["seq"] for row in item["rows"]], [base.FIRST_SEQ + i for i in (5, 6, 7, 8, 9, 10)])  # дыра перед кадром 8

    def test_event_and_dropped_submit_of_the_same_frame_are_one_lost_frame(self) -> None:
        builder = SpeedJournalBuilder()
        builder.drop_frame(12)
        builder.records.append({"k": "encoder_submit", "t": builder.sensor_ns(12) + 10_000_000, "seq": base.FIRST_SEQ + 12, "sensor_ns": builder.sensor_ns(12),
                                "pts_ns": 12 * PERIOD_NS, "kind": "live", "outcome": "dropped", "drop_reason": "busy"})
        builder.drop_frame(20, reason="queue_overflow")
        _, report = self.run_json(builder, "lost")
        self.assertEqual(report["lost_total"], 2)
        self.assertEqual(report["items"][0]["lost"]["reasons"], ["encoder_submit dropped:busy", "frame_lost:encoder_busy"])  # по времени записи
        self.assertEqual(report["items"][1]["lost"]["reasons"], ["frame_lost:queue_overflow"])
        _, timing = self.run_json(builder, "time")
        self.assertEqual(timing["lost"]["by_reason"], {"frame_lost:encoder_busy": 1, "frame_lost:queue_overflow": 1})  # главная причина — из события

    def test_dropped_submit_alone_is_a_lost_frame(self) -> None:
        builder = SpeedJournalBuilder()
        target = next(r for r in builder.records if r["k"] == "encoder_submit" and r["seq"] == base.FIRST_SEQ + 7)
        target.update(outcome="dropped", drop_reason="busy")
        _, report = self.run_json(builder, "lost")
        self.assertEqual([item["lost"]["seq"] for item in report["items"]], [base.FIRST_SEQ + 7])

    def test_ambiguous_link_in_the_window_is_flagged_not_silently_linked(self) -> None:
        builder = SpeedJournalBuilder()
        twin = dict(builder.frames[11]["output"], raw_pts_us=builder.frames[11]["output"]["raw_pts_us"] + 1)  # второй пакет в допуске связи
        builder.records.append(twin)
        builder.drop_frame(12)
        _, report = self.run_json(builder, "lost")
        item = report["items"][0]
        self.assertEqual(item["ambiguous_links"], [builder.sensor_ns(11)])
        row = next(r for r in item["rows"] if r["seq"] == base.FIRST_SEQ + 11)
        self.assertIn("link_ambiguous", row["flags"])
        self.assertNotIn("encoder_latency", row["metrics"])  # число кодера не назначено неоднозначному кадру
        _, text = self.run_text(builder, "lost")
        self.assertIn("НЕОДНОЗНАЧНО", text)

    def test_losses_outside_the_recording_are_not_losses_of_the_file(self) -> None:
        builder = SpeedJournalBuilder()
        builder.drop_frame(2, "queue_overflow")  # до старта записи
        builder.drop_frame(12)  # внутри записи
        builder.drop_frame(25, "render_not_live")  # после стопа
        for name, index in (("record_start", 5), ("record_stop", 20)):
            builder.records.append({"k": "action", "t": builder.sensor_ns(index), "action": name, "boundary_ns": builder.sensor_ns(index)})
        code, report = self.run_json(builder, "lost")
        self.assertEqual(code, 0)
        self.assertEqual(report["lost_total"], 1)
        self.assertEqual([item["lost"]["sensor_ns"] for item in report["items"]], [builder.sensor_ns(12)])
        outside = report["outside_recording"]
        self.assertEqual(outside["total"], 2)
        self.assertEqual(outside["by_reason"], {"frame_lost:queue_overflow": 1, "frame_lost:render_not_live": 1})
        self.assertEqual([lost["sensor_ns"] for lost in outside["items"]], [builder.sensor_ns(2), builder.sensor_ns(25)])
        _, text = self.run_text(builder, "lost")
        self.assertIn("Потерянных кадров: 1", text)
        self.assertIn("Вне записи видео (в файле их и не должно быть): 2", text)

    def test_no_losses_is_a_clean_answer(self) -> None:
        code, report = self.run_json(SpeedJournalBuilder(), "lost")
        self.assertEqual((code, report["lost_total"], report["items"]), (0, 0, []))
        _, text = self.run_text(SpeedJournalBuilder(), "lost")
        self.assertIn("Потерянных кадров: 0", text)

    def test_negative_frames_option_is_refused(self) -> None:
        code, _, err = base.run_tool(["lost", str(self.write(SpeedJournalBuilder())), "--frames", "-1"])
        self.assertEqual(code, 64)
        self.assertIn("--frames", err)


class LayerOffTests(SpeedTestCase):
    """Журнал без слоя: ``lost``/``time`` работают по основе и честно говорят, что слоя нет."""

    def plain_journal_with_loss(self) -> base.JournalBuilder:
        builder = base.JournalBuilder(30)
        builder.records.append({"k": "event", "t": builder.sensor_ns(12) + 11_000_000, "event": "frame_lost", "reason": "encoder_busy",
                                "seq": base.FIRST_SEQ + 12, "sensor_ns": builder.sensor_ns(12)})
        return builder

    def test_lost_without_the_layer_says_so_and_shows_the_base_numbers(self) -> None:
        code, report = self.run_json(self.plain_journal_with_loss(), "lost")
        self.assertEqual(code, 0)
        self.assertFalse(report["layer_enabled"])
        self.assertTrue(any("слой Speed & Encoder выключен на этой записи (header.layers)" in note for note in report["notes"]))
        row = report["items"][0]["rows"][3]
        self.assertEqual(row["metrics"], {"cpu_total": 2_000_000, "gpu_total": 6_000_000})  # только основа: ни кодера, ни записи
        self.assertIsNone(report["items"][0]["suspect"])
        _, text = self.run_text(self.plain_journal_with_loss(), "lost")
        self.assertIn("слой Speed & Encoder выключен на этой записи (header.layers)", text)

    def test_time_without_the_layer_reports_base_stages_only(self) -> None:
        code, report = self.run_json(base.JournalBuilder(30), "time")
        self.assertEqual(code, 0)
        self.assertFalse(report["layer_enabled"])
        self.assertEqual(sorted(report["stats"]), ["cpu_total", "gpu_total"])
        self.assertEqual(report["stats"]["cpu_total"]["p50_ns"], 2_000_000)
        self.assertEqual(report["stats"]["gpu_total"]["max_ns"], 6_000_000)
        self.assertTrue(any("выключен" in note for note in report["notes"]))

    def test_speed_records_with_the_layer_missing_in_the_header_are_used_but_warned_about(self) -> None:
        builder = SpeedJournalBuilder()
        builder.header["layers"] = []
        _, report = self.run_json(builder, "lost")
        self.assertTrue(any("в header.layers его нет" in warning for warning in report["warnings"]))

    def test_session_01_journal_is_read_by_every_command(self) -> None:
        builder = base.JournalBuilder()  # ни слоя, ни power_sample, ни новых полей заголовка
        _, summary = self.run_json(builder, "summary")
        self.assertFalse(summary["speed_encoder"]["layer_enabled"])
        self.assertEqual(summary["speed_encoder"]["counts"], {kind: 0 for kind in SPEED_KINDS})
        self.assertEqual(summary["speed_encoder"]["power"]["samples"], 0)
        self.assertIsNone(summary["speed_encoder"]["performance_hint"]["mode"])
        self.assertEqual(summary["unknown_kinds"], {})
        code, report = self.run_json(builder, "anomalies", "--limit", "0")
        self.assertEqual(report["by_kind"], {})
        self.assertFalse(any("Speed" in warning for warning in report["warnings"]))
        code, at = self.run_json(builder, "at", "--file-time", "0.2")
        self.assertEqual(code, 0)
        self.assertIsNone(at["records"]["speed_encoder"]["chain"])
        self.assertIsNone(at["records"]["speed_encoder"]["power_sample"])
        _, lost = self.run_json(builder, "lost")
        self.assertEqual(lost["lost_total"], 0)
        _, timing = self.run_json(builder, "time")
        self.assertEqual(timing["frames"], base.FRAME_COUNT)
        self.assertEqual(timing["power"]["samples"], 0)

    @unittest.skipUnless(base.HAS_FFMPEG, base.SKIP_VIDEO_REASON)
    def test_session_01_journal_still_reconciles_with_its_video(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            video = Path(directory) / "VID_test.mp4"
            base.make_video(video)
            builder = base.JournalBuilder()
            base.apply_real_packet_sizes(builder, video)
            code, out, _ = base.run_tool(["reconcile", str(self.write(builder)), "--video", str(video), "--json"])
        self.assertEqual(code, 0)
        self.assertTrue(json.loads(out)["ok"])


class TimeCommandTests(SpeedTestCase):
    def builder_with_growing_writes(self) -> SpeedJournalBuilder:
        """21 кадр, запись пакета кадра ``i`` длится ``(i + 1)`` мс: значения 1..21 мс, p50 = 11, p95 = 20, max = 21."""
        builder = SpeedJournalBuilder(21)
        for index in range(21):
            builder.frames[index]["write"]["write_ns"] = (index + 1) * 1_000_000
        return builder

    def test_whole_recording_gives_exact_percentiles_and_period_share(self) -> None:
        code, report = self.run_json(self.builder_with_growing_writes(), "time")
        self.assertEqual(code, 0)
        self.assertEqual(report["frames"], 21)
        self.assertEqual(report["period_ns"], PERIOD_NS)
        write = report["stats"]["muxer_write"]
        self.assertEqual((write["count"], write["p50_ns"], write["p95_ns"], write["max_ns"]), (21, 11_000_000, 20_000_000, 21_000_000))
        self.assertAlmostEqual(write["mean_period_share"], 11_000_000 / PERIOD_NS, places=9)
        self.assertEqual(report["stats"]["cpu_prepare"]["p50_ns"], STAGE_NS["prepare_ns"])
        self.assertEqual(report["stats"]["cpu_unaccounted"]["max_ns"], UNACCOUNTED_NS)
        self.assertEqual(report["stats"]["encoder_present_delay"]["p95_ns"], SUBMIT_TO_PRESENT_NS)
        latency = report["stats"]["encoder_latency"]
        self.assertEqual((latency["count"], latency["p50_ns"], latency["max_ns"]), (21, ENCODER_LATENCY_NS, ENCODER_LATENCY_NS))
        self.assertEqual(report["stats"]["muxer_lock_wait"]["p50_ns"], LOCK_WAIT_NS)
        self.assertEqual(report["stats"]["audio_muxer_write"]["p50_ns"], WRITE_NS)  # звук считается отдельно от видео
        self.assertNotIn("writer_queue_wait", report["stats"])  # inline: очереди записи нет

    def test_seq_segment_selects_frames_by_camera_numbers(self) -> None:
        first, last = base.FIRST_SEQ + 5, base.FIRST_SEQ + 14
        _, report = self.run_json(self.builder_with_growing_writes(), "time", "--seq-from", str(first), "--seq-to", str(last))
        self.assertEqual(report["frames"], 10)
        write = report["stats"]["muxer_write"]  # кадры 5..14: значения 6..15 мс
        self.assertEqual((write["count"], write["p50_ns"], write["max_ns"]), (10, 10_500_000, 15_000_000))
        self.assertAlmostEqual(write["p95_ns"], 14_550_000, delta=1)

    def test_file_time_segment_selects_frames_by_the_time_of_their_packets(self) -> None:
        _, report = self.run_json(self.builder_with_growing_writes(), "time", "--from", "0.1", "--to", "0.2")
        self.assertEqual(report["frames"], 7)  # пакеты кадров 6..12: 100000..200000 мкс в файле
        write = report["stats"]["muxer_write"]
        self.assertEqual((write["p50_ns"], write["max_ns"]), (10_000_000, 13_000_000))

    def test_losses_by_reason_and_heat_are_taken_for_the_segment_only(self) -> None:
        builder = self.builder_with_growing_writes()
        sensor = builder.sensor_ns
        builder.records.append({"k": "event", "t": sensor(8) + 11_000_000, "event": "frame_lost", "reason": "queue_overflow", "seq": base.FIRST_SEQ + 8, "sensor_ns": sensor(8)})
        builder.records.append({"k": "event", "t": sensor(11) + 4_000_000, "event": "frame_lost", "reason": "camera_lost", "lost_frames": 3, "frame_number": 11})
        builder.records.append({"k": "event", "t": sensor(19) + 11_000_000, "event": "frame_lost", "reason": "encoder_busy", "seq": base.FIRST_SEQ + 19, "sensor_ns": sensor(19)})
        builder.add_power_samples([(2, "light", 0.75, 315, 80), (12, "moderate", 0.5, 330, 79)])
        _, report = self.run_json(builder, "time", "--seq-from", str(base.FIRST_SEQ + 5), "--seq-to", str(base.FIRST_SEQ + 14))
        self.assertEqual(report["lost"]["by_reason"], {"frame_lost:camera_lost": 1, "frame_lost:queue_overflow": 1})
        self.assertEqual(report["lost"]["frames"], 1 + 3)  # потеря камеры считает свои 3 кадра
        power = report["power"]
        self.assertEqual((power["samples"], power["thermal_status"], power["headroom"]), (1, {"moderate": 1}, {"min": 0.5, "max": 0.5}))
        self.assertEqual(power["battery_temp_c"], {"min": 33.0, "max": 33.0})
        _, whole = self.run_json(builder, "time")
        self.assertEqual(whole["lost"]["frames"], 1 + 3 + 1)
        self.assertEqual(whole["power"]["thermal_status"], {"light": 1, "moderate": 1})

    def test_decoupled_writer_queue_wait_and_handoff_wait_are_measured_from_the_write_start(self) -> None:
        _, report = self.run_json(SpeedJournalBuilder(decoupled=True), "time")
        queue = report["stats"]["writer_queue_wait"]
        self.assertEqual((queue["count"], queue["p50_ns"], queue["max_ns"]), (30, QUEUE_WAIT_NS, QUEUE_WAIT_NS))
        self.assertEqual(report["stats"]["writer_handoff_wait"]["p50_ns"], HANDOFF_WAIT_NS)
        self.assertNotIn("muxer_lock_wait", report["stats"])  # замок есть только у системного MP4

    def test_negative_interval_is_flagged_and_left_out_of_the_statistics(self) -> None:
        builder = SpeedJournalBuilder(decoupled=True)
        builder.frames[8]["write"]["write_start_ns"] = builder.frames[8]["output"]["dequeued_ns"] - 1_000_000  # запись «раньше» выдачи: часы разъехались
        _, timing = self.run_json(builder, "time")
        self.assertEqual(timing["stats"]["writer_queue_wait"]["count"], 29)
        _, at = self.run_json(builder, "at", "--file-time", f"{base.file_pts_us(8) / 1e6:.6f}")
        self.assertIn("negative:writer_queue_wait", at["records"]["speed_encoder"]["chain"]["flags"])

    def test_packet_buffered_before_the_muxer_started_gives_no_queue_wait_and_no_false_suspect(self) -> None:
        builder = SpeedJournalBuilder(decoupled=True)
        write = builder.frames[0]["write"]
        write.update(buffered_before_start=True, write_start_ns=write["write_start_ns"] + 900_000_000)  # писал при старте муксера, через 0,9 с
        _, timing = self.run_json(builder, "time")
        queue = timing["stats"]["writer_queue_wait"]
        self.assertEqual((queue["count"], queue["max_ns"]), (29, QUEUE_WAIT_NS))  # буферизованный пакет в «очередь записи» не вошёл
        builder.drop_frame(2)
        _, report = self.run_json(builder, "lost")
        row = next(r for r in report["items"][0]["rows"] if r["seq"] == base.FIRST_SEQ)
        self.assertIn("buffered_before_start", row["flags"])
        self.assertNotIn("writer_queue_wait", row["outliers"])

    def test_empty_segment_is_a_problem_not_zeros(self) -> None:
        code, report = self.run_json(SpeedJournalBuilder(), "time", "--seq-from", "5000")
        self.assertEqual(code, 1)
        self.assertEqual(report["frames"], 0)
        self.assertTrue(report["problems"])

    def test_both_kinds_of_segment_at_once_are_a_usage_error(self) -> None:
        code, _, err = base.run_tool(["time", str(self.write(SpeedJournalBuilder())), "--from", "0", "--seq-to", "5"])
        self.assertEqual(code, 64)
        self.assertIn("ИЛИ", err)

    def test_text_table_lists_stages_with_percentiles(self) -> None:
        _, text = self.run_text(self.builder_with_growing_writes(), "time")
        line = next(row for row in text.splitlines() if row.startswith("запись в файл (видео)"))
        self.assertEqual(line.split()[-5:], ["21", "11.00", "20.00", "21.00", "66.0%"])


class LinkTests(SpeedTestCase):
    def test_two_candidate_packets_in_tolerance_are_marked_ambiguous_everywhere(self) -> None:
        builder = SpeedJournalBuilder()
        output = builder.frames[5]["output"]
        builder.records.append(dict(output, raw_pts_us=output["raw_pts_us"] + 1))  # второй пакет в допуске 1999 нс
        found, _ = self.anomalies(builder)
        ambiguous = [a for a in found if a["kind"] == "speed_link_ambiguous"]
        self.assertEqual([a["seq"] for a in ambiguous], [base.FIRST_SEQ + 5])
        code, at = self.run_json(builder, "at", "--file-time", f"{base.file_pts_us(5) / 1e6:.6f}")
        self.assertEqual(code, 1)
        self.assertTrue(any("НЕОДНОЗНАЧНО" in problem for problem in at["problems"]))
        self.assertIsNone(at["records"]["speed_encoder"]["chain"]["output"])
        self.assertEqual(at["records"]["speed_encoder"]["chain"]["output_state"], "ambiguous")
        _, timing = self.run_json(builder, "time")
        self.assertEqual(timing["ambiguous_links"], 1)
        self.assertEqual(timing["stats"]["encoder_latency"]["count"], 29)  # спорный кадр в числа кодера не вошёл

    def test_two_presents_claiming_one_packet_are_ambiguous_too(self) -> None:
        builder = SpeedJournalBuilder()
        present = builder.frames[5]["present"]
        builder.records.append(dict(present, pts_ns=present["pts_ns"] + 1_000, present_id=999))
        found, _ = self.anomalies(builder)
        self.assertEqual(sorted(a["seq"] for a in found if a["kind"] == "speed_link_ambiguous"), [base.FIRST_SEQ + 5, base.FIRST_SEQ + 5])

    def test_failed_present_never_claims_a_packet_so_its_successful_retry_stays_linked(self) -> None:
        builder = SpeedJournalBuilder()
        present = builder.frames[5]["present"]
        builder.records.append(dict(present, t=present["t"] - 1_000_000, outcome="failed"))  # первая попытка не удалась, повтор с той же меткой — да
        found, _ = self.anomalies(builder)
        self.assertEqual([(a["kind"], a["seq"]) for a in found if a["kind"] in SPEED_ANOMALY_KINDS], [("encoder_present_failed", base.FIRST_SEQ + 5)])
        _, timing = self.run_json(builder, "time")
        self.assertEqual(timing["ambiguous_links"], 0)
        self.assertEqual(timing["stats"]["encoder_latency"]["count"], 30)
        index = self.index_of(builder)
        states = {str(chain.present["outcome"]): (str(chain.output_state), chain.output) for chain in index.chains_of_frame(builder.sensor_ns(5))}
        self.assertEqual(states["failed"], ("not_applicable", None))  # у неудавшегося показа пакета быть не может
        self.assertEqual(states["presented"][0], "linked")

    def index_of(self, builder: base.JournalBuilder):
        import flight_recorder_config as config
        import flight_recorder_log as log
        import flight_recorder_speed as speed
        import flight_recorder_timeline as timeline

        thresholds = config.load_thresholds()
        journal = log.read_journal(self.write(builder))
        return speed.SpeedIndex(journal, timeline.Timeline(journal, thresholds), thresholds)

    def test_clean_chain_is_linked_to_the_frame_packet_and_the_write(self) -> None:
        builder = SpeedJournalBuilder()
        code, at = self.run_json(builder, "at", "--file-time", f"{base.file_pts_us(9) / 1e6:.6f}")
        chain = at["records"]["speed_encoder"]["chain"]
        self.assertEqual(code, 0)
        self.assertEqual((chain["output_state"], chain["write_state"]), ("linked", "linked"))
        self.assertEqual(chain["output"]["dequeued_ns"], builder.frames[9]["output"]["dequeued_ns"])
        self.assertEqual(chain["write"]["write_start_ns"], builder.frames[9]["write"]["write_start_ns"])
        # два независимых пути к пакету файла (подача -> пакет и показ -> пакет кодера -> пакет) дают один и тот же пакет
        self.assertEqual([p["file_pts_us"] for p in chain["packets"]], [at["records"]["muxer_packet"][0]["file_pts_us"]])
        self.assertEqual(chain["packets"][0]["file_pts_us"], base.file_pts_us(9))


class AnomalyTests(SpeedTestCase):
    def planted(self) -> SpeedJournalBuilder:
        """Каждый порог пробит у одного кадра и НЕ пробит у соседнего (на 100 мкс ниже порога)."""
        builder = SpeedJournalBuilder()
        frames = builder.frames
        frames[10]["write"]["write_ns"] = 16_800_000  # порог записи: 1,0 x 16,67 = 16,67 мс -> да
        frames[11]["write"]["write_ns"] = 16_500_000  # -> нет
        frames[12]["write"]["lock_wait_ns"] = 16_800_000  # порог замка: 1,0 x 16,67 = 16,67 мс -> да
        frames[13]["write"]["lock_wait_ns"] = 16_500_000  # -> нет
        for index, latency_ns in ((14, 72_000_000), (15, 71_000_000)):  # порог: медиана 5 мс + 4,0 x 16,67 = 71,67 мс: да / нет
            shift = latency_ns - ENCODER_LATENCY_NS
            frames[index]["output"]["dequeued_ns"] += shift
            frames[index]["write"]["write_start_ns"] += shift
        frames[16]["output"]["queue_depth"] = 8  # порог глубины 8 -> да
        frames[17]["output"]["queue_depth"] = 7  # -> нет
        frames[18]["present"]["outcome"] = "failed"
        frames[19]["hint"]["report"] = "failed"
        frames[20]["hint"]["target_update"] = "failed"
        return builder

    def speed_anomalies(self, builder: base.JournalBuilder, *extra: str) -> list[tuple[str, int | None]]:
        found, _ = self.anomalies(builder, *extra)
        return sorted((a["kind"], a["seq"]) for a in found if a["kind"] in SPEED_ANOMALY_KINDS)

    def test_thresholds_fire_exactly_on_the_planted_rows_and_stay_silent_on_the_flat_ones(self) -> None:
        first = base.FIRST_SEQ
        self.assertEqual(
            self.speed_anomalies(self.planted()),
            sorted([
                ("slow_muxer_write", first + 10), ("long_muxer_lock_wait", first + 12), ("encoder_latency_excess", first + 14),
                ("writer_queue_backlog", first + 16), ("encoder_present_failed", first + 18),
                ("performance_hint_failed", first + 19), ("performance_hint_failed", first + 20),
            ]),
        )

    def test_backlog_is_judged_on_the_packet_even_when_its_link_to_the_present_is_ambiguous(self) -> None:
        builder = SpeedJournalBuilder(decoupled=True)
        output = builder.frames[5]["output"]
        output["queue_depth"] = 9
        builder.records.append(dict(output, raw_pts_us=output["raw_pts_us"] + 1))  # двойник в допуске: связь с показом неоднозначна
        found, _ = self.anomalies(builder)
        backlog = [a for a in found if a["kind"] == "writer_queue_backlog"]
        self.assertEqual(len(backlog), 2)  # оба пакета-кандидата с глубиной 9
        self.assertEqual([a["seq"] for a in backlog], [None, None])  # кадр не назначен: связь спорная
        self.assertEqual(len([a for a in found if a["kind"] == "speed_link_ambiguous"]), 1)

    def test_flat_journal_has_no_speed_anomalies(self) -> None:
        self.assertEqual(self.speed_anomalies(SpeedJournalBuilder()), [])

    def test_audio_write_is_judged_too_and_has_no_frame(self) -> None:
        builder = SpeedJournalBuilder()
        builder.audio_write(7).update(write_ns=20_000_000, lock_wait_ns=20_000_000)
        self.assertEqual(self.speed_anomalies(builder), [("long_muxer_lock_wait", None), ("slow_muxer_write", None)])

    def test_thresholds_come_from_the_toml_file_and_can_be_overridden(self) -> None:
        override = self.directory / "thresholds.toml"
        override.write_text("muxer_write_period_fraction = 1.2\nwriter_queue_backlog_depth = 9\n", encoding="utf-8")
        kinds = {kind for kind, _ in self.speed_anomalies(self.planted(), "--thresholds", str(override))}
        self.assertNotIn("slow_muxer_write", kinds)  # 16,8 мс < 1,2 x 16,67 = 20 мс
        self.assertNotIn("writer_queue_backlog", kinds)  # глубина 8 < 9
        self.assertIn("long_muxer_lock_wait", kinds)  # остальные пороги прежние

    def test_without_the_layer_the_checks_are_skipped_silently(self) -> None:
        builder = self.planted()
        builder.header["layers"] = []
        found, out = self.anomalies(builder)
        self.assertEqual([a["kind"] for a in found if a["kind"] in SPEED_ANOMALY_KINDS], [])
        self.assertNotIn("Speed & Encoder", out)

    def test_anomaly_points_at_the_frame_and_its_time_in_the_file(self) -> None:
        found, _ = self.anomalies(self.planted())
        slow = next(a for a in found if a["kind"] == "slow_muxer_write")
        self.assertEqual((slow["seq"], slow["sensor_ns"]), (base.FIRST_SEQ + 10, SpeedJournalBuilder().sensor_ns(10)))
        self.assertAlmostEqual(slow["file_time_s"], base.file_pts_us(10) / 1e6, places=6)


class SummaryAndAtTests(SpeedTestCase):
    def builder_with_power(self) -> SpeedJournalBuilder:
        builder = SpeedJournalBuilder()
        builder.add_power_samples([(2, "light", 0.75, 315, 80), (12, "light", 0.5, 322, 80), (22, "moderate", 0.25, 330, 79)])
        return builder

    def test_summary_reports_layer_hint_mode_start_charge_and_heat_ranges(self) -> None:
        _, summary = self.run_json(self.builder_with_power(), "summary")
        section = summary["speed_encoder"]
        self.assertTrue(section["layer_enabled"])
        self.assertEqual(section["counts"], {"video_step_cpu": 30, "encoder_present": 30, "encoder_output": 30, "muxer_write": 60, "performance_hint": 30})
        self.assertEqual(section["performance_hint"], {"mode": "шаг видео, цель 0.8 периода кадра", "records": 30, "failed": 0})
        self.assertEqual(section["power_at_start"], {"charging": "charging", "power_source": "usb", "battery_temp_dc": 305, "battery_level_pct": 81})
        power = section["power"]
        self.assertEqual((power["samples"], power["thermal_status"], power["thermal_first"], power["thermal_last"]), (3, {"light": 2, "moderate": 1}, "light", "moderate"))
        self.assertEqual((power["headroom"], power["battery_temp_c"]), ({"min": 0.25, "max": 0.75}, {"min": 31.5, "max": 33.0}))
        self.assertEqual((power["charging"], power["power_source"], power["battery_level_pct"]), ({"charging": 3}, {"usb": 3}, {"first": 80, "last": 79}))
        self.assertEqual(summary["unknown_kinds"], {})  # новые виды инструменту известны

    def test_summary_text_lines(self) -> None:
        _, text = self.run_text(self.builder_with_power(), "summary")
        self.assertIn("Слой Speed & Encoder: включён; video_step_cpu=30", text)
        self.assertIn("Подсказка системе: режим шаг видео, цель 0.8 периода кадра; записей 30, неудачных 0", text)
        self.assertIn("Зарядка на старте: charging, источник usb, батарея 30.5 °C, заряд 81%", text)
        self.assertIn("запас 0.25..0.75", text)
        self.assertIn("температура 31.5..33.0 °C", text)

    def test_summary_tells_hint_off_apart_from_layer_off(self) -> None:
        off = SpeedJournalBuilder()
        off.header["performance_hint"] = {"mode": "off"}
        _, summary = self.run_json(off, "summary")
        self.assertEqual(summary["speed_encoder"]["performance_hint"]["mode"], "выключена")
        self.assertTrue(summary["speed_encoder"]["layer_enabled"])

    def test_at_shows_every_new_record_of_the_frame_with_delays(self) -> None:
        code, at = self.run_json(self.builder_with_power(), "at", "--file-time", f"{base.file_pts_us(12) / 1e6:.6f}")
        self.assertEqual(code, 0)
        section = at["records"]["speed_encoder"]
        self.assertEqual(section["video_step_cpu"]["unaccounted_ns"], UNACCOUNTED_NS)
        self.assertEqual(section["video_step_cpu"]["stage_sum_ns"], sum(STAGE_NS.values()))
        self.assertEqual(section["video_step_cpu"]["base_cpu_ns"], 2_000_000)
        metrics = section["chain"]["metrics"]
        self.assertEqual(
            {name: metrics[name] for name in ("encoder_present_delay", "encoder_latency", "muxer_lock_wait", "muxer_write")},
            {"encoder_present_delay": SUBMIT_TO_PRESENT_NS, "encoder_latency": ENCODER_LATENCY_NS, "muxer_lock_wait": LOCK_WAIT_NS, "muxer_write": WRITE_NS},
        )
        self.assertEqual(section["performance_hint"]["target_ns"], 13_000_000)
        self.assertEqual(section["power_sample"]["headroom"], 0.5)  # ближайшее показание — на кадре 12

    def test_at_text_prints_the_speed_lines(self) -> None:
        _, text = self.run_text(self.builder_with_power(), "at", "--file-time", f"{base.file_pts_us(12) / 1e6:.6f}")
        self.assertIn("остаток до cpu_ns=0.40 мс (cpu_ns=2.00)", text)
        self.assertIn("encoder_present:", text)
        self.assertIn("задержка от подачи 2.00 мс", text)
        self.assertIn("задержка кодера 5.00 мс", text)
        self.assertIn("замок 0.02 мс, запись 0.30 мс", text)
        self.assertIn("performance_hint: цель 13.00 мс", text)
        self.assertIn("ближайший power_sample: нагрев light", text)


class SchemaTests(SpeedTestCase):
    def test_new_kinds_are_known_to_the_reader(self) -> None:
        import flight_recorder_log as log

        for kind in (*SPEED_KINDS, "power_sample"):
            self.assertIn(kind, log.KNOWN_KINDS)

    def test_unreadable_layer_records_are_counted_not_swallowed(self) -> None:
        builder = SpeedJournalBuilder()
        del builder.frames[3]["output"]["raw_pts_us"]
        _, report = self.run_json(builder, "lost")
        self.assertTrue(any("без ключей связи: 1" in warning for warning in report["warnings"]))


if __name__ == "__main__":
    unittest.main()
