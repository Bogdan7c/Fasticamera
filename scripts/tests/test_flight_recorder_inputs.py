"""Тесты sim-05: схема 3 журнала (сквозной номер ``n``, потери с кадрами), команда ``inputs`` и перечень видов-входов.

Результат, а не вызов: каждый тест проверяет то, что инструмент сказал человеку — порядок и кадры входов, номера дыр, названные
кадры потерь, индекс кадра и часть сцены, коды выхода. Журнал схемы 3 строит ``Schema3Journal``: журнал сцены sim-04
(``SceneJournalBuilder``) с номерами ``n``, присвоенными в порядке файла (как их выдаёт приёмник телефона), и записями-входами,
у которых время и номера заданы тестом.
"""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import stab_journal_builder as stab  # noqa: E402
import test_flight_recorder as base  # noqa: E402
from flight_recorder_input_kinds import InputKindName, InputKindsError, input_kind_of, input_kinds, load_input_kinds  # noqa: E402
from flight_recorder_stab import gyro_points_of_record  # noqa: E402
from test_flight_recorder_scene import FIRST_SEQUENCE, SCENE_ID, SceneJournalBuilder, SceneTestCase, sensor_ns_of, write_scene_directory  # noqa: E402

FIRST_ORDINAL = 1000  # номера не начинаются с нуля: счётчик журнала не сбрасывается между файлами
WARM_UP_END_SEQ = FIRST_SEQUENCE + 20  # кадр, на котором кончился разгон у SceneJournalBuilder по умолчанию
SCENE_FRAMES = 40


def seq_t(seq: int, offset_ns: int = 3_000_000) -> int:
    """Момент записи между кадрами: ``offset_ns`` после метки сенсора кадра ``seq`` (раньше самой записи ``camera_frame``, +5 мс)."""
    return sensor_ns_of(seq) + offset_ns


def anchor(seq: int, *, with_seq: bool = True) -> dict:
    """Поле ``after`` действия: кадр, который владелец последним обработал (E135)."""
    return {"sensor_ns": sensor_ns_of(seq), **({"seq": seq, "frame_number": seq} if with_seq else {})}


class Schema3Journal(SceneJournalBuilder):
    """Журнал сцены схемы 3: ``n`` присваивается один раз при записи, в порядке времени (порядок файла)."""

    def __init__(self, frame_count: int = SCENE_FRAMES, **kwargs) -> None:
        super().__init__(frame_count, **kwargs)
        self.header["schema"] = 3
        self.added: list[dict] = []

    def add(self, record: dict) -> dict:
        self.records.append(record)
        return record

    def number(self) -> None:
        """Присваивает ``n`` всем записям в порядке времени. Вызывается один раз — перед записью файла."""
        ordered = sorted(self.records, key=lambda record: record["t"])
        for ordinal, record in enumerate(ordered, start=FIRST_ORDINAL):
            record["n"] = ordinal

    def write(self, path: Path, *, footer: bool = True) -> Path:
        self.number()
        return super().write(path, footer=footer)

    def ordinal_of(self, record: dict) -> int:
        return record["n"]


def standard_inputs(builder: Schema3Journal) -> dict[str, dict]:
    """Набор входов на известных кадрах; возвращает записи по именам, чтобы тест мог сослаться на их номера."""
    inputs = {
        "state": builder.add({"k": "settings_state", "t": STARTED_BEFORE_FRAMES, "settings": {"fps": 60}, "pinned": [], "cause": "journal_file_start"}),
        "bias_in_warm_up": builder.add({"k": "action", "t": seq_t(125), "action": "exposure_bias", "ev": 0.5, "after": anchor(125)}),
        "settings": builder.add({"k": "settings_change", "t": seq_t(130, 6_000_000), "changes": [{"path": "video.stabilization", "value": "on"}]}),
        "delivery": builder.add({"k": "sensor_delivery", "t": seq_t(132), "consumer": "stabilizer", "seq": 132, "sensor_ns": sensor_ns_of(132),
                                 "gyro_until_ns": sensor_ns_of(132), "window": "complete"}),
        "torch_useful": builder.add({"k": "action", "t": seq_t(145), "action": "torch", "lit": True, "after": anchor(145)}),
        "zoom_decision": builder.add({"k": "action", "t": seq_t(146), "action": "zoom", "ratio": 2.0}),  # решение, не вход
    }
    return inputs


STARTED_BEFORE_FRAMES = sensor_ns_of(FIRST_SEQUENCE) - 2_000  # раньше первого кадра сцены (но позже начала записи журнала)


class Schema3TestCase(SceneTestCase):
    def schema3_journal(self, builder: Schema3Journal) -> Path:
        return builder.write(self.directory / f"{SCENE_ID}.journal.jsonl")

    def inputs_json(self, builder: Schema3Journal, *extra: str) -> tuple[int, dict]:
        code, out, _ = base.run_tool(["inputs", str(self.schema3_journal(builder)), "--json", *extra])
        return code, json.loads(out)

    def scene_directory(self, *, warm_up: dict | None = None, last_seq: int = FIRST_SEQUENCE + SCENE_FRAMES - 1) -> Path:
        """Каталог сцены с кадрами от первого до ``last_seq`` и (по желанию) блоком ``warm_up`` манифеста."""
        directory = write_scene_directory(self.directory / "scene", list(range(FIRST_SEQUENCE, last_seq + 1)))
        if warm_up is not None:
            manifest = json.loads((directory / "series.json").read_text(encoding="utf-8"))
            manifest["warm_up"] = warm_up
            (directory / "series.json").write_text(json.dumps(manifest), encoding="utf-8")
        return directory


REACHED_AT_BOUNDARY = {"duration_nanos": 3_000_000_000, "ends": {"state": "reached", "frame": {"stream": "main", "sequence": WARM_UP_END_SEQ, "sensor_timestamp": sensor_ns_of(WARM_UP_END_SEQ)}}}


class InputsCommandTests(Schema3TestCase):
    def test_inputs_come_by_ascending_n_even_when_the_file_order_differs(self) -> None:
        builder = Schema3Journal()
        first_in_file = builder.add({"k": "action", "t": seq_t(125), "action": "torch", "lit": True, "after": anchor(124)})
        second_in_file = builder.add({"k": "action", "t": seq_t(126), "action": "torch", "lit": False, "after": anchor(125)})
        builder.number()
        # Номера меняются местами: вход, попавший в файл позже, получил номер раньше (разные полосы сливаются по времени постановки).
        first_in_file["n"], second_in_file["n"] = second_in_file["n"], first_in_file["n"]
        path = self.directory / "j.journal.jsonl"
        ordered = sorted(builder.records, key=lambda record: record["t"])
        path.write_text("\n".join(json.dumps(row) for row in [builder.header, *ordered]) + "\n", encoding="utf-8")
        code, out, _ = base.run_tool(["inputs", str(path), "--kind", "torch", "--json"])
        self.assertEqual(code, 0)
        shown = json.loads(out)["inputs"]
        self.assertEqual([entry["n"] for entry in shown], sorted(entry["n"] for entry in shown))
        self.assertEqual([entry["content"] for entry in shown], ["lit=false", "lit=true"], "порядок по n, а не по строкам файла")

    def test_non_inputs_are_not_listed_and_kinds_are_counted(self) -> None:
        builder = Schema3Journal()
        standard_inputs(builder)
        code, report = self.inputs_json(builder, "--limit", "0")
        self.assertEqual(code, 0)
        by_kind = report["by_kind"]
        self.assertEqual(by_kind["action/exposure_bias"], 1)
        self.assertEqual(by_kind["action/torch"], 1)
        self.assertEqual(by_kind["settings_change"], 1)
        self.assertEqual(by_kind["settings_state"], 1)
        self.assertEqual(by_kind["sensor_delivery"], 1)
        self.assertEqual(by_kind["camera_frame"], SCENE_FRAMES + 3, "кадры сцены и три кадра предыстории")
        self.assertNotIn("action/zoom", by_kind, "применённый зум — решение, а не вход")
        self.assertFalse(any(entry["kind"].startswith("event/") for entry in report["inputs"]), "события сцены — не входы")

    def test_frame_comes_from_after_from_own_seq_and_from_the_previous_camera_frame_by_n(self) -> None:
        builder = Schema3Journal()
        inputs = standard_inputs(builder)
        _, report = self.inputs_json(builder, "--limit", "0")
        by_ordinal = {entry["n"]: entry for entry in report["inputs"]}
        bias = by_ordinal[inputs["bias_in_warm_up"]["n"]]["frame"]
        self.assertEqual((bias["source"], bias["seq"], bias["sensor_ns"], bias["frame_number"]), ("after", 125, sensor_ns_of(125), 125))
        delivery = by_ordinal[inputs["delivery"]["n"]]["frame"]
        self.assertEqual((delivery["source"], delivery["seq"]), ("own", 132))
        settings = by_ordinal[inputs["settings"]["n"]]["frame"]
        # Настройка записана через 6 мс после метки кадра 130: запись camera_frame кадра 130 (+5 мс) стоит раньше неё, кадр 131 позже.
        self.assertEqual((settings["source"], settings["seq"]), ("by_n", 130))
        state = by_ordinal[inputs["state"]["n"]]["frame"]
        self.assertEqual((state["source"], state["seq"]), ("by_n", FIRST_SEQUENCE - 1), "состояние в начале файла — после последнего кадра предыстории")

    def test_an_input_before_any_frame_says_so(self) -> None:
        builder = Schema3Journal()
        early = builder.add({"k": "settings_state", "t": base.BOOT_BASE_NS - 10_000_000_000, "settings": {}, "pinned": [], "cause": "journal_file_start"})
        _, report = self.inputs_json(builder, "--limit", "0", "--kind", "settings_state")
        entry = next(entry for entry in report["inputs"] if entry["n"] == early["n"])
        self.assertEqual((entry["frame"]["source"], entry["frame"]["seq"]), ("before_first_frame", None))
        _, out, _ = base.run_tool(["inputs", str(self.directory / f"{SCENE_ID}.journal.jsonl"), "--kind", "settings_state"])
        self.assertIn("до первого кадра (по n)", out)

    def test_cause_is_shown_only_for_the_state_repeated_at_the_file_start(self) -> None:
        builder = Schema3Journal()
        inputs = standard_inputs(builder)
        _, report = self.inputs_json(builder, "--limit", "0")
        causes = {entry["n"]: entry["cause"] for entry in report["inputs"]}
        self.assertEqual(causes[inputs["state"]["n"]], "journal_file_start")
        self.assertIsNone(causes[inputs["torch_useful"]["n"]], "обычная команда причины не несёт")
        _, out, _ = base.run_tool(["inputs", str(self.directory / f"{SCENE_ID}.journal.jsonl"), "--kind", "settings_state"])
        self.assertIn("причина: journal_file_start", out)

    def test_text_row_names_n_kind_frame_and_content(self) -> None:
        builder = Schema3Journal()
        inputs = standard_inputs(builder)
        path = self.schema3_journal(builder)
        _, out, _ = base.run_tool(["inputs", str(path), "--kind", "action/exposure_bias"])
        self.assertIn(f"n={inputs['bias_in_warm_up']['n']}", out)
        self.assertIn("action/exposure_bias", out)
        self.assertIn(f"после кадра seq=125 sensor_ns={sensor_ns_of(125)}", out)
        self.assertIn("ev=0.5", out)
        _, out, _ = base.run_tool(["inputs", str(path), "--kind", "settings_change"])
        self.assertIn("после camera_frame seq=130 (по n)", out)

    def test_kind_filter_accepts_full_name_k_and_subkind_and_refuses_unknown(self) -> None:
        builder = Schema3Journal()
        standard_inputs(builder)
        expected_kinds = {
            "action/torch": {"action/torch"},  # полное имя
            "torch": {"action/torch"},  # только подвид
            "action": {"action/exposure_bias", "action/torch"},  # поле k целиком
            "settings_change": {"settings_change"},
        }
        for wanted, kinds in expected_kinds.items():
            _, report = self.inputs_json(builder, "--kind", wanted)
            self.assertEqual({entry["kind"] for entry in report["inputs"]}, kinds, wanted)
            self.assertEqual(report["matched"], len(report["inputs"]), wanted)
        code, out, err = base.run_tool(["inputs", str(self.directory / f"{SCENE_ID}.journal.jsonl"), "--kind", "zoom"])
        self.assertEqual(code, 64)
        self.assertEqual(out, "")
        self.assertIn("неизвестный вид входа", err)
        self.assertIn("action/record_start", err, "в ответе перечень известных видов")

    def test_limit_cuts_the_list_but_not_the_counts(self) -> None:
        builder = Schema3Journal()
        standard_inputs(builder)
        _, report = self.inputs_json(builder, "--limit", "2")
        self.assertEqual((report["shown"], len(report["inputs"])), (2, 2))
        self.assertGreater(report["matched"], 2)
        self.assertEqual(report["total_inputs"], sum(report["by_kind"].values()))
        code, out, _ = base.run_tool(["inputs", str(self.directory / f"{SCENE_ID}.journal.jsonl"), "--limit", "2"])
        self.assertEqual(code, 0)
        self.assertIn("--limit 0", out)
        self.assertEqual(base.run_tool(["inputs", str(self.directory / f"{SCENE_ID}.journal.jsonl"), "--limit", "-1"])[0], 64)

    def test_journal_schema_2_says_there_are_no_inputs(self) -> None:
        journal = self.scene_journal(SceneJournalBuilder())  # схема 2
        code, out, _ = base.run_tool(["inputs", str(journal)])
        self.assertEqual(code, 1)
        self.assertEqual(out.strip(), "входов в журнале нет (схема 2)")
        code, out, _ = base.run_tool(["inputs", str(journal), "--json"])
        report = json.loads(out)
        self.assertEqual((code, report["available"], report["inputs"], report["schema"]), (1, False, [], 2))
        self.assertEqual(report["problems"], ["входов в журнале нет (схема 2)"])

    def test_unknown_schema_4_is_refused_with_code_3(self) -> None:
        builder = Schema3Journal()
        builder.header["schema"] = 4
        code, out, err = base.run_tool(["inputs", str(self.schema3_journal(builder))])
        self.assertEqual((code, out), (3, ""))
        self.assertIn("схема", err)

    def test_an_input_without_n_is_skipped_with_a_warning(self) -> None:
        builder = Schema3Journal()
        builder.add({"k": "action", "t": seq_t(125), "action": "torch", "lit": True, "after": anchor(125)})
        builder.number()
        builder.add({"k": "action", "t": seq_t(126), "action": "torch", "lit": False, "after": anchor(126)})  # без n: номер не присвоен
        path = self.directory / "j.journal.jsonl"
        ordered = sorted(builder.records, key=lambda record: record["t"])
        path.write_text("\n".join(json.dumps(row) for row in [builder.header, *ordered]) + "\n", encoding="utf-8")
        _, out, _ = base.run_tool(["inputs", str(path), "--kind", "torch", "--json"])
        report = json.loads(out)
        self.assertEqual([entry["content"] for entry in report["inputs"]], ["lit=true"])
        self.assertTrue(any("без номера n: 1" in warning for warning in report["warnings"]))


class InputsWithSceneTests(Schema3TestCase):
    def test_scene_gives_the_frame_index_and_the_part_of_the_scene(self) -> None:
        builder = Schema3Journal()
        inputs = standard_inputs(builder)
        before_scene = builder.add({"k": "action", "t": seq_t(FIRST_SEQUENCE - 2), "action": "torch", "lit": True, "after": anchor(FIRST_SEQUENCE - 2)})
        scene = self.scene_directory(warm_up=REACHED_AT_BOUNDARY)
        code, report = self.inputs_json(builder, "--scene", str(scene), "--limit", "0")
        self.assertEqual(code, 0)
        by_ordinal = {entry["n"]: entry["scene"] for entry in report["inputs"]}
        self.assertEqual(by_ordinal[inputs["bias_in_warm_up"]["n"]], {"scene_index": 125 - FIRST_SEQUENCE, "part": "разгон"})
        self.assertEqual(by_ordinal[inputs["delivery"]["n"]], {"scene_index": 132 - FIRST_SEQUENCE, "part": "разгон"})
        self.assertEqual(by_ordinal[inputs["torch_useful"]["n"]], {"scene_index": 145 - FIRST_SEQUENCE, "part": "полезная часть"})
        self.assertEqual(by_ordinal[before_scene["n"]], {"scene_index": None, "part": "до сцены"})
        self.assertEqual(report["scene"]["warm_up"], {"end_sequence": WARM_UP_END_SEQ, "never_ended": False, "source": "series.json"})
        self.assertEqual(report["scene"]["frames"], SCENE_FRAMES)

    def test_boundary_frame_itself_is_the_first_useful_frame(self) -> None:
        builder = Schema3Journal()
        last_in_warm_up = builder.add({"k": "action", "t": seq_t(WARM_UP_END_SEQ - 1), "action": "torch", "lit": True, "after": anchor(WARM_UP_END_SEQ - 1)})
        first_useful = builder.add({"k": "action", "t": seq_t(WARM_UP_END_SEQ), "action": "torch", "lit": False, "after": anchor(WARM_UP_END_SEQ)})
        _, report = self.inputs_json(builder, "--scene", str(self.scene_directory(warm_up=REACHED_AT_BOUNDARY)), "--kind", "torch")
        parts = {entry["n"]: entry["scene"]["part"] for entry in report["inputs"]}
        self.assertEqual((parts[last_in_warm_up["n"]], parts[first_useful["n"]]), ("разгон", "полезная часть"))

    def test_text_shows_scene_frame_number_and_part(self) -> None:
        builder = Schema3Journal()
        standard_inputs(builder)
        path = self.schema3_journal(builder)
        _, out, _ = base.run_tool(["inputs", str(path), "--scene", str(self.scene_directory(warm_up=REACHED_AT_BOUNDARY)), "--kind", "torch"])
        self.assertIn(f"сцена: кадр №{145 - FIRST_SEQUENCE} (полезная часть)", out)
        self.assertIn(f"полезная часть с кадра seq={WARM_UP_END_SEQ}", out)

    def test_after_without_seq_is_resolved_by_the_sensor_time_of_the_scene_frame(self) -> None:
        builder = Schema3Journal()
        entry = builder.add({"k": "action", "t": seq_t(150), "action": "torch", "lit": True, "after": anchor(150, with_seq=False)})
        _, report = self.inputs_json(builder, "--scene", str(self.scene_directory(warm_up=REACHED_AT_BOUNDARY)), "--kind", "torch")
        shown = next(item for item in report["inputs"] if item["n"] == entry["n"])
        self.assertEqual(shown["frame"]["seq"], 150)
        self.assertEqual(shown["scene"], {"scene_index": 150 - FIRST_SEQUENCE, "part": "полезная часть"})

    def test_a_key_without_seq_between_scene_frames_names_both_neighbours_and_acts_from_the_next(self) -> None:
        # Последний кадр уходящей камеры на смене объектива: в сцене его нет, метка лежит между двумя кадрами сцены.
        builder = Schema3Journal()
        between = builder.add({"k": "action", "t": seq_t(150), "action": "torch", "lit": True,
                               "after": {"sensor_ns": sensor_ns_of(150) + 1_000}})
        before = builder.add({"k": "action", "t": seq_t(150), "action": "torch", "lit": False,
                              "after": {"sensor_ns": sensor_ns_of(FIRST_SEQUENCE) - 1_000}})
        after = builder.add({"k": "action", "t": seq_t(150), "action": "torch", "lit": True,
                             "after": {"sensor_ns": sensor_ns_of(FIRST_SEQUENCE + SCENE_FRAMES - 1) + 1_000}})
        scene = str(self.scene_directory(warm_up=REACHED_AT_BOUNDARY))
        _, report = self.inputs_json(builder, "--scene", scene, "--kind", "torch")
        places = {entry["n"]: entry["scene"] for entry in report["inputs"]}
        self.assertEqual(places[between["n"]], {"scene_index": None, "part": "между кадрами",
                                                "between": [150 - FIRST_SEQUENCE, 151 - FIRST_SEQUENCE]})
        self.assertEqual(places[before["n"]], {"scene_index": None, "part": "до сцены"})
        self.assertEqual(places[after["n"]], {"scene_index": None, "part": "после сцены"})
        path = self.schema3_journal(builder)
        _, out, _ = base.run_tool(["inputs", str(path), "--scene", scene, "--kind", "torch"])
        self.assertIn(f"между №{150 - FIRST_SEQUENCE} и №{151 - FIRST_SEQUENCE} — действует с №{151 - FIRST_SEQUENCE}", out)

    def test_boundary_falls_back_to_the_journal_event_when_the_manifest_has_no_warm_up(self) -> None:
        builder = Schema3Journal()  # scene_warm_up_ended на кадре WARM_UP_END_SEQ
        entry = builder.add({"k": "action", "t": seq_t(145), "action": "torch", "lit": True, "after": anchor(145)})
        _, report = self.inputs_json(builder, "--scene", str(self.scene_directory()), "--kind", "torch")
        self.assertEqual(report["scene"]["warm_up"]["source"], "событие scene_warm_up_ended журнала")
        self.assertEqual(report["inputs"][0]["scene"]["part"], "полезная часть")
        self.assertEqual(report["inputs"][0]["n"], entry["n"])

    def test_unreached_warm_up_means_the_whole_scene_is_warm_up(self) -> None:
        builder = Schema3Journal(warm_up_ended_at=None)
        builder.add({"k": "action", "t": seq_t(150), "action": "torch", "lit": True, "after": anchor(150)})
        unreached = {"duration_nanos": 3_000_000_000, "ends": {"state": "not_reached"}}
        code, report = self.inputs_json(builder, "--scene", str(self.scene_directory(warm_up=unreached)), "--kind", "torch")
        self.assertEqual(code, 0)
        self.assertEqual(report["inputs"][0]["scene"]["part"], "разгон")
        self.assertTrue(report["scene"]["warm_up"]["never_ended"])

    def test_unknown_boundary_is_said_not_guessed(self) -> None:
        builder = Schema3Journal(warm_up_ended_at=None)
        builder.add({"k": "action", "t": seq_t(150), "action": "torch", "lit": True, "after": anchor(150)})
        _, report = self.inputs_json(builder, "--scene", str(self.scene_directory()), "--kind", "torch")
        self.assertEqual(report["inputs"][0]["scene"]["part"], "граница разгона неизвестна")
        self.assertEqual(report["scene"]["warm_up"]["source"], "нет")

    def test_directory_without_frame_indexes_is_an_error_with_code_2(self) -> None:
        builder = Schema3Journal()
        empty = self.directory / "not-a-scene"
        empty.mkdir()
        code, out, err = base.run_tool(["inputs", str(self.schema3_journal(builder)), "--scene", str(empty)])
        self.assertEqual((code, out), (2, ""))
        self.assertIn("нет индекса кадров", err)


class OrdinalsAndLossesTests(Schema3TestCase):
    def numbered(self, builder: Schema3Journal) -> Path:
        return self.schema3_journal(builder)

    def drop_records(self, builder: Schema3Journal, ordinals: list[int]) -> None:
        """Потеря записей: они пронумерованы, но в файл не попали — в ``n`` остаётся дыра."""
        builder.number()
        builder.records = [record for record in builder.records if record["n"] not in ordinals]
        builder.number = lambda: None  # номера уже стоят: повторно не присваивать

    def test_summary_shows_the_schema_and_a_clean_journal_has_no_holes(self) -> None:
        builder = Schema3Journal()
        standard_inputs(builder)
        code, out, _ = base.run_tool(["summary", str(self.numbered(builder)), "--json"])
        report = json.loads(out)
        self.assertEqual((code, report["schema"]), (0, 3))
        ordinals = report["ordinals"]
        self.assertEqual((ordinals["applicable"], ordinals["holes"], ordinals["duplicates"], ordinals["records_without_n"]), (True, 0, 0, 0))
        self.assertEqual((ordinals["first_n"], ordinals["records_with_n"]), (FIRST_ORDINAL, len(builder.records)))
        self.assertEqual(ordinals["last_n"], FIRST_ORDINAL + len(builder.records) - 1)
        self.assertEqual(report["inputs"]["by_kind"]["action/torch"], 1)

    def test_a_hole_in_n_is_a_lost_record_and_the_summary_names_the_numbers(self) -> None:
        builder = Schema3Journal()
        builder.number()
        self.drop_records(builder, [FIRST_ORDINAL + 10, FIRST_ORDINAL + 11, FIRST_ORDINAL + 20])
        code, out, _ = base.run_tool(["summary", str(self.numbered(builder)), "--json"])
        ordinals = json.loads(out)["ordinals"]
        self.assertEqual(code, 0)
        self.assertEqual((ordinals["holes"], ordinals["hole_ranges"], ordinals["hole_range_count"]), (3, [[FIRST_ORDINAL + 10, FIRST_ORDINAL + 11], [FIRST_ORDINAL + 20, FIRST_ORDINAL + 20]], 2))
        _, text, _ = base.run_tool(["summary", str(self.numbered(builder))])
        self.assertIn(f"дыр 3 (потерянные записи; номера {FIRST_ORDINAL + 10}..{FIRST_ORDINAL + 11}, {FIRST_ORDINAL + 20})", text)

    def test_duplicate_and_missing_n_are_reported(self) -> None:
        builder = Schema3Journal()
        builder.number()
        builder.records[5]["n"] = builder.records[6]["n"]  # склейка двух файлов: номер встретился дважды
        del builder.records[7]["n"]
        builder.number = lambda: None
        code, out, _ = base.run_tool(["summary", str(self.numbered(builder)), "--json"])
        ordinals = json.loads(out)["ordinals"]
        self.assertEqual((code, ordinals["duplicates"], ordinals["records_without_n"]), (0, 1, 1))
        _, text, _ = base.run_tool(["summary", str(self.numbered(builder))])
        self.assertIn("повторяющихся номеров n: 1", text)
        self.assertIn("записей без номера n в журнале схемы 3: 1", text)

    def test_schema_2_summary_says_numbers_and_inputs_are_absent(self) -> None:
        journal = self.scene_journal(SceneJournalBuilder())
        _, out, _ = base.run_tool(["summary", str(journal), "--json"])
        report = json.loads(out)
        self.assertEqual((report["schema"], report["ordinals"], report["inputs"]), (2, {"applicable": False}, None))
        _, text, _ = base.run_tool(["summary", str(journal)])
        self.assertIn("схема журнала 2 (без номеров n и входов)", text)

    def lost_event(self, builder: Schema3Journal, **fields) -> dict:
        return builder.add({"k": "event", "t": seq_t(140, 9_000_000), "event": "journal_records_lost", **fields})

    def test_lost_records_name_their_numbers_and_frames_in_summary_and_anomalies(self) -> None:
        builder = Schema3Journal()
        self.lost_event(builder, count=3, first_n=FIRST_ORDINAL + 40, last_n=FIRST_ORDINAL + 42,
                        first_frame={"seq": 130, "sensor_ns": sensor_ns_of(130)}, last_frame={"seq": 132, "sensor_ns": sensor_ns_of(132)}, without_frame_key=1)
        path = self.numbered(builder)
        _, out, _ = base.run_tool(["summary", str(path), "--json"])
        events = json.loads(out)["records_lost"]["events"]
        self.assertEqual(events, [{"t": events[0]["t"], "lane": "base", "count": 3, "first_n": FIRST_ORDINAL + 40, "last_n": FIRST_ORDINAL + 42,
                                   "first_frame": {"seq": 130, "sensor_ns": sensor_ns_of(130)}, "last_frame": {"seq": 132, "sensor_ns": sensor_ns_of(132)}, "without_frame_key": 1}])
        _, text, _ = base.run_tool(["summary", str(path)])
        self.assertIn("потеря: потеряно записей 3 (полоса base), номера n 1040..1042, кадры seq 130..132, без ключа кадра 1", text)
        _, out, _ = base.run_tool(["anomalies", str(path), "--limit", "0", "--json"])
        lost = [a for a in json.loads(out)["anomalies"] if a["kind"] == "event:journal_records_lost"]
        self.assertEqual(len(lost), 1)
        self.assertIn("кадры seq 130..132", lost[0]["text"])
        self.assertEqual((lost[0]["seq"], lost[0]["sensor_ns"]), (130, sensor_ns_of(130)), "аномалия привязана к первому названному кадру потери")

    def test_a_loss_without_details_keeps_working_as_before(self) -> None:
        builder = Schema3Journal()
        self.lost_event(builder, count=7, lane="stabilization")
        path = self.numbered(builder)
        _, out, _ = base.run_tool(["anomalies", str(path), "--limit", "0", "--json"])
        lost = [a for a in json.loads(out)["anomalies"] if a["kind"] == "event:journal_records_lost"]
        self.assertEqual(len(lost), 1)
        self.assertIn("потеряно записей 7 (полоса stabilization)", lost[0]["text"])
        self.assertNotIn("кадры", lost[0]["text"])
        self.assertIsNone(lost[0]["seq"])

    def test_loss_with_only_sensor_time_names_the_sensor_time(self) -> None:
        builder = Schema3Journal()
        self.lost_event(builder, count=1, first_frame={"sensor_ns": 5}, last_frame={"sensor_ns": 9})
        _, out, _ = base.run_tool(["summary", str(self.numbered(builder))])
        self.assertIn("кадры sensor_ns 5..9", out)


class GyroSamplesCountTests(base.JournalTestCase):
    def test_both_schemas_give_the_same_number_of_samples(self) -> None:
        times = [100, 200, 300]
        arrays = {"ts": times, "x": [0.1] * 3, "y": [0.2] * 3, "z": [0.3] * 3}
        schema_2 = {"k": "gyro_samples", "t": 10, "n": 3, **arrays}  # число отсчётов — n
        schema_3 = {"k": "gyro_samples", "t": 10, "n": 8123, "count": 3, **arrays}  # n — сквозной номер, число — count
        self.assertEqual(len(gyro_points_of_record(schema_2)), 3)
        self.assertEqual(len(gyro_points_of_record(schema_3)), 3)
        self.assertEqual([p.ts for p in gyro_points_of_record(schema_3)], times)

    def test_count_that_disagrees_with_the_arrays_makes_the_record_unreadable(self) -> None:
        arrays = {"ts": [1, 2], "x": [0.0] * 2, "y": [0.0] * 2, "z": [0.0] * 2}
        self.assertIsNone(gyro_points_of_record({"k": "gyro_samples", "t": 1, "n": 5, "count": 3, **arrays}))
        self.assertIsNone(gyro_points_of_record({"k": "gyro_samples", "t": 1, "ts": [1, 2], "x": [0.0], "y": [0.0] * 2, "z": [0.0] * 2}))

    def test_stab_summary_reads_a_schema_3_journal_like_the_same_one_of_schema_2(self) -> None:
        def totals(schema: int) -> tuple[int, int]:
            builder = stab.StabJournalBuilder(60)
            builder.header["schema"] = schema
            for ordinal, record in enumerate(builder.records, start=5000):
                if schema == 3:
                    if record["k"] == "gyro_samples":
                        record["count"] = record["n"]
                    record["n"] = ordinal  # со схемы 3 ``n`` — сквозной номер каждой строки
            journal = self.write(builder, f"schema{schema}.journal.jsonl")
            _, out, _ = base.run_tool(["summary", str(journal), "--json"])
            section = json.loads(out)["stabilization"]
            return section["gyro_samples_total"], section["unreadable_records"]

        self.assertEqual(totals(3), totals(2))
        self.assertEqual(totals(3)[1], 0, "сквозной номер не принят за число отсчётов")
        self.assertGreater(totals(3)[0], 0)


class InputKindsFileTests(unittest.TestCase):
    def test_the_list_comes_from_the_json_file_and_names_the_known_inputs(self) -> None:
        kinds = input_kinds()
        for name in (InputKindName("camera_frame"), InputKindName("action", "record_start"), InputKindName("settings_change"),
                     InputKindName("action", "lens_intent"), InputKindName("event", "thermal_changed"), InputKindName("sensor_delivery")):
            self.assertIn(name, kinds)
        self.assertNotIn(InputKindName("action", "zoom"), kinds, "решения алгоритмов не входы")

    def test_a_kind_added_to_the_file_is_read_without_touching_the_code(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "kinds.json"
            path.write_text(json.dumps({"kinds": [{"k": "action", "sub": "brand_new"}, {"k": "new_record", "sub": None}]}), encoding="utf-8")
            known = load_input_kinds(path)
        self.assertEqual(known, frozenset({InputKindName("action", "brand_new"), InputKindName("new_record")}))
        self.assertEqual(input_kind_of({"k": "action", "action": "brand_new"}, known), InputKindName("action", "brand_new"))
        self.assertEqual(input_kind_of({"k": "new_record"}, known), InputKindName("new_record"))
        self.assertIsNone(input_kind_of({"k": "action", "action": "record_start"}, known), "в этом файле такого вида нет")

    def test_broken_file_is_a_named_error(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            for text in ("{не json", json.dumps({"kinds": []}), json.dumps({"kinds": [{"sub": "x"}]})):
                path = Path(directory) / "kinds.json"
                path.write_text(text, encoding="utf-8")
                with self.assertRaises(InputKindsError):
                    load_input_kinds(path)
            with self.assertRaises(InputKindsError):
                load_input_kinds(Path(directory) / "missing.json")

    def test_record_classification_uses_only_k_and_subkind(self) -> None:
        self.assertEqual(input_kind_of({"k": "action", "action": "torch", "lit": True}), InputKindName("action", "torch"))
        self.assertIsNone(input_kind_of({"k": "action", "action": "zoom", "ratio": 2.0}))
        self.assertIsNone(input_kind_of({"k": "action"}), "действие без подвида — не вход")
        self.assertIsNone(input_kind_of({"k": "video_step"}))
        self.assertEqual(input_kind_of({"k": "event", "event": "thermal_changed"}), InputKindName("event", "thermal_changed"))
        self.assertIsNone(input_kind_of({"k": "event", "event": "frame_lost"}))


if __name__ == "__main__":
    unittest.main()
