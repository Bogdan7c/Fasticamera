"""Прогон симулятора в ``summary``: блок ``header.simulator`` виден человеку, а у журнала телефона строки нет."""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
import test_flight_recorder_scene as scene  # noqa: E402

SIMULATOR = {"source": "replay_scene", "scene": "scene-a", "details": ["2 ← scene-a", "3 ← scene-b"]}


class SimulatorSummaryTests(scene.SceneTestCase):
    def summary(self, builder: scene.SceneJournalBuilder, *flags: str) -> str:
        code, output, errors = base.run_tool(["summary", str(self.scene_journal(builder)), *flags])
        self.assertEqual(code, 0, errors)
        return output

    def test_a_simulator_run_is_named_with_its_scene_and_cameras(self) -> None:
        builder = scene.SceneJournalBuilder()
        builder.header["simulator"] = SIMULATOR

        text = self.summary(builder)

        self.assertIn("прогон симулятора: replay_scene, сцена scene-a: 2 ← scene-a; 3 ← scene-b", text)
        self.assertEqual(json.loads(self.summary(builder, "--json"))["header"]["simulator"], SIMULATOR)

    def test_a_phone_journal_says_nothing_about_the_simulator(self) -> None:
        text = self.summary(scene.SceneJournalBuilder())

        self.assertNotIn("симулятор", text)


if __name__ == "__main__":
    unittest.main()
