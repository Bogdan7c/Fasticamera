"""Тесты журнала записи сцены (схема 2, sim-04): ``summary``, ``anomalies``, ``at --seq`` и ``scene-reconcile``.

Результат, а не вызов: каждый тест проверяет то, что сказал бы инструмент человеку (коды выхода, названные номера кадров,
строки текста), и сломался бы при поломке разбора или сверки. Журнал сцены строит ``SceneJournalBuilder`` по образцу журнала
телефона: заголовок ``mode = "scene"`` без ``video``, предыстория, события сцены, кадры камеры, итог.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402

SCENE_ID = "scene-20261218-1"
FIRST_SEQUENCE = 120
WARM_UP_NS = 3_000_000_000
PERIOD_NS = base.FRAME_PERIOD_NS
STARTED_NS = base.BOOT_BASE_NS
PREHISTORY_FRAMES = 3  # кадры до начала записи журнала: они не сцена


def sensor_ns_of(seq: int) -> int:
    """Метка сенсора кадра ``seq``: кадры идут ровно с периодом 60 к/с, начиная от старта журнала."""
    return STARTED_NS + 1_000_000 + (seq - FIRST_SEQUENCE) * PERIOD_NS


def camera_frame(seq: int) -> dict:
    sensor_ns = sensor_ns_of(seq)
    return {"k": "camera_frame", "t": sensor_ns + 5_000_000, "seq": seq, "sensor_ns": sensor_ns, "frame_number": seq,
            "exposure_ns": 8_000_000, "iso": 100, "frame_duration_ns": PERIOD_NS, "meta": "paired"}


class SceneJournalBuilder:
    """Журнал сцены: предыстория, ``scene_started``, сброс памяти, кадры, конец разгона и (по желанию) конец сцены."""

    def __init__(self, frame_count: int = 40, *, warm_up_ended_at: int = 20) -> None:
        self.frame_count = frame_count
        self.header = {
            "k": "header", "schema": 2, "app": {"version": "0.1", "build_type": "release"}, "device": {"model": "TestPhone"},
            "mode": "scene", "scene": {"scene_id": SCENE_ID}, "layers": [], "config": {}, "started_ns": STARTED_NS,
            "started_unix_ms": 1_765_000_000_000, "prehistory_records": PREHISTORY_FRAMES, "settings": {"raw_scene": True},
        }
        self.records: list[dict] = []
        # Предыстория: кадры ДО старта записи журнала (по времени записи t < started_ns), номера меньше первого кадра сцены.
        for index in range(PREHISTORY_FRAMES):
            seq = FIRST_SEQUENCE - PREHISTORY_FRAMES + index
            self.records.append({**camera_frame(seq), "t": STARTED_NS - (PREHISTORY_FRAMES - index) * PERIOD_NS})
        self.records.append(self.event(sensor_ns_of(FIRST_SEQUENCE) - 1_000, "scene_started", scene_id=SCENE_ID,
                                       first_sequence=FIRST_SEQUENCE, warm_up_ns=WARM_UP_NS))
        for owner in ("denoise_history", "alignment_reference", "stabilizer_long_memory", "auto_exposure"):
            self.records.append(self.event(sensor_ns_of(FIRST_SEQUENCE) - 900, "memory_reset", seq=FIRST_SEQUENCE,
                                           sensor_ns=sensor_ns_of(FIRST_SEQUENCE), owner=owner, cause="scene_start"))
        for index in range(frame_count):
            self.records.append(camera_frame(FIRST_SEQUENCE + index))
        if warm_up_ended_at is not None:
            seq = FIRST_SEQUENCE + warm_up_ended_at
            self.records.append(self.event(sensor_ns_of(seq) + 6_000_000, "scene_warm_up_ended", seq=seq, sensor_ns=sensor_ns_of(seq)))

    @staticmethod
    def event(t: int, name: str, **fields) -> dict:
        return {"k": "event", "t": t, "event": name, **fields}

    def end(self, reason: str, last_seq: int | None) -> None:
        fields = {} if last_seq is None else {"last_seq": last_seq}
        self.records.append(self.event(sensor_ns_of(FIRST_SEQUENCE + self.frame_count) + 9_000_000, "scene_ended", reason=reason, **fields))

    def frame_not_recorded(self, seq: int, reason: str = "queue_overflow", *, stream: str | None = "main") -> None:
        extra = {} if stream is None else {"stream": stream}  # ``None`` — запись журнала до появления поля ``stream``
        self.records.append(self.event(sensor_ns_of(seq) + 7_000_000, "scene_frame_not_recorded", **extra, seq=seq, sensor_ns=sensor_ns_of(seq), reason=reason))

    def frames_discarded(self, first_seq: int, last_seq: int, *, stream: str = "main", reason: str = "stream_changed") -> None:
        """Смена потока выбросила кадры ``first_seq``..``last_seq``: одно событие на отрезок, как пишет рекордер."""
        self.records.append(self.event(sensor_ns_of(last_seq) + 8_000_000, "scene_frames_discarded", stream=stream, first_seq=first_seq,
                                       last_seq=last_seq, count=last_seq - first_seq + 1, reason=reason))

    def shift_frames_from(self, seq: int, delta_ns: int) -> None:
        """Кадры камеры от ``seq`` и позже приходят на ``delta_ns`` позже (отрицательное — раньше): так выглядит пауза на смене потока."""
        for record in self.records:
            if record["k"] == "camera_frame" and record["seq"] >= seq:
                record["sensor_ns"] += delta_ns
                record["t"] += delta_ns

    def stream_changed(self, *, last_seq: int, seq: int, cause: str = "camera_switched", camera: str | None = "1", stream: str = "main",
                       discarded: int = 0, **overrides) -> None:
        """Событие ``scene_stream_changed``: метки сенсора берутся у кадров журнала (после ``shift_frames_from``); ``None`` в
        ``overrides`` убирает поле, как у события, которого поле не несёт."""
        sensors = {r["seq"]: r["sensor_ns"] for r in self.records if r["k"] == "camera_frame"}
        fields = {"stream": stream, "cause": cause, "camera": camera, "last_seq": last_seq, "last_sensor_ns": sensors.get(last_seq),
                  "seq": seq, "sensor_ns": sensors.get(seq), "discarded": discarded, **overrides}
        present = {name: value for name, value in fields.items() if value is not None}
        self.records.append(self.event(sensors.get(seq, sensor_ns_of(seq)) + 6_500_000, "scene_stream_changed", **present))

    def stream_ended(self, *, stream: str = "secondary", last_seq: int | None = 120, at_seq: int = FIRST_SEQUENCE + 30) -> None:
        """Событие ``scene_stream_ended``: поток ``stream`` не вернулся; без ``last_seq`` — он не дал ни одного кадра."""
        extra = {} if last_seq is None else {"last_seq": last_seq, "last_sensor_ns": sensor_ns_of(last_seq)}
        self.records.append(self.event(sensor_ns_of(at_seq) + 6_000_000, "scene_stream_ended", stream=stream, **extra))

    def drop_frame_record(self, seq: int) -> None:
        self.records = [r for r in self.records if not (r["k"] == "camera_frame" and r["seq"] == seq)]

    def write(self, path: Path, *, footer: bool = True) -> Path:
        ordered = sorted(self.records, key=lambda record: record["t"])
        rows = [self.header, *ordered]
        if footer:
            rows.append({"k": "footer", "ended_ns": ordered[-1]["t"] + 1, "counts": {}, "events": {}, "records_lost": 0})
        path.write_text("\n".join(json.dumps(row) for row in rows) + "\n", encoding="utf-8")
        return path


def write_scene_directory(directory: Path, sequences: list[int], *, segment_size: int = 15, scene_id: str = SCENE_ID,
                          segments: list | None = None) -> Path:
    """Каталог сцены: ``series.json`` и индексы кадров ``main-NNNN.frames.jsonl`` (по ``segment_size`` строк в сегменте).

    Первое поле каждой строки — печать ``text_crc32c``, как в настоящей сцене; инструмент её не проверяет, но обязан разобрать строку.
    """
    directory.mkdir(parents=True, exist_ok=True)
    manifest = {"text_crc32c": "0ac75f39", "format": "fasticamera-raw-series", "version": 2, "scene_id": scene_id}
    if segments is not None:  # список сегментов манифеста (``segments[]`` из FORMAT.md); без него манифест, как в старых тестах
        manifest["segments"] = segments
    (directory / "series.json").write_text(json.dumps(manifest), encoding="utf-8")
    for segment, start in enumerate(range(0, len(sequences), segment_size)):
        rows = [
            json.dumps({"text_crc32c": f"{start + offset:08x}", "index": start + offset, "sequence": seq, "sensor_timestamp": sensor_ns_of(seq),
                        "camera_loss_before": {"state": "on_pace"}})
            for offset, seq in enumerate(sequences[start:start + segment_size])
        ]
        (directory / f"main-{segment:04d}.frames.jsonl").write_text("\n".join(rows) + "\n", encoding="utf-8")
    return directory


class SceneTestCase(base.JournalTestCase):
    def scene_journal(self, builder: SceneJournalBuilder, **kwargs) -> Path:
        return builder.write(self.directory / f"{SCENE_ID}.journal.jsonl", **kwargs)

    def all_sequences(self, builder: SceneJournalBuilder) -> list[int]:
        return [FIRST_SEQUENCE + index for index in range(builder.frame_count)]

    def anomaly_kinds(self, builder: SceneJournalBuilder) -> dict[str, int]:
        code, out, _ = base.run_tool(["anomalies", str(self.scene_journal(builder)), "--limit", "0", "--json"])
        self.assertEqual(code, 0)
        return json.loads(out)["by_kind"]


class SceneSummaryTests(SceneTestCase):
    def test_summary_names_kind_scene_first_frame_warm_up_and_end_without_a_video(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder))])
        self.assertEqual(code, 0)
        self.assertIn("Запись: сцена (RAW, без видеофайла)", out)
        self.assertIn(f"Сцена {SCENE_ID}: первый кадр seq={FIRST_SEQUENCE}, разгон 3 с", out)
        self.assertIn(f"Разгон кончился на кадре seq={FIRST_SEQUENCE + 20}", out)
        self.assertIn(f"Конец сцены: stopped, последний записанный кадр seq={FIRST_SEQUENCE + 39}", out)
        self.assertIn("Память сброшена на старте: alignment_reference=1, auto_exposure=1, denoise_history=1, stabilizer_long_memory=1", out)
        self.assertNotIn("VID_", out)
        self.assertNotIn("?x?", out)

    def test_summary_json_carries_the_scene_section_and_the_prehistory_is_marked(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("size_limit", FIRST_SEQUENCE + 39)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder)), "--json"])
        self.assertEqual(code, 0)
        summary = json.loads(out)
        self.assertEqual(summary["header"]["mode"], "scene")
        scene = summary["scene"]
        self.assertEqual((scene["scene_id"], scene["first_sequence"], scene["warm_up_ns"]), (SCENE_ID, FIRST_SEQUENCE, WARM_UP_NS))
        self.assertEqual(scene["warm_up_ended"]["seq"], FIRST_SEQUENCE + 20)
        self.assertEqual(scene["ended"], {"reason": "size_limit", "last_seq": FIRST_SEQUENCE + 39})
        self.assertEqual(summary["prehistory_records"], PREHISTORY_FRAMES)

    def test_scene_cut_before_the_end_of_warm_up_is_read_and_says_so(self) -> None:
        builder = SceneJournalBuilder(frame_count=10, warm_up_ended_at=None)
        builder.end("stopped", FIRST_SEQUENCE + 9)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder))])
        self.assertEqual(code, 0)
        self.assertIn("Разгон: конец не записан", out)

    def test_a_run_journal_without_video_is_read_and_named_as_a_pc_run(self) -> None:
        builder = base.JournalBuilder()
        builder.header["mode"] = "run"
        builder.header.pop("video", None)
        code, out, _ = base.run_tool(["summary", str(self.write(builder))])
        self.assertEqual(code, 0)
        self.assertIn("Запись: прогон сцены на ПК (без видеофайла)", out)
        self.assertNotIn("?x?", out)

    def test_a_video_journal_has_no_scene_section_in_either_schema(self) -> None:
        for schema in (1, 2):  # схема 2 теперь штампует и журналы видео: читаются так же, как схема 1
            builder = base.JournalBuilder()
            builder.header["schema"] = schema
            code, out, _ = base.run_tool(["summary", str(self.write(builder)), "--json"])
            self.assertEqual(code, 0, schema)
            summary = json.loads(out)
            self.assertIsNone(summary["scene"], schema)
            self.assertEqual(summary["header"]["video_file"], "VID_test.mp4", schema)


class SceneDiscardedFramesTests(SceneTestCase):
    """Кадры, выброшенные сменой потока, — явный пропуск нормальной смены объектива, а не поломка записи."""

    def test_summary_names_the_stream_the_numbers_and_the_count_of_discarded_frames(self) -> None:
        builder = SceneJournalBuilder()
        builder.frames_discarded(FIRST_SEQUENCE + 10, FIRST_SEQUENCE + 12)
        builder.frame_not_recorded(FIRST_SEQUENCE + 39, "buffer_read_failed", stream="secondary")
        builder.end("recorder_lost", FIRST_SEQUENCE + 38)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder))])
        self.assertEqual(code, 0)
        self.assertIn(f"Смена потока выбросила 3 кадров seq={FIRST_SEQUENCE + 10}..{FIRST_SEQUENCE + 12} (поток main): stream_changed; сцена продолжается", out)
        self.assertIn(f"Рекордер не записал кадр seq={FIRST_SEQUENCE + 39} (поток secondary): buffer_read_failed", out)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder)), "--json"])
        scene = json.loads(out)["scene"]
        self.assertEqual(scene["frames_discarded"], [{"stream": "main", "first_seq": FIRST_SEQUENCE + 10, "last_seq": FIRST_SEQUENCE + 12,
                                                      "count": 3, "reason": "stream_changed", "scene_continued": True}])
        self.assertEqual(scene["frames_not_recorded"][0]["stream"], "secondary")

    def test_discarded_frames_are_not_an_anomaly_but_a_real_loss_names_its_stream(self) -> None:
        builder = SceneJournalBuilder()
        builder.frames_discarded(FIRST_SEQUENCE + 10, FIRST_SEQUENCE + 12)
        builder.end("stopped", FIRST_SEQUENCE + 39)
        self.assertEqual(self.anomaly_kinds(builder), {}, "смена потока — нормальная часть сцены")

        builder = SceneJournalBuilder()
        builder.frame_not_recorded(FIRST_SEQUENCE + 39, "queue_overflow", stream="secondary")
        builder.end("recorder_lost", FIRST_SEQUENCE + 38)
        code, out, _ = base.run_tool(["anomalies", str(self.scene_journal(builder)), "--limit", "0", "--json"])
        self.assertEqual(code, 0)
        [lost] = [a for a in json.loads(out)["anomalies"] if a["kind"] == "scene_frame_not_recorded"]
        self.assertIn("поток secondary", lost["text"])


class SceneAnomalyTests(SceneTestCase):
    def test_a_normal_scene_has_no_anomalies_the_start_events_are_not_noise(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        self.assertEqual(self.anomaly_kinds(builder), {})

    def test_size_limit_and_app_paused_are_normal_ends(self) -> None:
        for reason in ("size_limit", "app_paused"):
            builder = SceneJournalBuilder()
            builder.end(reason, FIRST_SEQUENCE + 39)
            self.assertEqual(self.anomaly_kinds(builder), {}, reason)

    def test_abnormal_ends_are_anomalies_with_the_reason_in_the_text(self) -> None:
        for reason in ("recorder_lost", "write_failed", "out_of_space", "camera_interrupted"):
            builder = SceneJournalBuilder()
            builder.end(reason, FIRST_SEQUENCE + 39)
            code, out, _ = base.run_tool(["anomalies", str(self.scene_journal(builder)), "--limit", "0", "--json"])
            self.assertEqual(code, 0, reason)
            found = json.loads(out)["anomalies"]
            self.assertEqual([a["kind"] for a in found], ["scene_ended"], reason)
            self.assertIn(reason, found[0]["text"])
            self.assertIn(f"seq={FIRST_SEQUENCE + 39}", found[0]["text"])

    def test_a_frame_the_recorder_did_not_write_is_an_anomaly_with_its_frame_and_reason(self) -> None:
        builder = SceneJournalBuilder()
        builder.frame_not_recorded(FIRST_SEQUENCE + 39, "buffer_read_failed")
        builder.end("recorder_lost", FIRST_SEQUENCE + 38)
        code, out, _ = base.run_tool(["anomalies", str(self.scene_journal(builder)), "--limit", "0", "--json"])
        self.assertEqual(code, 0)
        found = {a["kind"]: a for a in json.loads(out)["anomalies"]}
        self.assertEqual(set(found), {"scene_frame_not_recorded", "scene_ended"})
        self.assertEqual(found["scene_frame_not_recorded"]["seq"], FIRST_SEQUENCE + 39)
        self.assertEqual(found["scene_frame_not_recorded"]["sensor_ns"], sensor_ns_of(FIRST_SEQUENCE + 39))
        self.assertIn("buffer_read_failed", found["scene_frame_not_recorded"]["text"])

    def test_the_scene_start_reset_of_the_denoiser_is_explained_by_its_cause(self) -> None:
        builder = SceneJournalBuilder()
        builder.records.append(builder.event(sensor_ns_of(FIRST_SEQUENCE) + 6_000_000, "denoise_reset", seq=FIRST_SEQUENCE,
                                             sensor_ns=sensor_ns_of(FIRST_SEQUENCE), reason="requested", cause="scene_start"))
        builder.end("stopped", FIRST_SEQUENCE + 39)
        self.assertEqual(self.anomaly_kinds(builder), {}, "сброс шумодава с причиной scene_start — штатный старт сцены")

    def test_a_camera_frame_gap_is_still_found_in_a_scene(self) -> None:
        builder = SceneJournalBuilder()
        builder.drop_frame_record(FIRST_SEQUENCE + 25)
        builder.end("stopped", FIRST_SEQUENCE + 39)
        self.assertEqual(self.anomaly_kinds(builder), {"seq_gap": 1, "sensor_gap": 1}, "обычные проверки кадров камеры работают и у сцены")


class SceneWithProcessingTests(SceneTestCase):
    def test_processing_and_screen_records_without_an_encoder_do_not_make_a_normal_scene_noisy(self) -> None:
        # Во время сцены обработка и экран работают как обычно (FR70): шаги, показы и тики есть, подач в кодер и пакетов нет.
        video = base.JournalBuilder(frame_count=40)
        scene = SceneJournalBuilder(frame_count=40)
        scene.records = [r for r in scene.records if r["k"] != "camera_frame" and not (r["k"] == "event" and r["event"] == "memory_reset")]
        shift = FIRST_SEQUENCE - base.FIRST_SEQ
        for record in video.records:
            if record["k"] in ("encoder_submit", "muxer_packet"):
                continue
            moved = dict(record)
            if "seq" in moved:
                moved["seq"] += shift
            if "shown_seq" in moved:
                moved["shown_seq"] += shift
            for key in ("sensor_ns", "shown_sensor_ns", "actual_ns", "t"):
                if key in moved:
                    moved[key] += STARTED_NS - base.BOOT_BASE_NS
            scene.records.append(moved)
        scene.end("stopped", FIRST_SEQUENCE + 39)
        path = str(self.scene_journal(scene))
        code, out, _ = base.run_tool(["anomalies", path, "--limit", "0", "--json"])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)["by_kind"], {})
        self.assertEqual(base.run_tool(["summary", path])[0], 0)
        code, out, _ = base.run_tool(["at", path, "--seq", str(FIRST_SEQUENCE + 10), "--json"])
        self.assertEqual(code, 0)
        result = json.loads(out)
        self.assertEqual(result["problems"], [])
        self.assertEqual(len(result["records"]["video_step"]), 1, "шаг обработки этого кадра виден и у сцены")
        self.assertEqual(len(result["records"]["screen"]), 1, "показ на экране виден и у сцены")
        self.assertIsNone(result["records"]["speed_encoder"], "кодера нет — раздела нет")


class SceneAtTests(SceneTestCase):
    def test_at_seq_shows_the_frame_of_a_scene_journal(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        path = str(self.scene_journal(builder))
        seq = FIRST_SEQUENCE + 10
        code, out, _ = base.run_tool(["at", path, "--seq", str(seq), "--json"])
        self.assertEqual(code, 0)
        result = json.loads(out)
        self.assertEqual(result["frame"]["seq"], seq)
        self.assertEqual(result["frame"]["sensor_ns"], sensor_ns_of(seq))
        self.assertEqual(result["records"]["camera_frame"]["frame_number"], seq)
        self.assertEqual(result["problems"], [])
        code, text, _ = base.run_tool(["at", path, "--seq", str(seq)])
        self.assertEqual(code, 0)
        self.assertIn(f"Кадр камеры seq={seq} (журнал сцены: видеофайла и времени в файле нет)", text)
        self.assertIn("camera_frame: frame_number=", text)

    def test_at_seq_names_the_events_around_the_frame(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        warm_up_seq = FIRST_SEQUENCE + 20
        code, out, _ = base.run_tool(["at", str(self.scene_journal(builder)), "--seq", str(warm_up_seq), "--json"])
        self.assertEqual(code, 0)
        events = [entry["event"] for entry in json.loads(out)["window"]["events"]]
        self.assertIn("scene_warm_up_ended", events, "конец разгона виден у своего кадра")

    def test_at_seq_of_a_missing_frame_is_a_problem_not_a_crash(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, out, _ = base.run_tool(["at", str(self.scene_journal(builder)), "--seq", "9999", "--json"])
        self.assertEqual(code, 1)
        self.assertIn("seq=9999", json.loads(out)["problems"][0])

    def test_at_file_time_on_a_scene_journal_says_there_is_no_video(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, out, _ = base.run_tool(["at", str(self.scene_journal(builder)), "--file-time", "1.0", "--json"])
        self.assertEqual(code, 1)
        self.assertIn("видеофайла и времени в нём нет", json.loads(out)["problems"][0])

    def test_at_needs_exactly_one_key_and_seq_does_not_extract_video(self) -> None:
        path = str(self.write(base.JournalBuilder()))
        self.assertEqual(base.run_tool(["at", path])[0], 64)
        self.assertEqual(base.run_tool(["at", path, "--seq", "100", "--file-time", "1.0"])[0], 64)
        self.assertEqual(base.run_tool(["at", path, "--seq", "100", "--video", "x.mp4", "--frame-out", "x.png"])[0], 64)

    def test_at_seq_finds_a_video_frame_with_its_submit(self) -> None:
        path = str(self.write(base.JournalBuilder()))
        code, out, _ = base.run_tool(["at", path, "--seq", str(base.FIRST_SEQ + 5), "--json"])
        self.assertEqual(code, 0)
        result = json.loads(out)
        self.assertEqual(result["frame"]["seq"], base.FIRST_SEQ + 5)
        self.assertEqual(result["frame"]["submit_kind"], "live")
        self.assertIsNotNone(result["records"]["speed_encoder"])


class SceneReconcileTests(SceneTestCase):
    def reconcile(self, builder: SceneJournalBuilder, sequences: list[int], **kwargs) -> tuple[int, dict, str]:
        journal = self.scene_journal(builder)
        scene = write_scene_directory(self.directory / "scene", sequences, **kwargs)
        code, out, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene), "--json"])
        return code, json.loads(out) if out.strip().startswith("{") else {}, out

    def test_matching_scene_and_journal_give_code_0_across_segments_and_with_prehistory_ignored(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, result, _ = self.reconcile(builder, self.all_sequences(builder))  # 40 кадров по 15 в сегменте: 3 файла
        self.assertEqual(code, 0)
        self.assertTrue(result["ok"])
        self.assertEqual((result["scene_frames"], result["journal_frames"]), (40, 40), "3 кадра предыстории журнала не считаются")
        self.assertEqual((result["first_sequence"], result["last_sequence"]), (FIRST_SEQUENCE, FIRST_SEQUENCE + 39))
        self.assertEqual(len(list((self.directory / "scene").glob("main-*.frames.jsonl"))), 3)
        code, _, text = self.reconcile_text(builder)
        self.assertIn("Сошлось один к одному.", text)

    def reconcile_text(self, builder: SceneJournalBuilder) -> tuple[int, None, str]:
        code, out, _ = base.run_tool(["scene-reconcile", str(self.scene_journal(builder)), "--scene", str(self.directory / "scene")])
        return code, None, out

    def test_a_scene_frame_without_a_journal_record_is_named(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        builder.drop_frame_record(FIRST_SEQUENCE + 17)
        code, result, _ = self.reconcile(builder, self.all_sequences(builder))
        self.assertEqual(code, 1)
        self.assertEqual([row["seq"] for row in result["missing_in_journal"]], [FIRST_SEQUENCE + 17])
        self.assertEqual(result["missing_in_scene"], [])
        _, _, text = self.reconcile_text(builder)
        self.assertIn(f"кадры сцены без записи в журнале (1): {FIRST_SEQUENCE + 17}", text)

    def test_a_journal_record_without_a_scene_frame_is_named_and_unexplained_without_an_event(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        sequences = [seq for seq in self.all_sequences(builder) if seq != FIRST_SEQUENCE + 30]
        code, result, _ = self.reconcile(builder, sequences)
        self.assertEqual(code, 1)
        self.assertEqual(result["missing_in_scene"], [{"seq": FIRST_SEQUENCE + 30, "reason": None}])
        _, _, text = self.reconcile_text(builder)
        self.assertIn(f"seq={FIRST_SEQUENCE + 30}: причины в журнале нет", text)

    def test_the_frame_the_recorder_dropped_is_a_discrepancy_with_its_reason(self) -> None:
        builder = SceneJournalBuilder(frame_count=41)  # журнал знает 41 кадр, рекордер записал 40
        builder.frame_not_recorded(FIRST_SEQUENCE + 40, "queue_overflow")
        builder.end("recorder_lost", FIRST_SEQUENCE + 39)
        sequences = [FIRST_SEQUENCE + index for index in range(40)]
        code, result, _ = self.reconcile(builder, sequences)
        self.assertEqual(code, 1)
        [row] = result["missing_in_scene"]
        self.assertEqual(row["seq"], FIRST_SEQUENCE + 40, "граница сверки доходит до кадра, названного scene_frame_not_recorded")
        self.assertIn("рекордер не записал кадр: queue_overflow", row["reason"])

    def reconcile_with_event(self, event_fields: dict) -> dict:
        """Кадр ``FIRST_SEQUENCE + 12`` есть в журнале, в сцене его нет; в журнале стоит событие ``event_fields``. Результат сверки."""
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        builder.records.append(builder.event(sensor_ns_of(FIRST_SEQUENCE + 12) + 1_000, **event_fields))
        sequences = [seq for seq in self.all_sequences(builder) if seq != FIRST_SEQUENCE + 12]
        code, result, _ = self.reconcile(builder, sequences)
        self.assertEqual(code, 1)
        return result

    def test_a_frame_lost_by_the_camera_with_a_known_number_explains_its_absence_from_the_scene(self) -> None:
        result = self.reconcile_with_event({"name": "frame_lost", "reason": "camera_lost", "seq": FIRST_SEQUENCE + 12, "lost_frames": 1})
        [row] = result["missing_in_scene"]
        self.assertEqual(row["seq"], FIRST_SEQUENCE + 12)
        self.assertIn("камерой", row["reason"])

    def test_a_loss_of_the_video_path_does_not_explain_a_frame_the_recorder_did_not_write(self) -> None:
        # Рендер и рекордер — разные потребители кадра: потеря рендера причиной пропуска в сцене не служит (sim-04d).
        for reason in ("render_not_live", "encoder_busy", "queue_overflow"):
            result = self.reconcile_with_event({"name": "frame_lost", "reason": reason, "seq": FIRST_SEQUENCE + 12})
            [row] = result["missing_in_scene"]
            self.assertIsNone(row["reason"], reason)
            self.assertFalse(result["ok"], reason)

    def test_a_frame_discarded_by_the_video_path_does_not_explain_a_frame_missing_from_the_scene(self) -> None:
        result = self.reconcile_with_event(
            {"name": "frame_discarded", "seq": FIRST_SEQUENCE + 12, "sensor_ns": sensor_ns_of(FIRST_SEQUENCE + 12),
             "place": "stabilizer_look_ahead", "cause": "stream_ended"}
        )
        [row] = result["missing_in_scene"]
        self.assertIsNone(row["reason"])

    def test_frames_lost_by_the_camera_are_in_neither_side_and_are_not_a_discrepancy(self) -> None:
        # Камера сообщает потерю пачкой, без номеров (у потерянных кадров их нет): так же пишет raw-frame-stream.
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        lost = {FIRST_SEQUENCE + 10, FIRST_SEQUENCE + 11}
        builder.records = [r for r in builder.records if not (r["k"] == "camera_frame" and r["seq"] in lost)]
        builder.records.append(builder.event(sensor_ns_of(FIRST_SEQUENCE + 12), "frame_lost", reason="camera_lost", lost_frames=2, frame_number=1112))
        sequences = [seq for seq in self.all_sequences(builder) if seq not in lost]
        code, result, text = self.reconcile(builder, sequences)
        self.assertEqual(code, 0)
        self.assertEqual(result["camera_lost_frames"], 2)
        _, _, human = self.reconcile_text(builder)
        self.assertIn("камера потеряла 2 кадров", human)

    def test_journal_frames_before_the_first_frame_and_after_the_last_are_outside_the_comparison(self) -> None:
        # Кадры журнала МЕЖДУ началом записи журнала и первым кадром сцены (по времени записи это уже не предыстория, но в сцену
        # они не входят) и кадры ПОСЛЕ последнего кадра сцены — не расхождения: отбор идёт по номеру кадра.
        builder = SceneJournalBuilder()
        for seq in (FIRST_SEQUENCE - 2, FIRST_SEQUENCE - 1):
            builder.records.append({**camera_frame(seq), "t": STARTED_NS + 1_000})  # после начала журнала, до scene_started
        for seq in (FIRST_SEQUENCE + 40, FIRST_SEQUENCE + 41):
            builder.records.append(camera_frame(seq))  # рекордер остановлен, камера ещё отдавала кадры
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, result, _ = self.reconcile(builder, self.all_sequences(builder))
        self.assertEqual(code, 0, result)
        self.assertEqual(result["journal_frames"], 40)

    def test_repeated_frame_numbers_are_reported(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, result, _ = self.reconcile(builder, [*self.all_sequences(builder), FIRST_SEQUENCE + 5])
        self.assertEqual(code, 1)
        self.assertEqual(result["duplicates"]["scene"], [FIRST_SEQUENCE + 5])

    def test_a_journal_of_another_scene_is_a_problem(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        code, result, _ = self.reconcile(builder, self.all_sequences(builder), scene_id="scene-other")
        self.assertEqual(code, 1)
        self.assertTrue(any("номер сцены не совпал" in problem for problem in result["problems"]))

    def test_an_unreadable_index_line_is_a_problem_not_a_crash(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        journal = self.scene_journal(builder)
        scene = write_scene_directory(self.directory / "scene", self.all_sequences(builder))
        with (scene / "main-0002.frames.jsonl").open("a", encoding="utf-8") as handle:
            handle.write('{"text_crc32c":"ffffffff","index":99,"sequ')  # оборванная последняя строка (сцену убили)
        code, out, _ = base.run_tool(["scene-reconcile", str(journal), "--scene", str(scene), "--json"])
        self.assertEqual(code, 1)
        self.assertTrue(any("main-0002.frames.jsonl" in problem for problem in json.loads(out)["problems"]))

    def test_a_video_journal_and_a_directory_without_frames_give_code_2(self) -> None:
        scene = write_scene_directory(self.directory / "scene", [FIRST_SEQUENCE])
        code, _, err = base.run_tool(["scene-reconcile", str(self.write(base.JournalBuilder())), "--scene", str(scene)])
        self.assertEqual(code, 2)
        self.assertIn("журнал не сцены", err)
        builder = SceneJournalBuilder()
        empty = self.directory / "empty"
        empty.mkdir()
        code, _, err = base.run_tool(["scene-reconcile", str(self.scene_journal(builder)), "--scene", str(empty)])
        self.assertEqual(code, 2)
        self.assertIn("нет индекса кадров", err)


class SceneReconcileDiscardedFramesTests(SceneTestCase):
    """Выброшенные сменой потока кадры в сверке: объяснённое расхождение (код 0), а настоящая потеря — по-прежнему код 1."""

    # Те же помощники сверки, что у соседнего класса (наследовать нельзя: унаследовались бы и его тесты).
    reconcile = SceneReconcileTests.reconcile
    reconcile_text = SceneReconcileTests.reconcile_text

    def without(self, builder: SceneJournalBuilder, dropped: range) -> list[int]:
        return [seq for seq in self.all_sequences(builder) if seq not in dropped]

    def test_frames_discarded_by_a_stream_change_are_an_explained_gap_with_code_0(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        dropped = range(FIRST_SEQUENCE + 20, FIRST_SEQUENCE + 23)
        builder.frames_discarded(dropped.start, dropped.stop - 1)
        code, result, _ = self.reconcile(builder, self.without(builder, dropped))
        self.assertEqual(code, 0, result)
        self.assertTrue(result["ok"])
        self.assertEqual(result["missing_in_scene"], [], "это не расхождение")
        self.assertEqual(result["discarded_on_stream_change"], [{"seq": seq, "reason": "stream_changed"} for seq in dropped])
        _, _, text = self.reconcile_text(builder)
        self.assertIn("Справка: смена потока выбросила 3 кадров", text)
        self.assertIn(f"{FIRST_SEQUENCE + 20}, {FIRST_SEQUENCE + 21}, {FIRST_SEQUENCE + 22}", text)
        self.assertNotIn("РАСХОЖДЕНИЕ", text)

    def test_a_real_loss_next_to_a_stream_change_still_gives_code_1_and_names_only_the_real_one(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        dropped = range(FIRST_SEQUENCE + 20, FIRST_SEQUENCE + 23)
        builder.frames_discarded(dropped.start, dropped.stop - 1)
        lost = FIRST_SEQUENCE + 30
        sequences = [seq for seq in self.without(builder, dropped) if seq != lost]
        code, result, _ = self.reconcile(builder, sequences)
        self.assertEqual(code, 1)
        self.assertEqual(result["missing_in_scene"], [{"seq": lost, "reason": None}])
        self.assertEqual(len(result["discarded_on_stream_change"]), 3, "смена по-прежнему названа справкой")

    def test_a_recorder_loss_is_still_a_discrepancy_even_when_a_stream_change_is_also_journaled(self) -> None:
        builder = SceneJournalBuilder(frame_count=41)
        builder.frames_discarded(FIRST_SEQUENCE + 10, FIRST_SEQUENCE + 11)
        builder.frame_not_recorded(FIRST_SEQUENCE + 40, "queue_overflow")
        builder.end("recorder_lost", FIRST_SEQUENCE + 39)
        sequences = [FIRST_SEQUENCE + index for index in range(40) if index not in (10, 11)]
        code, result, _ = self.reconcile(builder, sequences)
        self.assertEqual(code, 1)
        [row] = result["missing_in_scene"]
        self.assertEqual(row["seq"], FIRST_SEQUENCE + 40)
        self.assertIn("queue_overflow", row["reason"])

    def test_discarded_frames_after_the_last_scene_frame_are_inside_the_comparison_and_explained(self) -> None:
        builder = SceneJournalBuilder(frame_count=43)  # камера дала 43 кадра, сцена кончилась на смене: 3 выброшены
        builder.frames_discarded(FIRST_SEQUENCE + 40, FIRST_SEQUENCE + 42)
        builder.end("camera_interrupted", FIRST_SEQUENCE + 39)
        sequences = [FIRST_SEQUENCE + index for index in range(40)]
        code, result, _ = self.reconcile(builder, sequences)
        self.assertEqual(code, 0, result)
        self.assertEqual(result["last_sequence"], FIRST_SEQUENCE + 42, "граница сверки доходит до выброшенных")
        self.assertEqual([row["seq"] for row in result["discarded_on_stream_change"]], [FIRST_SEQUENCE + 40, FIRST_SEQUENCE + 41, FIRST_SEQUENCE + 42])

    def test_the_second_camera_numbers_do_not_explain_main_frames(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        dropped = range(FIRST_SEQUENCE + 20, FIRST_SEQUENCE + 23)
        builder.frames_discarded(dropped.start, dropped.stop - 1, stream="secondary")
        code, result, _ = self.reconcile(builder, self.without(builder, dropped))
        self.assertEqual(code, 1, "у второй камеры номера свои: основные кадры её событие не объясняет")
        self.assertEqual([row["reason"] for row in result["missing_in_scene"]], [None, None, None])
        self.assertEqual(result["discarded_on_stream_change"], [])

    def test_a_frame_named_discarded_but_present_in_the_scene_is_a_contradiction(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        builder.frames_discarded(FIRST_SEQUENCE + 20, FIRST_SEQUENCE + 21)
        code, result, text = self.reconcile(builder, self.all_sequences(builder))  # кадры 20 и 21 в сцене лежат
        self.assertEqual(code, 1)
        self.assertEqual(len(result["problems"]), 1)
        self.assertIn(f"{FIRST_SEQUENCE + 20}, {FIRST_SEQUENCE + 21}", result["problems"][0])

    def test_a_discarded_range_with_another_reason_is_not_the_normal_stream_change(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", FIRST_SEQUENCE + 39)
        dropped = range(FIRST_SEQUENCE + 20, FIRST_SEQUENCE + 22)
        builder.frames_discarded(dropped.start, dropped.stop - 1, reason="queue_overflow")
        code, result, _ = self.reconcile(builder, self.without(builder, dropped))
        self.assertEqual(code, 1, "только слово stream_changed делает пропуск нормальным")
        self.assertIn("queue_overflow", result["missing_in_scene"][0]["reason"])


if __name__ == "__main__":
    unittest.main()