"""Тесты инструмента «чёрного ящика» (scripts/flight_recorder.py): результат, а не вызов.

Журналы строит генератор ``JournalBuilder`` (согласованная ось времени кадров), поломки подкладываются
правкой записей. Видео — маленький настоящий файл, который тест делает ``ffmpeg -f lavfi -i testsrc``
(60 к/с, 1 с); без ffmpeg/ffprobe тесты с видео пропускаются с явной причиной.
"""

from __future__ import annotations

import contextlib
import io
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from fractions import Fraction
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SCRIPTS_DIR))

import flight_recorder as tool  # noqa: E402  (путь к scripts/ добавлен строкой выше)
from device_thermal_log import AdbResult  # noqa: E402

FPS = 60
FRAME_COUNT = 60
FRAME_PERIOD_NS = 16_666_667
BOOT_BASE_NS = 5_000_000_000_000  # условное начало отсчёта часов телефона (CLOCK_BOOTTIME)
FIRST_SEQ = 100
HAS_FFMPEG = shutil.which("ffmpeg") is not None and shutil.which("ffprobe") is not None
SKIP_VIDEO_REASON = "нет ffmpeg/ffprobe в PATH: тесты с настоящим видеофайлом пропущены"


def file_pts_us(index: int) -> int:
    """Время кадра ``index`` в файле: ровно 60 к/с, как у видео из ``testsrc``."""
    return round(Fraction(index * 1_000_000, FPS))


class JournalBuilder:
    """Согласованный журнал: кадр камеры -> шаг -> подача -> пакет -> тик экрана -> показ, для каждого кадра."""

    def __init__(
        self,
        frame_count: int = FRAME_COUNT,
        pause_after: int | None = None,
        pause_ns: int = 0,
        period_ns: int = FRAME_PERIOD_NS,
        ticks_per_frame: int = 1,
    ) -> None:
        """``period_ns`` — период кадров камеры, ``ticks_per_frame`` — сколько тиков экрана приходится на кадр."""
        self.period_ns = period_ns
        self.ticks_per_frame = ticks_per_frame
        self.header = {
            "k": "header", "schema": 1, "app": {"version": "0.1", "build_type": "release"},
            "device": {"model": "TestPhone"}, "mode": "video",
            "video": {"file_name": "VID_test.mp4", "container": "mp4", "muxer_backend": "system_mp4",
                      "width": 160, "height": 120, "fps": FPS, "codec": "h264", "dynamic_range": "sdr", "stabilization": "off"},
            "layers": [], "config": {}, "started_ns": BOOT_BASE_NS, "started_unix_ms": 1_765_000_000_000,
            "prehistory_records": 0, "settings": {},
        }
        self.records: list[dict] = []
        self.frame_count = frame_count
        for index in range(frame_count):
            pause = pause_ns if pause_after is not None and index >= pause_after else 0
            self.records.extend(self._frame_records(index, pause))

    def sensor_ns(self, index: int, pause_ns: int = 0) -> int:
        return BOOT_BASE_NS + 1_000_000 + index * self.period_ns + pause_ns

    def _frame_records(self, index: int, pause_ns: int) -> list[dict]:
        sensor = self.sensor_ns(index, pause_ns)
        seq = FIRST_SEQ + index
        pts_ns = index * self.period_ns  # время подачи; паузы из него вычтены, поэтому с сенсором связи арифметикой нет
        # Кодек переводит нс в мкс по-разному и иногда сдвигает на 1 мкс: допуск связи обязан пережить все три
        # случая — обычное округление, округление вниз со сдвигом на -1 (худший: почти 2 мкс) и округление +1.
        raw_pts_us = round(pts_ns / 1000)
        if index > 0 and index % 3 == 0:
            raw_pts_us = pts_ns // 1000 - 1
        elif index % 7 == 0:
            raw_pts_us += 1
        records = [
            {"k": "camera_frame", "t": sensor + 5_000_000, "seq": seq, "sensor_ns": sensor, "frame_number": index,
             "exposure_ns": 8_000_000, "iso": 100, "frame_duration_ns": FRAME_PERIOD_NS, "meta": "paired"},
            {"k": "video_step", "t": sensor + 8_000_000, "seq": seq, "sensor_ns": sensor, "slot": index % 3, "route": "isp",
             "wait_ns": 100_000, "cpu_ns": 2_000_000, "outcome": "submitted"},
            {"k": "encoder_submit", "t": sensor + 10_000_000, "seq": seq, "sensor_ns": sensor, "pts_ns": pts_ns,
             "kind": "live", "outcome": "queued"},
            {"k": "video_step_gpu", "t": sensor + 30_000_000, "seq": seq, "sensor_ns": sensor, "slot": index % 3,
             "gpu_total_ns": 6_000_000},
            {"k": "muxer_packet", "t": sensor + 40_000_000, "backend": "system_mp4", "track": "video",
             "raw_pts_us": raw_pts_us, "file_pts_us": file_pts_us(index), "size_bytes": 1000, "key_frame": index == 0,
             "outcome": "written"},
        ]
        for sub in range(self.ticks_per_frame):  # тики экрана, на которых виден этот кадр камеры
            tick = index * self.ticks_per_frame + sub
            offset_ns = sub * self.period_ns // self.ticks_per_frame
            records.append({"k": "screen_tick", "t": sensor + 20_000_000 + offset_ns, "tick": tick, "outcome": "presented",
                            "swapchain_gen": 1, "present_id": tick + 1, "shown_seq": seq, "shown_sensor_ns": sensor})
            records.append({"k": "screen_presented", "t": sensor + 25_000_000 + offset_ns, "swapchain_gen": 1,
                            "present_id": tick + 1, "actual_ns": sensor + 30_000_000 + offset_ns})
        return records

    # ---- правки (подкладывание сбоев) ----

    def records_of(self, kind: str, index: int) -> list[dict]:
        """Записи вида ``kind`` кадра с номером ``index`` (по seq, tick или present_id)."""
        seq = FIRST_SEQ + index
        return [r for r in self.records if r["k"] == kind and (r.get("seq") == seq or r.get("tick") == index
                or (kind == "screen_presented" and r.get("present_id") == index + 1))]

    def remove(self, kind: str, index: int) -> None:
        doomed = self.records_of(kind, index)
        assert doomed, f"нечего удалять: {kind} кадра {index}"
        self.records = [r for r in self.records if not any(r is d for d in doomed)]

    def remove_packet(self, index: int) -> None:
        target = file_pts_us(index)
        self.records = [r for r in self.records if not (r["k"] == "muxer_packet" and r["file_pts_us"] == target)]

    def one(self, kind: str, index: int) -> dict:
        found = self.records_of(kind, index)
        assert len(found) == 1
        return found[0]

    def lines(self, *, footer: bool = True) -> list[str]:
        ordered = sorted(self.records, key=lambda record: record["t"])
        rows = [self.header, *ordered]
        if footer:
            rows.append({"k": "footer", "ended_ns": ordered[-1]["t"] + 1, "counts": {}, "events": {}, "records_lost": 0})
        return [json.dumps(row) for row in rows]

    def write(self, path: Path, *, footer: bool = True) -> Path:
        path.write_text("\n".join(self.lines(footer=footer)) + "\n", encoding="utf-8")
        return path


def make_video(path: Path) -> None:
    subprocess.run(
        ["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", f"testsrc=size=160x120:rate={FPS}:duration=1",
         "-c:v", "libx264", "-bf", "0", "-pix_fmt", "yuv420p", str(path)],
        check=True,
    )


def reference_frame_png(video: Path, frame_index: int, output: Path) -> bytes:
    """Эталон: кадр по НОМЕРУ (в обход pts и журнала), для сравнения с тем, что вынул инструмент."""
    subprocess.run(
        ["ffmpeg", "-v", "error", "-y", "-i", str(video), "-vf", f"select=eq(n\\,{frame_index})", "-frames:v", "1",
         "-fps_mode", "passthrough", str(output)],
        check=True,
    )
    return output.read_bytes()


def probe_packet_sizes(video: Path) -> list[int]:
    """Эталон: размеры пакетов видео в порядке показа, прямым вызовом ffprobe в обход кода инструмента."""
    command = ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts,size", "-of", "csv=p=0", str(video)]
    rows = [line.split(",") for line in subprocess.run(command, check=True, capture_output=True, text=True).stdout.split() if line]
    return [int(size) for _, size in sorted(rows, key=lambda row: int(row[0]))]


def packet_records(builder: JournalBuilder) -> list[dict]:
    """Записи видеопакетов журнала в порядке кадров (по ``raw_pts_us``: его тесты не ломают)."""
    return sorted((r for r in builder.records if r["k"] == "muxer_packet"), key=lambda r: r["raw_pts_us"])


def apply_real_packet_sizes(builder: JournalBuilder, video: Path) -> None:
    """Подставляет в пакеты журнала настоящие размеры из видео (кадр ``i`` журнала = пакет ``i`` файла, номер по ``raw_pts_us``)."""
    sizes = probe_packet_sizes(video)
    for record in packet_records(builder):
        record["size_bytes"] = sizes[round(record["raw_pts_us"] * FPS / 1_000_000)]


def run_tool(arguments: list[str], **kwargs) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stderr(io.StringIO()):
        code = tool.main(arguments, out=out, err=err, **kwargs)
    return code, out.getvalue(), err.getvalue()


class JournalTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self._temporary.cleanup)
        self.directory = Path(self._temporary.name)

    def write(self, builder: JournalBuilder, name: str = "VID_test.journal.jsonl", **kwargs) -> Path:
        return builder.write(self.directory / name, **kwargs)

    def anomalies(self, builder: JournalBuilder, *extra: str) -> tuple[list[dict], str]:
        journal = self.write(builder)
        code, out, _ = run_tool(["anomalies", str(journal), "--limit", "0", "--json", *extra])
        self.assertEqual(code, 0)
        payload = json.loads(out)
        return payload["anomalies"], out


class SummaryTests(JournalTestCase):
    def test_summary_counts_rates_and_events(self) -> None:
        builder = JournalBuilder()
        builder.records.append({"k": "event", "t": BOOT_BASE_NS + 500_000_000, "event": "thermal_changed", "from": "none", "to": "light"})
        builder.records.append({"k": "action", "t": BOOT_BASE_NS + 400_000_000, "action": "zoom", "ratio": 2.0})
        code, out, _ = run_tool(["summary", str(self.write(builder)), "--json"])
        summary = json.loads(out)
        self.assertEqual(code, 0)
        self.assertEqual(summary["counts"]["camera_frame"], FRAME_COUNT)
        self.assertEqual(summary["counts"]["muxer_packet"], FRAME_COUNT)
        self.assertAlmostEqual(summary["rates_per_s"]["camera_frame"], FPS, delta=0.1)
        self.assertAlmostEqual(summary["rates_per_s"]["muxer_packet_video"], FPS, delta=0.1)
        self.assertEqual(summary["screen_tick_outcomes"], {"presented": FRAME_COUNT})
        self.assertEqual(summary["events"], {"thermal_changed": 1})
        self.assertEqual(summary["actions"], {"zoom": 1})
        self.assertTrue(summary["complete"])
        self.assertEqual(summary["warnings"], [])
        self.assertEqual(summary["records_lost"]["footer"], 0)

    def test_text_summary_is_short_and_names_the_essentials(self) -> None:
        code, out, _ = run_tool(["summary", str(self.write(JournalBuilder()))])
        self.assertEqual(code, 0)
        self.assertLess(len(out.splitlines()), 20)
        self.assertIn("160x120@60", out)
        self.assertIn("завершён штатно", out)

    def test_unknown_kind_and_event_are_counted_but_do_not_break_parsing(self) -> None:
        builder = JournalBuilder()
        builder.records.append({"k": "future_kind", "t": BOOT_BASE_NS + 100_000_000, "x": 1})
        builder.records.append({"k": "event", "t": BOOT_BASE_NS + 200_000_000, "event": "future_event", "detail": 7})
        journal = self.write(builder)
        _, out, _ = run_tool(["summary", str(journal), "--json"])
        summary = json.loads(out)
        self.assertEqual(summary["unknown_kinds"], {"future_kind": 1})
        self.assertEqual(summary["events"], {"future_event": 1})
        found, _ = self.anomalies(builder)
        future = [a for a in found if a["kind"] == "event:future_event"]
        self.assertEqual(len(future), 1)
        self.assertIn("detail=7", future[0]["text"])

    def test_prehistory_is_marked(self) -> None:
        builder = JournalBuilder()
        builder.records.append({"k": "event", "t": BOOT_BASE_NS - 300_000_000, "event": "stream_degraded"})
        found, _ = self.anomalies(builder)
        marked = [a for a in found if a["kind"] == "event:stream_degraded"]
        self.assertTrue(marked[0]["prehistory"])
        _, out, _ = run_tool(["summary", str(self.write(builder)), "--json"])
        self.assertEqual(json.loads(out)["prehistory_records"], 1)


class ReadingRulesTests(JournalTestCase):
    def test_truncated_last_line_is_read_up_to_the_break_with_warning(self) -> None:
        builder = JournalBuilder()
        lines = builder.lines(footer=True)
        path = self.directory / "cut.journal.jsonl"
        path.write_text("\n".join(lines[:-2]) + "\n" + lines[-2][: len(lines[-2]) // 2], encoding="utf-8")  # обрыв посреди записи
        code, out, _ = run_tool(["summary", str(path), "--json"])
        summary = json.loads(out)
        self.assertEqual(code, 0)
        self.assertFalse(summary["complete"])
        self.assertTrue(any("журнал оборван" in w for w in summary["warnings"]))
        self.assertTrue(any("нет итога" in w for w in summary["warnings"]))
        self.assertTrue(any("обрезана" in w for w in summary["warnings"]))
        self.assertFalse(any("нечитаемых" in w for w in summary["warnings"]), "обрыв в конце — не порча середины")
        self.assertEqual(summary["records"], len(lines) - 3)  # без заголовка, итога и обрезанной строки
        _, text, _ = run_tool(["summary", str(path)])
        self.assertIn("ОБОРВАН", text)

    def test_missing_footer_is_reported_as_aborted(self) -> None:
        path = self.write(JournalBuilder(), footer=False)
        _, out, _ = run_tool(["summary", str(path), "--json"])
        self.assertIn("журнал оборван (нет итога)", json.loads(out)["warnings"])

    def test_unknown_schema_is_refused_with_code_3(self) -> None:
        # Схемы 1, 2 и 3 читаются (схема 2 — sim-04, схема 3 — sim-05); неизвестная — честный отказ.
        builder = JournalBuilder()
        builder.header["schema"] = 4
        code, out, err = run_tool(["summary", str(self.write(builder))])
        self.assertEqual(code, 3)
        self.assertEqual(out, "")
        self.assertIn("схема", err)

    def test_unreadable_journals_give_code_2(self) -> None:
        empty = self.directory / "empty.journal.jsonl"
        empty.write_text("")
        self.assertEqual(run_tool(["summary", str(empty)])[0], 2)
        self.assertEqual(run_tool(["summary", str(self.directory / "нет.jsonl")])[0], 2)
        headless = self.directory / "no_header.journal.jsonl"
        headless.write_text(json.dumps({"k": "camera_frame", "t": 1}) + "\n")
        self.assertEqual(run_tool(["summary", str(headless)])[0], 2)

    def test_bad_usage_gives_code_64(self) -> None:
        self.assertEqual(run_tool(["at", "x.jsonl", "--file-time", "1", "--video", "v.mp4"])[0], 64)  # --frame-out забыт
        self.assertEqual(run_tool(["nonsense"])[0], 64)


class FileTimeToFrameTests(JournalTestCase):
    """Время в файле -> кадр (без видео): граница между кадрами, допуск ввода, начало и конец."""

    def seq_at(self, journal: Path, file_time_s: str) -> int | None:
        code, out, _ = run_tool(["at", str(journal), "--file-time", file_time_s, "--json"])
        result = json.loads(out)
        return result["frame"]["seq"] if result["frame"] else None

    def test_time_maps_to_the_frame_on_screen_at_that_moment(self) -> None:
        journal = self.write(JournalBuilder())
        cases = {"0.0": 0, "0.0166": 0, "0.016667": 1, "0.5": 30, "0.5166": 30, "0.516667": 31, "0.99": 59}
        for file_time, index in cases.items():
            self.assertEqual(self.seq_at(journal, file_time), FIRST_SEQ + index, f"время {file_time} с")
        self.assertIsNone(self.seq_at(journal, "1.01"), "после конца видео кадра нет")
        self.assertIsNone(self.seq_at(journal, "-0.5"), "раньше начала файла кадра нет")


class FrameIndexLookupTests(unittest.TestCase):
    def test_frame_with_two_candidates_in_tolerance_is_not_guessed(self) -> None:
        from flight_recorder_video import find_frame_index

        self.assertEqual(find_frame_index([0, 10_000, 20_000], 10_001, 12), 1)
        self.assertIsNone(find_frame_index([0, 10_000, 10_008], 10_004, 12), "два кадра в допуске: неоднозначность")
        self.assertIsNone(find_frame_index([0, 10_000], 5_000, 12), "нет кадра с таким pts")


class AnomalyTests(JournalTestCase):
    def test_clean_journal_has_no_anomalies(self) -> None:
        found, _ = self.anomalies(JournalBuilder())
        self.assertEqual(found, [], "ложные срабатывания на чистом журнале")

    def test_lost_frame_is_found_and_named(self) -> None:
        builder = JournalBuilder()
        lost = 30
        for kind in ("camera_frame", "video_step", "encoder_submit", "video_step_gpu", "screen_tick", "screen_presented"):
            builder.remove(kind, lost)
        builder.remove_packet(lost)
        lost_sensor = builder.sensor_ns(lost)
        builder.records.append({"k": "event", "t": lost_sensor + 6_000_000, "event": "frame_lost", "reason": "camera_lost",
                                "seq": FIRST_SEQ + lost})
        found, text = self.anomalies(builder)
        by_kind = {a["kind"]: a for a in found if a["kind"] in ("event:frame_lost", "seq_gap", "sensor_gap")}
        self.assertEqual(set(by_kind), {"event:frame_lost", "seq_gap", "sensor_gap"})
        self.assertEqual(by_kind["event:frame_lost"]["seq"], FIRST_SEQ + lost)
        self.assertIn("reason=camera_lost", by_kind["event:frame_lost"]["text"])
        self.assertEqual(by_kind["seq_gap"]["seq"], FIRST_SEQ + lost)  # назван именно потерянный seq
        self.assertIn(f"{FIRST_SEQ + lost}", by_kind["seq_gap"]["text"])
        self.assertEqual(by_kind["sensor_gap"]["seq"], FIRST_SEQ + lost + 1)
        _, line_text, _ = run_tool(["anomalies", str(self.directory / "VID_test.journal.jsonl")])
        self.assertIn(f"seq={FIRST_SEQ + lost} | event:frame_lost", line_text.replace("sensor_ns=None ", ""))

    def test_slow_screen_skipped_ticks_and_repeated_frame_are_found(self) -> None:
        builder = JournalBuilder()
        for tick in (40, 41, 42):  # экран не успел: три пропущенных тика подряд
            row = builder.one("screen_tick", tick)
            row.update(outcome="skipped_screen_busy")
            for key in ("present_id", "shown_seq", "shown_sensor_ns"):
                row.pop(key)
            builder.remove("screen_presented", tick)
        for record in builder.records:  # пропущенные тики present_id не расходуют: номера после них идут подряд, а время — с дырой
            if record["k"] in ("screen_tick", "screen_presented") and record.get("present_id", 0) > 43:
                record["present_id"] -= 3
        builder.one("screen_tick", 51).update(shown_seq=FIRST_SEQ + 50, shown_sensor_ns=builder.sensor_ns(50))  # тик 51 снова показал кадр 50
        found, _ = self.anomalies(builder)
        kinds = {a["kind"] for a in found}
        self.assertIn("screen_skip_run", kinds)
        run = next(a for a in found if a["kind"] == "screen_skip_run")
        self.assertIn("3 тиков подряд", run["text"])
        self.assertIn("40..42", run["text"])
        self.assertEqual(run["seq"], FIRST_SEQ + 39)  # на стекле застрял последний показанный кадр
        skipped = [a for a in found if a["kind"] == "frame_skipped_by_screen"]
        self.assertIn(FIRST_SEQ + 40, [a["seq"] for a in skipped])
        repeat = next(a for a in found if a["kind"] == "frame_shown_repeatedly")
        self.assertEqual(repeat["seq"], FIRST_SEQ + 50)
        uneven = [a for a in found if a["kind"] == "uneven_present"]
        self.assertTrue(uneven, "пропуск показов должен дать неровный интервал actual_ns")

    def test_slow_screen_is_found_when_every_shown_tick_is_deferred(self) -> None:
        """На PC-стенде (и при отложенном показе) показанные тики имеют исход ``deferred``, а не ``presented``.

        Расхождение, найденное сквозным тестом P7: инструмент считал показанными только ``presented`` и не называл
        ни кадр, державшийся на стекле, ни пропущенные экраном кадры.
        """
        builder = JournalBuilder()
        for tick in (40, 41, 42):
            row = builder.one("screen_tick", tick)
            row.update(outcome="skipped_previous_present_pending")
            for key in ("present_id", "shown_seq", "shown_sensor_ns"):
                row.pop(key)
            builder.remove("screen_presented", tick)
        for record in builder.records:
            if record.get("k") == "screen_tick" and record["outcome"] == "presented":
                record["outcome"] = "deferred"
        found, _ = self.anomalies(builder)
        run = next(a for a in found if a["kind"] == "screen_skip_run")
        self.assertEqual(run["seq"], FIRST_SEQ + 39)  # на стекле застрял последний показанный (отложенный) кадр
        skipped = [a for a in found if a["kind"] == "frame_skipped_by_screen"]
        self.assertIn(FIRST_SEQ + 40, [a["seq"] for a in skipped])

    def test_screen_repeating_each_frame_by_design_is_not_an_anomaly(self) -> None:
        """Экран 120 Гц на 60 к/с и экран 60 Гц на 30 к/с: каждый кадр на двух тиках — норма, а не 60 аномалий."""
        refresh_120_on_60_fps = JournalBuilder(ticks_per_frame=2)
        camera_30_fps = JournalBuilder(period_ns=33_333_333, ticks_per_frame=2)
        for builder in (refresh_120_on_60_fps, camera_30_fps):
            self.assertEqual(self.anomalies(builder)[0], [])

    def test_one_frame_held_much_longer_than_usual_is_found_even_when_repeats_are_normal(self) -> None:
        builder = JournalBuilder(ticks_per_frame=2)
        held = 20
        for tick in (42, 43):  # кадр 21 не показан: его тики снова показывают кадр 20 -> кадр 20 держится на 4 тиках
            row = builder.one("screen_tick", tick)
            row.update(shown_seq=FIRST_SEQ + held, shown_sensor_ns=builder.sensor_ns(held))
        found, _ = self.anomalies(builder)
        repeats = [a for a in found if a["kind"] == "frame_shown_repeatedly"]
        self.assertEqual([a["seq"] for a in repeats], [FIRST_SEQ + held])
        self.assertIn("4 тиках подряд", repeats[0]["text"])
        self.assertIn(FIRST_SEQ + held + 1, [a["seq"] for a in found if a["kind"] == "frame_skipped_by_screen"])

    def test_uneven_present_interval_is_found(self) -> None:
        builder = JournalBuilder()
        for index in range(25, FRAME_COUNT):  # с 25-го показ идёт на 25 мс позже: один длинный интервал
            builder.one("screen_presented", index)["actual_ns"] += 25_000_000
        found, _ = self.anomalies(builder)
        uneven = [a for a in found if a["kind"] == "uneven_present"]
        self.assertEqual(len(uneven), 1)
        self.assertEqual(uneven[0]["seq"], FIRST_SEQ + 25)

    def test_slow_steps_drops_and_missing_pairs_are_found(self) -> None:
        builder = JournalBuilder()
        builder.one("video_step", 10)["cpu_ns"] = 20_000_000
        builder.one("video_step_gpu", 11)["gpu_total_ns"] = 30_000_000
        builder.one("video_step", 12)["wait_ns"] = 40_000_000  # обычное ~0,1 мс + период 16,7 мс = порог ~16,8 мс
        builder.remove("encoder_submit", 20)  # пакет без подачи
        builder.remove_packet(25)  # подача без пакета
        dropped = builder.one("encoder_submit", 35)
        dropped.update(outcome="dropped", drop_reason="encoder_busy")
        builder.remove_packet(35)  # отброшенная подача пакета не ждёт: аномалией «без пакета» быть не должна
        found, _ = self.anomalies(builder)
        by_kind = {a["kind"]: a for a in found}
        self.assertEqual(by_kind["slow_cpu_ns"]["seq"], FIRST_SEQ + 10)
        self.assertIn("порог 8.33 мс = 0.5 x период кадра 16.67 мс", by_kind["slow_cpu_ns"]["text"])
        self.assertEqual(by_kind["slow_gpu_total_ns"]["seq"], FIRST_SEQ + 11)
        self.assertEqual(by_kind["slow_wait_ns"]["seq"], FIRST_SEQ + 12)
        self.assertIn("encoder_busy", by_kind["submit_dropped"]["text"])
        self.assertEqual(by_kind["submit_dropped"]["seq"], FIRST_SEQ + 35)
        self.assertIn(f"file_pts_us={file_pts_us(20)}", by_kind["packet_without_submit"]["text"])
        self.assertEqual(by_kind["submit_without_packet"]["seq"], FIRST_SEQ + 25)
        self.assertEqual(sum(1 for a in found if a["kind"] == "submit_without_packet"), 1)

    def test_file_time_of_anomaly_comes_from_the_packet_record(self) -> None:
        builder = JournalBuilder()
        builder.one("video_step", 30)["cpu_ns"] = 20_000_000
        found, _ = self.anomalies(builder)
        self.assertEqual(found[0]["file_time_us"], file_pts_us(30))
        self.assertAlmostEqual(found[0]["file_time_s"], 0.5, places=4)

    def test_thresholds_file_overrides_defaults_without_rebuild(self) -> None:
        builder = JournalBuilder()
        builder.one("video_step", 10)["cpu_ns"] = 9_000_000
        self.assertEqual([a["kind"] for a in self.anomalies(builder)[0]], ["slow_cpu_ns"])
        custom = self.directory / "thresholds.toml"
        custom.write_text("video_step_cpu_period_fraction = 3.0\n")  # 3 x 16,7 мс = 50 мс
        self.assertEqual(self.anomalies(builder, "--thresholds", str(custom))[0], [])
        for removed_or_unknown in ("video_step_cpu_nss", "video_step_cpu_ns", "reconcile_pts_tolerance_us"):
            custom.write_text(f"{removed_or_unknown} = 1\n")  # старые ключи удалены: загрузчик их отвергает
            code, _, err = run_tool(["anomalies", str(self.directory / "VID_test.journal.jsonl"), "--thresholds", str(custom)])
            self.assertEqual(code, 2)
            self.assertIn(removed_or_unknown, err)

    def test_default_output_is_short_and_limited(self) -> None:
        builder = JournalBuilder()
        for index in range(0, FRAME_COUNT):
            builder.one("video_step", index)["cpu_ns"] = 20_000_000
        journal = self.write(builder)
        code, out, _ = run_tool(["anomalies", str(journal), "--limit", "5"])
        self.assertEqual(code, 0)
        self.assertEqual(len(out.splitlines()), 1 + 5 + 1)  # сводка + 5 строк + «показано 5 из 60»
        self.assertIn("показано 5 из 60", out)


@unittest.skipUnless(HAS_FFMPEG, SKIP_VIDEO_REASON)
class VideoTests(JournalTestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls._video_dir = tempfile.TemporaryDirectory()
        cls.video = Path(cls._video_dir.name) / "VID_test.mp4"
        make_video(cls.video)

    @classmethod
    def tearDownClass(cls) -> None:
        cls._video_dir.cleanup()

    def write(self, builder: JournalBuilder, name: str = "VID_test.journal.jsonl", **kwargs) -> Path:
        apply_real_packet_sizes(builder, self.video)  # журналы описывают настоящее видео: размеры пакетов — из файла
        return super().write(builder, name, **kwargs)

    def reconcile(self, builder: JournalBuilder) -> tuple[int, dict]:
        code, out, _ = run_tool(["reconcile", str(self.write(builder)), "--video", str(self.video), "--json"])
        return code, json.loads(out)

    def test_reconcile_matches_consistent_journal_one_to_one(self) -> None:
        code, result = self.reconcile(JournalBuilder())
        self.assertEqual(code, 0)
        self.assertTrue(result["ok"])
        self.assertEqual((result["journal_packets"], result["file_packets"], result["matched"]), (FRAME_COUNT, FRAME_COUNT, FRAME_COUNT))
        _, text, _ = run_tool(["reconcile", str(self.directory / "VID_test.journal.jsonl"), "--video", str(self.video)])
        self.assertIn("СОШЛОСЬ", text)

    def test_reconcile_names_an_extra_journal_packet(self) -> None:
        builder = JournalBuilder()
        original = next(r for r in builder.records if r["k"] == "muxer_packet" and r["file_pts_us"] == file_pts_us(10))
        builder.records.append({**original, "file_pts_us": file_pts_us(10) + 8_000})  # лишний пакет между кадрами
        code, result = self.reconcile(builder)
        self.assertEqual(code, 1)
        self.assertEqual(result["journal_packets"], FRAME_COUNT + 1)
        self.assertEqual([(m["problem"], m["pts_us"]) for m in result["mismatches"]], [("journal_only", file_pts_us(10) + 8_000)])

    def test_reconcile_names_a_lost_journal_packet(self) -> None:
        builder = JournalBuilder()
        builder.remove_packet(30)
        code, result = self.reconcile(builder)
        self.assertEqual(code, 1)
        self.assertEqual([(m["problem"], m["pts_us"]) for m in result["mismatches"]], [("file_only", file_pts_us(30))])
        self.assertEqual([p["problem"] for p in result["link_problems"]], [])  # подача без пакета — не сбой связи пакетов
        _, text, _ = run_tool(["reconcile", str(self.directory / "VID_test.journal.jsonl"), "--video", str(self.video)])
        self.assertIn(f"pts={file_pts_us(30)} мкс, записи в журнале нет", text)

    def test_reconcile_names_one_packet_shifted_by_one_frame(self) -> None:
        builder = JournalBuilder()
        shifted = next(r for r in builder.records if r["k"] == "muxer_packet" and r["file_pts_us"] == file_pts_us(20))
        shifted["file_pts_us"] += file_pts_us(1)  # на один кадр позже
        code, result = self.reconcile(builder)
        self.assertEqual(code, 1)
        problems = {(m["problem"], m["pts_us"]) for m in result["mismatches"]}
        self.assertIn(("file_only", file_pts_us(20)), problems)
        self.assertIn(("journal_only", file_pts_us(20) + file_pts_us(1)), problems)

    def test_reconcile_names_whole_journal_shifted_by_one_frame(self) -> None:
        builder = JournalBuilder()
        for record in builder.records:
            if record["k"] == "muxer_packet":
                record["file_pts_us"] += file_pts_us(1)
        code, result = self.reconcile(builder)
        self.assertEqual(code, 1)
        self.assertEqual([m["problem"] for m in result["mismatches"]], ["constant_shift"])
        self.assertEqual(result["mismatches"][0]["shift_us"], file_pts_us(1))

    def test_reconcile_requires_submit_camera_frame_and_video_step_for_live_packets(self) -> None:
        builder = JournalBuilder()
        builder.remove("encoder_submit", 5)
        builder.remove("video_step", 6)
        builder.remove("camera_frame", 7)
        code, result = self.reconcile(builder)
        self.assertEqual(code, 1)
        problems = {(p["file_pts_us"], p["problem"]) for p in result["link_problems"]}
        self.assertEqual(problems, {(file_pts_us(5), "no_submit"), (file_pts_us(6), "no_video_step"), (file_pts_us(7), "no_camera_frame")})

    def test_reconcile_with_missing_video_gives_code_2(self) -> None:
        code, _, err = run_tool(["reconcile", str(self.write(JournalBuilder())), "--video", str(self.directory / "нет.mp4")])
        self.assertEqual(code, 2)
        self.assertTrue(err)

    def test_at_resolves_file_time_to_the_right_frame_and_extracts_exactly_that_picture(self) -> None:
        builder = JournalBuilder(pause_after=20, pause_ns=2_000_000_000)  # пауза: связь не арифметикой
        target = 30
        builder.one("video_step", target)["cpu_ns"] = 1_234_567
        target_sensor = builder.sensor_ns(target, 2_000_000_000)
        builder.records.append({"k": "event", "t": target_sensor + 20_000_000, "event": "thermal_changed", "from": "none", "to": "light"})
        builder.records.append({"k": "event", "t": target_sensor + 900_000_000, "event": "stream_degraded"})
        journal = self.write(builder)
        png = self.directory / "frame.png"
        # 0.505 с: между кадрами 30 (0.5 с) и 31 (0.5167 с) — на экране плеера кадр 30
        code, out, _ = run_tool(["at", str(journal), "--file-time", "0.505", "--video", str(self.video), "--frame-out", str(png), "--json"])
        self.assertEqual(code, 0, out)
        result = json.loads(out)
        self.assertEqual(result["frame"]["seq"], FIRST_SEQ + target)
        self.assertEqual(result["frame"]["sensor_ns"], target_sensor)
        self.assertEqual(result["records"]["video_step"][0]["cpu_ns"], 1_234_567)
        self.assertEqual(result["records"]["video_step_gpu"][0]["gpu_total_ns"], 6_000_000)
        self.assertEqual(result["records"]["camera_frame"]["frame_number"], target)
        screen = result["records"]["screen"]
        self.assertEqual([entry["tick"]["tick"] for entry in screen], [target])
        self.assertEqual(screen[0]["presented"]["actual_ns"], target_sensor + 30_000_000)
        self.assertEqual([e["event"] for e in result["window"]["events"]], ["thermal_changed"])  # дальний сбой в окно не входит
        self.assertEqual(result["frame_index_in_video"], target)
        picture = png.read_bytes()
        self.assertEqual(picture, reference_frame_png(self.video, target, self.directory / "ref.png"))
        self.assertNotEqual(picture, reference_frame_png(self.video, target - 1, self.directory / "ref_prev.png"))
        self.assertNotEqual(picture, reference_frame_png(self.video, target + 1, self.directory / "ref_next.png"))

    def test_at_text_output_lists_all_records_of_the_frame(self) -> None:
        code, out, _ = run_tool(["at", str(self.write(JournalBuilder())), "--file-time", "0.25", "--video", str(self.video),
                                 "--frame-out", str(self.directory / "f.png")])
        self.assertEqual(code, 0, out)
        for expected in (f"seq={FIRST_SEQ + 15}", "camera_frame:", "video_step:", "video_step_gpu:", "экран: тик 15 presented", "Картинка файла на этом времени"):
            self.assertIn(expected, out)

    def test_at_fails_loudly_on_ambiguity_and_outside_the_video(self) -> None:
        builder = JournalBuilder()
        twin = {**builder.one("encoder_submit", 30), "pts_ns": 30 * FRAME_PERIOD_NS + 400}  # вторая подача в пределах допуска
        builder.records.append(twin)
        journal = self.write(builder)
        png = self.directory / "never.png"
        code, out, _ = run_tool(["at", str(journal), "--file-time", "0.5", "--video", str(self.video), "--frame-out", str(png)])
        self.assertEqual(code, 1)
        self.assertIn("НЕОДНОЗНАЧНО", out)
        self.assertIn("кадр не выбран", out)  # связь с кадром камеры не угадана
        self.assertTrue(png.exists(), "картинка по времени файла от журнала не зависит и вынимается всё равно")
        code, out, _ = run_tool(["at", str(self.write(JournalBuilder())), "--file-time", "5.0"])
        self.assertEqual(code, 1)
        self.assertIn("нет видеопакета", out)

    def test_every_command_gives_valid_json(self) -> None:
        journal = self.write(JournalBuilder())
        for arguments in (["summary"], ["anomalies"], ["at", "--file-time", "0.1"], ["reconcile", "--video", str(self.video)]):
            command, rest = arguments[0], arguments[1:]
            code, out, _ = run_tool([command, str(journal), *rest, "--json"])
            self.assertEqual(code, 0, (command, out))
            self.assertIsInstance(json.loads(out), dict)


class FakePhone:
    """Подставной adb: журналы и видео как файлы; запоминает все команды, чтобы проверить «ничего не удаляет»."""

    def __init__(self, journal_name: str, journal_bytes: bytes, video_name: str, video_bytes: bytes) -> None:
        root = "/sdcard/Android/data/dev.fasticamera/files/flight-recorder"
        self.files = {f"{root}/{journal_name}": journal_bytes, f"/sdcard/DCIM/Camera/{video_name}": video_bytes}
        self.root = root
        self.commands: list[list[str]] = []
        self.truncate_pulled_by = 0

    def __call__(self, command: list[str]) -> AdbResult:
        self.commands.append(command)
        arguments = command[3:]  # без "adb -s SERIAL"
        if arguments[:3] == ["shell", "ls", "-1"]:
            names = [path.rsplit("/", 1)[1] for path in self.files if path.startswith(arguments[3] + "/")]
            return AdbResult(0, "\n".join(names) + "\n", "") if names or arguments[3] == self.root else AdbResult(1, "", "No such file")
        if arguments[:4] == ["shell", "stat", "-c", "%s"]:
            payload = self.files.get(arguments[4])
            return AdbResult(0, f"{len(payload)}\n", "") if payload is not None else AdbResult(1, "", "No such file")
        if arguments[0] == "pull":
            payload = self.files[arguments[1]]
            target = Path(arguments[2])
            target.write_bytes(payload[: len(payload) - self.truncate_pulled_by])
            return AdbResult(0, "1 file pulled", "")
        raise AssertionError(f"неожиданная команда adb: {command}")


class PullTests(JournalTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.journal_bytes = ("\n".join(JournalBuilder().lines()) + "\n").encode()
        self.phone = FakePhone("VID_test.journal.jsonl", self.journal_bytes, "VID_test.mp4", b"fake-video-bytes")
        self.destination = self.directory / "dest"

    def pull(self, *extra: str) -> tuple[int, str]:
        code, out, _ = run_tool(["pull", "--serial", "FAKE", "--dest", str(self.destination), "--json", *extra], run_adb=self.phone)
        return code, out

    def test_pull_downloads_journal_and_video_with_size_check_and_deletes_nothing(self) -> None:
        code, out = self.pull("--with-video")
        self.assertEqual(code, 0, out)
        self.assertEqual((self.destination / "VID_test.journal.jsonl").read_bytes(), self.journal_bytes)
        self.assertEqual((self.destination / "VID_test.mp4").read_bytes(), b"fake-video-bytes")
        self.assertEqual([row["problem"] for row in json.loads(out)["files"]], [False, False])
        for command in self.phone.commands:
            self.assertIn(command[3], ("shell", "pull"))
            if command[3] == "shell":
                self.assertIn(command[4], ("ls", "stat"), f"на телефоне запрещено менять что-либо: {command}")
        self.assertEqual(len(self.phone.files), 2)  # на телефоне все файлы на месте
        self.assertFalse((self.destination / ".incoming").exists())

    def test_second_pull_skips_what_is_already_on_pc(self) -> None:
        self.pull()
        pulls_before = sum(1 for command in self.phone.commands if command[3] == "pull")
        code, out = self.pull()
        self.assertEqual(code, 0)
        self.assertEqual(sum(1 for command in self.phone.commands if command[3] == "pull"), pulls_before)
        self.assertIn("уже на ПК", json.loads(out)["files"][0]["status"])

    def test_truncated_download_is_a_problem(self) -> None:
        self.phone.truncate_pulled_by = 10
        code, out = self.pull()
        self.assertEqual(code, 1)
        self.assertIn("обрезано", json.loads(out)["files"][0]["status"])

    def test_missing_journal_directory_is_reported(self) -> None:
        self.phone.files.clear()
        self.phone.root = "/нет/такого"
        code, _, err = run_tool(["pull", "--serial", "FAKE", "--dest", str(self.destination)], run_adb=self.phone)
        self.assertEqual(code, 1)
        self.assertIn("каталога журналов нет", err)


class RealEntryPointTests(JournalTestCase):
    def test_script_runs_as_a_program(self) -> None:
        journal = self.write(JournalBuilder())
        completed = subprocess.run([sys.executable, str(SCRIPTS_DIR / "flight_recorder.py"), "summary", str(journal), "--json"],
                                   capture_output=True, text=True, check=False)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertEqual(json.loads(completed.stdout)["counts"]["camera_frame"], FRAME_COUNT)


if __name__ == "__main__":
    unittest.main()
