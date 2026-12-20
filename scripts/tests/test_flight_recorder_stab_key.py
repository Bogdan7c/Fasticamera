"""Тесты sim-04d: ключ потока стабилизатора (``stab_input.stream``) и источник геометрии (``geometry.source``).

Результат, а не вызов: проверяются строка сводки «смен камеры N, смен ключа стабилизатора M, лишних K», пункты ``anomalies`` и
отсутствие пунктов на чистом журнале. Журнал строит ``StabJournalBuilder`` (подача на каждый кадр, ключ ``camera 0, epoch 1``);
сбой подкладывается правкой подач.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from stab_journal_builder import StabJournalBuilder  # noqa: E402

KIND_EXTRA = "stab_key_extra_change"
KIND_ASSUMED = "stab_geometry_assumed"


def set_key(builder: StabJournalBuilder, indexes: range, camera: str, epoch: int) -> None:
    """Подачи ``indexes`` приняты на потоке (``camera``, ``epoch``)."""
    for index in indexes:
        builder.inputs[index]["stream"] = {"camera": camera, "epoch": epoch}


def stream_stopped(builder: StabJournalBuilder, before_index: int) -> None:
    """Действие ``camera_stream_inactive`` между подачей ``before_index - 1`` и подачей ``before_index``."""
    between = (builder.inputs[before_index - 1]["t"] + builder.inputs[before_index]["t"]) // 2
    builder.records.append({"k": "action", "t": between, "action": "camera_stream_inactive"})


class StabKeyCase(base.JournalTestCase):
    def kinds(self, builder: StabJournalBuilder, *kinds: str) -> list[dict]:
        found, _ = self.anomalies(builder)
        return [item for item in found if item["kind"] in kinds]

    def summary_line(self, builder: StabJournalBuilder) -> str:
        _, text, _ = base.run_tool(["summary", str(self.write(builder))])
        [line] = [line for line in text.split("\n") if "ключ потока стабилизатора" in line]
        return line.strip()


class StreamKeyTests(StabKeyCase):
    def test_a_clean_journal_has_zero_changes_and_no_anomalies(self) -> None:
        builder = StabJournalBuilder()
        self.assertEqual(self.kinds(builder, KIND_EXTRA, KIND_ASSUMED), [])
        self.assertEqual(self.summary_line(builder), "ключ потока стабилизатора: смен камеры 0, смен ключа стабилизатора 0, лишних 0")

    def test_the_same_camera_with_a_new_epoch_and_no_stop_is_an_extra_change(self) -> None:
        builder = StabJournalBuilder()
        set_key(builder, range(20, 40), "0", 2)
        [found] = self.kinds(builder, KIND_EXTRA)
        self.assertEqual(found["seq"], base.FIRST_SEQ + 20)
        self.assertIn("(камера 0, эпоха 1) -> (камера 0, эпоха 2)", found["text"])
        self.assertIn("потока никто не останавливал", found["text"])
        self.assertEqual(self.summary_line(builder), "ключ потока стабилизатора: смен камеры 0, смен ключа стабилизатора 1, лишних 1")

    def test_a_camera_change_is_legal_even_when_the_epoch_changed_once(self) -> None:
        builder = StabJournalBuilder()
        set_key(builder, range(20, 40), "1", 2)
        self.assertEqual(self.kinds(builder, KIND_EXTRA), [])
        self.assertEqual(self.summary_line(builder), "ключ потока стабилизатора: смен камеры 1, смен ключа стабилизатора 1, лишних 0")

    def test_a_new_stream_of_the_same_camera_is_legal_only_when_the_stream_was_stopped_between_the_frames(self) -> None:
        builder = StabJournalBuilder()
        set_key(builder, range(20, 40), "0", 2)
        stream_stopped(builder, 20)
        self.assertEqual(self.kinds(builder, KIND_EXTRA), [])
        self.assertEqual(self.summary_line(builder), "ключ потока стабилизатора: смен камеры 0, смен ключа стабилизатора 1, лишних 0")

    def test_a_stop_that_happened_earlier_does_not_excuse_a_later_change(self) -> None:
        builder = StabJournalBuilder()
        set_key(builder, range(10, 40), "0", 2)
        stream_stopped(builder, 10)  # законная смена на кадре 10
        set_key(builder, range(25, 40), "0", 3)  # а на кадре 25 поток никто не останавливал
        [found] = self.kinds(builder, KIND_EXTRA)
        self.assertEqual(found["seq"], base.FIRST_SEQ + 25)
        self.assertEqual(self.summary_line(builder), "ключ потока стабилизатора: смен камеры 0, смен ключа стабилизатора 2, лишних 1")

    def test_the_picture_of_a_real_flip_session_is_four_camera_changes_eight_key_changes_four_extra(self) -> None:
        # Как на настоящей записи 4K60: после каждой смены камеры эпоха ещё раз менялась без остановки потока.
        builder = StabJournalBuilder()
        plan = [(5, "3", 1), (10, "3", 2), (15, "2", 2), (20, "2", 3), (25, "1", 4), (30, "1", 5), (35, "2", 6), (38, "2", 7)]
        for start, camera, epoch in plan:
            set_key(builder, range(start, 40), camera, epoch)
        found = self.kinds(builder, KIND_EXTRA)
        self.assertEqual([item["seq"] - base.FIRST_SEQ for item in found], [10, 20, 30, 38])
        self.assertEqual(self.summary_line(builder), "ключ потока стабилизатора: смен камеры 4, смен ключа стабилизатора 8, лишних 4")

    def test_the_order_is_by_seq_not_by_the_order_of_lines_in_the_file(self) -> None:
        builder = StabJournalBuilder()
        set_key(builder, range(20, 40), "0", 2)
        builder.inputs[20]["t"] = builder.inputs[39]["t"] + 1_000_000  # запись подачи 20 попала в файл позже подачи 39
        [found] = self.kinds(builder, KIND_EXTRA)
        self.assertEqual(found["seq"], base.FIRST_SEQ + 20)
        self.assertIn("смен ключа стабилизатора 1, лишних 1", self.summary_line(builder))

    def test_an_old_journal_without_stream_keys_reads_as_before(self) -> None:
        builder = StabJournalBuilder()
        for record in builder.inputs.values():
            del record["stream"]
        self.assertEqual(self.kinds(builder, KIND_EXTRA, KIND_ASSUMED), [])
        self.assertEqual(self.summary_line(builder), "ключ потока стабилизатора: в подачах ключа нет (журнал старше sim-04d)")

    def test_summary_json_carries_the_numbers(self) -> None:
        builder = StabJournalBuilder()
        set_key(builder, range(20, 40), "0", 2)
        _, out, _ = base.run_tool(["summary", str(self.write(builder)), "--json"])
        keys = json.loads(out)["stabilization"]["stream_keys"]
        self.assertEqual((keys["camera_changes"], keys["key_changes"], keys["extra_key_changes"]), (0, 1, 1))


class GeometrySourceTests(StabKeyCase):
    def set_source(self, builder: StabJournalBuilder, indexes: range, source: str, camera: str = "0") -> None:
        for index in indexes:
            builder.inputs[index]["geometry"]["source"] = source
            builder.inputs[index]["stream"] = {"camera": camera, "epoch": 1}

    def test_assumed_geometry_is_an_anomaly_per_camera_with_the_number_of_frames(self) -> None:
        builder = StabJournalBuilder()
        self.set_source(builder, range(0, 10), "assumed", camera="0")
        self.set_source(builder, range(10, 14), "assumed", camera="1")
        self.set_source(builder, range(14, 40), "profile", camera="1")
        found = self.kinds(builder, KIND_ASSUMED)
        self.assertEqual(len(found), 2)
        self.assertIn("камеры 0 придумана", found[0]["text"])
        self.assertIn("10 кадров подачи", found[0]["text"])
        self.assertIn("камеры 1 придумана", found[1]["text"])
        self.assertIn("4 кадров подачи", found[1]["text"])
        self.assertIn("камера 0: 10 кадров, камера 1: 4 кадров", self.summary_line_all(builder))

    def summary_line_all(self, builder: StabJournalBuilder) -> str:
        _, text, _ = base.run_tool(["summary", str(self.write(builder))])
        [line] = [line for line in text.split("\n") if "geometry.source=assumed" in line]
        return line

    def test_profile_geometry_and_old_journals_without_the_field_give_no_anomaly(self) -> None:
        builder = StabJournalBuilder()
        self.set_source(builder, range(0, 40), "profile")
        self.assertEqual(self.kinds(builder, KIND_ASSUMED), [])
        old = StabJournalBuilder()  # поля source нет вовсе
        self.assertEqual(self.kinds(old, KIND_ASSUMED), [])
        _, text, _ = base.run_tool(["summary", str(self.write(old))])
        self.assertNotIn("geometry.source=assumed", text)


if __name__ == "__main__":
    unittest.main()
