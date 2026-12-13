"""Синтетический журнал со слоями ``exposure``, ``white``, ``focus`` для тестов инструмента (сессия 05).

Строки собраны по ЭТАЛОННЫМ строкам Rust-тестов crate ``frame-journal`` (``exposure_records``, ``white_focus_records``,
``three_a_base_records``), а не по прозе описания: теги на проводе разные (у эха метки и перехода белого — ``state``, у запроса,
происхождения, слежения, плана — ``kind``), поля ``plan``/``exposure_ns``/``iso``/``source`` запроса лежат на верхнем уровне.

``ThreeAJournalBuilder`` — это ``JournalBuilder`` сессии 01 (кадры камеры, шаги, подачи, пакеты файла: из них инструмент находит
время кадра в файле) плюс записи трёх слоёв на каждый кадр с ИЗВЕСТНЫМИ числами:

  * запросы: ``request(ticket, first_index, anchor_index, …)`` — запрос с номером, первый кадр которого ``first_index``; кадры от
    него до следующего запроса несут этот номер в ``exposure_frame``, а их ``camera_frame`` — запрошенные выдержку и ISO (поверх —
    ``applied(index, …)``, чтобы подложить расхождение). Якорь ``anchor_index`` — кадр, чей результат движок видел при отправке:
    задержка в кадрах = ``first_index - anchor_index`` (``frame_number`` кадра = его индекс);
  * ``ae_frame``/``white_frame``/``focus_frame``/``white_hint`` на каждый кадр со спокойными умолчаниями; ``ae(index, …)``,
    ``white(index, …)``, ``focus(index, …)`` меняют поля одного кадра;
  * ``metering``/``proposal`` — цепочка «замер кадра M → предложение на кадре P → ворота»; ``white_state``, ``focus_state``,
    ``point_released``, ``action``, ``event``, ``lane_loss`` — отдельные записи.

Записи пересобираются при записи в файл (``lines``), поэтому порядок вызовов не важен.
"""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402

PREHISTORY_MS = 2000
FLUSH_INTERVAL_MS = 250
STATS_PERIOD = 3  # расписание статистики по умолчанию: каждый третий кадр
DEFAULT_EXPOSURE_NS = 8_000_000
DEFAULT_ISO = 100
DEFAULT_MIRED = 200.0
DEFAULT_DUV = 0.005
ALL_LAYERS = ("exposure", "white", "focus")


def seq_of(index: int) -> int:
    return base.FIRST_SEQ + index


class ThreeAJournalBuilder(base.JournalBuilder):
    """Журнал сессии 01 + слои ``exposure``, ``white``, ``focus`` с известными числами."""

    def __init__(self, frame_count: int = 60, *, layers: tuple[str, ...] = ALL_LAYERS, **kwargs) -> None:
        super().__init__(frame_count, **kwargs)
        self.header["layers"] = list(layers)
        self.header["config"] = {"prehistory_ms": PREHISTORY_MS, "flush_interval_ms": FLUSH_INTERVAL_MS}
        self.layers = layers
        self.requests: list[dict] = []
        self.applied_overrides: dict[int, dict] = {}
        self.ae_overrides: dict[int, dict] = {}
        self.white_overrides: dict[int, dict] = {}
        self.focus_overrides: dict[int, dict] = {}
        self.hint_overrides: dict[int, dict] = {}
        self.lost_stamps: dict[int, str] = {}  # индекс кадра -> происхождение; кадр без метки и номера
        self.stamp_events = True
        self.without: dict[str, set[int]] = {}  # вид записи -> кадры, у которых записи нет (потеряна полосой)
        self.permanent: list[dict] = []
        self._generated: list[dict] = []

    # ---- что подложить ----

    def request(
        self, ticket: int, first_index: int, anchor_index: int | None = None, *, exposure_ns: int = DEFAULT_EXPOSURE_NS, iso: int = DEFAULT_ISO,
        measured_index: int | None = None, cause: str = "submitted", plan: str = "sensor", line: str = "primary", **fields,
    ) -> dict:
        """Запрос с номером; ``measured_index`` — кадр замера, из которого он сделан (авто-источник), иначе источник ручной."""
        entry = {"ticket": ticket, "first": first_index, "anchor": anchor_index, "exposure_ns": exposure_ns, "iso": iso, "measured": measured_index,
                 "cause": cause, "plan": plan, "line": line, "fields": fields}
        self.requests.append(entry)
        return entry

    def applied(self, index: int, **fields) -> None:
        """Камера на кадре ``index`` применила другие ``exposure_ns``/``iso``/``frame_number``, чем запрошено."""
        self.applied_overrides.setdefault(index, {}).update(fields)

    def ae(self, index: int, **fields) -> None:
        self.ae_overrides.setdefault(index, {}).update(fields)

    def white(self, index: int, **fields) -> None:
        self.white_overrides.setdefault(index, {}).update(fields)

    def focus(self, index: int, **fields) -> None:
        self.focus_overrides.setdefault(index, {}).update(fields)

    def hint(self, index: int, **fields) -> None:
        """Оценка белого самой камерой (``white_hint``) на кадре ``index``."""
        self.hint_overrides.setdefault(index, {}).update(fields)

    def lose_stamp(self, index: int, origin: str = "repeating") -> None:
        self.lost_stamps[index] = origin

    def drop(self, kind: str, index: int) -> None:
        """Записи вида ``kind`` у кадра ``index`` нет (потеряна полосой ``three_a``)."""
        self.without.setdefault(kind, set()).add(index)

    def add(self, record: dict) -> dict:
        self.permanent.append(record)
        return record

    def event(self, t_ns: int, name: str, **fields) -> dict:
        return self.add({"k": "event", "t": t_ns, "event": name, **fields})

    def action(self, t_ns: int, name: str, **fields) -> dict:
        return self.add({"k": "action", "t": t_ns, "action": name, **fields})

    def frame_t(self, index: int, offset_ns: int = 9_000_000) -> int:
        return self.sensor_ns(index) + offset_ns

    def lane_loss(self, index: int, count: int = 3, lane: str = "three_a") -> dict:
        return self.event(self.frame_t(index), "journal_records_lost", count=count, lane=lane)

    def metering(self, index: int, verdict: str = "accepted", *, scene: float = -3.25, required: float = -9.5, measure_after: int = 3, **measurement) -> dict:
        """``ae_metering`` ИЗМЕРЕННОГО кадра ``index`` (запись пишется через ``measure_after`` кадров, когда ответ получен)."""
        record = {"k": "ae_metering", "t": self.frame_t(index) + measure_after * base.FRAME_PERIOD_NS, "seq": seq_of(index), "sensor_ns": self.sensor_ns(index),
                  "area": {"kind": "whole_frame"}, "verdict": verdict}
        if verdict == "accepted":
            record["measurement"] = {"required_log2_s_iso": required, "quality": "measured", "scene_log2_luminance": scene, "clipped_fraction": 0.125,
                                     "dark_fraction": 0.0, "used_weight": 1.0, "protection_ev": -0.5, "mean_luminance": 0.1875, "mean_green_level": 0.25, **measurement}
        return self.add(record)

    def proposal(self, published_index: int, measured_index: int, target: float = -9.5, review: str = "accepted_replanned", shift_ev: float = 0.75) -> None:
        """Предложение по замеру ``measured_index``, опубликованное рендером на кадре ``published_index``, и вердикт ворот движка."""
        note = {"measured_sensor_ns": self.sensor_ns(measured_index), "target_log2_s_iso": target, "convergence": "searching", "quality": "measured",
                "area": {"kind": "whole_frame"}}
        self.ae(published_index, proposal=note)
        self.add({"k": "ae_proposal_review", "t": self.frame_t(published_index) + 1_000_000, "measured_sensor_ns": self.sensor_ns(measured_index), "verdict": review,
                  "target_log2_s_iso": target, "shift_ev": shift_ev})

    def white_state(self, index: int, *, generation: int | None = 1, cause: str = "changed", origin: dict | None = None, follow: dict | None = None,
                    kelvin: float = 5000.0, duv: float = 0.0, t_ns: int | None = None, **fields) -> dict:
        record = {"k": "white_state", "t": t_ns if t_ns is not None else self.frame_t(index) - 4_000_000, "cause": cause,
                  "held": {"kelvin": kelvin, "duv": duv, "origin": origin or {"kind": "source", "source": "phone"}},
                  "follow": follow or {"kind": "following", "source": "phone"}, "follow_speed_ms": 1500, "transition": {"kind": "over", "duration_ms": 300},
                  "resume_rule": "take_from_source", **fields}
        if generation is not None:
            record["generation"] = generation
        return self.add(record)

    def focus_state(self, index: int, *, plan: dict | None = None, progress: dict | None = None, cause: str = "changed", t_ns: int | None = None) -> dict:
        return self.add({"k": "focus_state", "t": t_ns if t_ns is not None else self.frame_t(index) - 4_000_000, "cause": cause,
                         "plan": plan or {"kind": "continuous"}, "capture_intent": "video_record", "progress": progress or {"kind": "continuous"}})

    def point_released(self, index: int, outcome: str = "released", cause: str = "scene_changed", request: int | None = 7) -> dict:
        record = {"k": "ae_point_released", "t": self.frame_t(index), "cause": cause, "outcome": outcome}
        if request is not None:
            record["request"] = request
        return self.add(record)

    def ae_tiles(self, index: int, sum_g: list[int], *, grid: tuple[int, int] = (32, 24), extent: tuple[int, int] = (160, 90)) -> dict:
        """Плитки замера кадра: ``shader_summary{stage: ae_tiles}`` (сетка автоматики как есть, unit cell, group 1×1)."""
        count = grid[0] * grid[1]
        assert len(sum_g) == count
        return self.add({"k": "shader_summary", "t": self.frame_t(index) + 1_000_000, "seq": seq_of(index), "sensor_ns": self.sensor_ns(index), "slot": index % 3,
                         "stage": "ae_tiles", "variant": "stats", "unit": "cell", "grid": list(grid), "extent": list(extent), "group": [1, 1],
                         "zones": {"sum_r": [1] * count, "sum_g": sum_g, "sum_b": [1] * count, "used_cells": [1] * count, "saturated_cells": [0] * count}})

    # ---- сборка ----

    def _request_of_frame(self, index: int) -> dict | None:
        """Запрос в силе на кадре: настоящая отправка с наибольшим ``first`` не позже кадра."""
        started = [entry for entry in self.requests if entry["cause"] == "submitted" and entry["first"] <= index]
        return max(started, key=lambda entry: entry["first"]) if started else None

    def _request_record(self, entry: dict) -> dict:
        anchor = entry["anchor"]
        record: dict = {"k": "ae_request", "t": self.frame_t(anchor if anchor is not None else entry["first"]) - 2_000_000, "ticket": entry["ticket"], "cause": entry["cause"], "line": entry["line"]}
        if anchor is not None and entry["line"] == "primary":  # у тёплой и вторичной линий якоря last_result нет
            record["last_result"] = {"frame_number": anchor, "sensor_ns": self.sensor_ns(anchor)}
        if entry["plan"] == "sensor":
            source = ({"kind": "auto", "measured_sensor_ns": self.sensor_ns(entry["measured"]), "target_log2_s_iso": -9.25} if entry["measured"] is not None
                      else {"kind": "manual"})
            record.update({"plan": "sensor", "exposure_ns": entry["exposure_ns"], "iso": entry["iso"], "source": source,
                           "frame_duration_ns": base.FRAME_PERIOD_NS, "stamp": {"kind": "from_target", "compensation_ev": 0.0}})
        else:
            record.update({"plan": "vendor_auto", "compensation_steps": 0, "lock": "unlocked", "stamp": {"kind": "explicit"}})
        record.update({"split": {"anchor": "free", "reach": {"kind": "unbounded"}}, "flicker": "50hz", "intent": "video_record", "stream_generation": 1})
        record.update(entry["fields"])
        return record

    def _ae_record(self, index: int) -> dict:
        computed = index % STATS_PERIOD == 0
        stats = {"period": STATS_PERIOD, "verdict": "computed", "reason": "periodic"} if computed else {"period": STATS_PERIOD, "verdict": "skipped_by_period"}
        record = {"k": "ae_frame", "t": self.frame_t(index), "seq": seq_of(index), "sensor_ns": self.sensor_ns(index), "stats": stats, "authority": "automatic",
                  "tracking": "running", "area": {"kind": "whole_frame"}, "lock": "unlocked", "bias_ev": 0.0, "target_log2_s_iso": -9.5,
                  "convergence": "settled", "quality": "measured", "display_gain_ev": 0.0, "directive_generation": 1}
        record.update(self.ae_overrides.get(index, {}))
        return record

    def _white_record(self, index: int) -> dict:
        record = {"k": "white_frame", "t": self.frame_t(index), "seq": seq_of(index), "sensor_ns": self.sensor_ns(index),
                  "applied": {"mired": DEFAULT_MIRED, "duv": DEFAULT_DUV}, "applied_xy": {"x": 0.3457, "y": 0.3585}, "applied_from": "directive",
                  "target": {"mired": DEFAULT_MIRED, "duv": DEFAULT_DUV}, "transition": {"state": "none"}, "directive_generation": 1}
        record.update(self.white_overrides.get(index, {}))
        return record

    def _focus_record(self, index: int) -> dict:
        record = {"k": "focus_frame", "t": self.frame_t(index) - 3_000_000, "seq": seq_of(index), "sensor_ns": self.sensor_ns(index), "af_state": "passive_focused",
                  "lens_state": "stationary", "focus_distance_diopters": 2.0}
        record.update(self.focus_overrides.get(index, {}))
        return record

    def _regenerate(self) -> None:
        self.records = [record for record in self.records if not any(record is old for old in self._generated)]
        self._generated = []
        for index in range(self.frame_count):
            camera = self.one("camera_frame", index)
            request = self._request_of_frame(index)
            camera["exposure_ns"] = DEFAULT_EXPOSURE_NS if request is None else request["exposure_ns"]
            camera["iso"] = DEFAULT_ISO if request is None else request["iso"]
            camera.update(self.applied_overrides.get(index, {}))
            generated: list[dict] = []
            if "exposure" in self.layers:
                echo = {"k": "exposure_frame", "t": self.frame_t(index, 6_000_000), "seq": seq_of(index), "sensor_ns": self.sensor_ns(index), "origin": "repeating",
                        "ae_state": "converged", "scene_flicker": "none"}
                if index in self.lost_stamps:
                    echo.update({"origin": self.lost_stamps[index], "stamp": {"state": "lost"}})
                    del echo["ae_state"], echo["scene_flicker"]
                else:
                    echo["stamp"] = {"state": "echoed_from_target", "compensation_ev": 0.0}
                    if request is not None:
                        echo["ticket"] = request["ticket"]
                generated.extend([echo] if index not in self.without.get("exposure_frame", set()) else [])
                generated.extend([self._ae_record(index)] if index not in self.without.get("ae_frame", set()) else [])
            if "white" in self.layers:
                generated.append(self._white_record(index))
                generated.append({"k": "white_hint", "t": self.frame_t(index, 6_000_000), "seq": seq_of(index), "sensor_ns": self.sensor_ns(index),
                                  "color_gains": [2.0, 1.0, 1.0, 1.5], "neutral_point": [0.5, 1.0, 0.75], **self.hint_overrides.get(index, {})})
            if "focus" in self.layers:
                generated.append(self._focus_record(index))
            if index in self.lost_stamps and self.stamp_events:
                generated.append({"k": "event", "t": self.frame_t(index, 7_000_000), "event": "exposure_stamp_lost", "seq": seq_of(index),
                                  "sensor_ns": self.sensor_ns(index), "origin": self.lost_stamps[index]})
            self._generated.extend(generated)
            self.records.extend(generated)
        if "exposure" in self.layers:
            for entry in self.requests:
                record = self._request_record(entry)
                self._generated.append(record)
                self.records.append(record)

    def lines(self, *, footer: bool = True) -> list[str]:
        self._regenerate()
        saved = self.records
        self.records = [*saved, *self.permanent]
        try:
            return super().lines(footer=footer)
        finally:
            self.records = saved


class ThreeAToolMixin:
    """Запуск инструмента с разбором ``--json`` для тестов слоёв."""

    def tool_json(self, builder: base.JournalBuilder, *arguments: str, name: str = "VID_test.journal.jsonl") -> dict:
        import json

        journal = builder.write(self.directory / name)  # type: ignore[attr-defined]
        code, out, err = base.run_tool([arguments[0], str(journal), *arguments[1:], "--json"])
        self.assertEqual(code, 0, err + out)  # type: ignore[attr-defined]
        return json.loads(out)
