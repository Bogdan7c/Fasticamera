"""Синтетический журнал со слоем ``stabilization`` для тестов инструмента (строки — как в ``stabilization_records.rs``).

``StabJournalBuilder`` — это ``JournalBuilder`` сессии 01 (кадры камеры, шаги, подачи, пакеты файла: из них инструмент
находит время кадра в файле) плюс записи слоя на каждый кадр с ИЗВЕСТНЫМИ числами (константы ниже):

  * ``stab_config`` экземпляра 1 (look-ahead ``LOOK_AHEAD`` кадров, допуск дыры гироскопа 20 мс);
  * ``stab_input`` на каждый кадр (``frame_id = индекс + 1``), скорость камеры кадра ``i`` = ``0,1 x (i + 1)`` рад/с;
  * ``stab_frame`` на кадры ``0 .. N-1-LOOK_AHEAD`` (выход отстаёт от входа на ``LOOK_AHEAD`` кадров, как на телефоне),
    записан в вызове подачи кадра ``i + LOOK_AHEAD`` ДО её ``stab_input`` (как в настоящем журнале);
  * ``gyro_samples``: отсчёты каждые 2,5 мс (400 Гц) по пачкам до 32, свои на всём протяжении записи.

Тест подкладывает сбой правкой одной записи или отсчётов и проверяет то, что печатает инструмент.
"""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import test_flight_recorder as base  # noqa: E402

LOOK_AHEAD = 2  # кадров будущего у стабилизатора
GYRO_STEP_NS = 2_500_000  # 400 Гц
GYRO_BATCH = 32
STEP_DT_NS = 20_000_000  # время между центрами кадров в push (синтетика: не период кадра)
INSTANCE = 1
GAP_LIMIT_NS = 20_000_000  # допуск дыры в spec: тот же, что порог по умолчанию
CORRECTION_RAD = (0.01, -0.02, 0.003)  # поправка кадра по умолчанию (рад)
LOOK_AHEAD_SPAN_NS = 33_333_334


def camera_speed_rad_s(index: int) -> float:
    """Скорость камеры кадра ``index``, заложенная в его ``push.step_rotation``: 0,1 x (index + 1) рад/с."""
    return 0.1 * (index + 1)


class StabJournalBuilder(base.JournalBuilder):
    """Журнал сессии 01 + слой ``stabilization`` с известными числами."""

    def __init__(self, frame_count: int = 40, **kwargs) -> None:
        super().__init__(frame_count, **kwargs)
        self.header["layers"] = ["stabilization"]
        self.header["stab_full_grid"] = False
        self.inputs: dict[int, dict] = {}
        self.outputs: dict[int, dict] = {}
        self.gyro_times: list[int] = list(range(base.BOOT_BASE_NS, self.sensor_ns(frame_count) + 50_000_000, GYRO_STEP_NS))
        self.config = {
            "k": "stab_config", "t": base.BOOT_BASE_NS + 500_000, "instance": INSTANCE, "reason": "created", "algorithm_version": 1,
            "mode": "standard", "look_ahead_frames": LOOK_AHEAD, "latency_budget_ns": 66_000_000,
            "spec": {"look_ahead_frames": LOOK_AHEAD, "max_gyro_gap": {"secs": 0, "nanos": GAP_LIMIT_NS}},
        }
        self.records.append(self.config)
        for index in range(frame_count):
            self.inputs[index] = self._input(index)
            self.records.append(self.inputs[index])
            if index >= LOOK_AHEAD:
                self.outputs[index - LOOK_AHEAD] = self._output(index - LOOK_AHEAD, after_input=index)
                self.records.append(self.outputs[index - LOOK_AHEAD])
        self.gyro_records: list[dict] = []
        self.rebuild_gyro()

    # ---- записи ----

    def frame_id(self, index: int) -> int:
        return index + 1

    def _input(self, index: int) -> dict:
        sensor = self.sensor_ns(index)
        speed = camera_speed_rad_s(index)
        length = speed * (STEP_DT_NS / 1e9)  # длина поворота за шаг; направление (0,6; 0,8; 0) — вектор единичной длины
        rotation = [0.6 * length, 0.8 * length, 0.0]
        return {
            "k": "stab_input", "t": sensor + 9_000_000, "instance": INSTANCE, "frame_id": self.frame_id(index), "seq": base.FIRST_SEQ + index,
            "sensor_ns": sensor, "ingest": "pushed", "stream": {"camera": "0", "epoch": 1},
            "timing": {"exposure_start_ns": sensor, "exposure_ns": 8_000_000, "readout_skew_ns": 12_000_000, "rows": 3000, "fallback": "none"},
            "geometry": {"focal_px": 2840.5, "principal": [2016.0, 1512.0], "gyro_axes": [0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0], "ois": "absent", "clock_offset_ns": 0},
            "valid_area": [0, 0, 4032, 3024], "output_extent": [3840, 2160], "source_rect": [8, 6, 4016, 3012], "lens_facing": "back",
            "gyro_hwm_ns": sensor + 10_000_000,
            "push": {"coverage": "ok", "window_from_ns": sensor - 10_000_000, "window_to_ns": sensor + 10_000_000, "samples": 9,
                     "first_ns": sensor - 10_000_000, "last_ns": sensor + 10_000_000, "max_spacing_ns": GYRO_STEP_NS,
                     "step_rotation": rotation, "step_dt_ns": STEP_DT_NS, "gravity_gate": "used", "gravity_age_ns": 10_000},
            "camera": {"ois_mode": "off", "focal_length_mm": 6.9}, "memory": {"v": 1, "w": [0.5, -0.25]},
        }

    def _output(self, index: int, *, after_input: int) -> dict:
        sensor = self.sensor_ns(index)
        return {
            "k": "stab_frame", "t": self.inputs[after_input]["t"] - 1_000, "instance": INSTANCE, "frame_id": self.frame_id(index),
            "seq": base.FIRST_SEQ + index, "sensor_ns": sensor, "mode": "standard", "outcome": "ready", "correction": list(CORRECTION_RAD),
            "auto_zoom": 1.05, "crop_scale": 1.2, "clamped": False, "grid_boundary_flag": False, "grid_source": "solved", "edge_margin_px": 14.5, "limiter": [0.1, -0.2, 0.0],
            "look_ahead": {"future_frames": LOOK_AHEAD, "future_span_ns": LOOK_AHEAD_SPAN_NS, "past_span_ns": 600_000_000, "half_width_ns": 200_000_000, "narrowing": 1.0},
            "horizon": {"behavior": "leveling", "reference": "gravity", "camera_roll_rad": 0.1, "applied_roll_rad": 0.05,
                        "leveling_roll_rad": 0.04, "file_tilt_rad": 0.0, "at_limit": False},
            "angular_speed_rad_s": 0.4, "grid_shift_max_px": 6.25,
        }

    def rebuild_gyro(self) -> None:
        """Пачки сырых отсчётов из ``gyro_times`` (по 32): правка ``gyro_times`` + эта функция = дыра/дубль в отсчётах."""
        self.records = [record for record in self.records if record.get("k") != "gyro_samples"]
        self.gyro_records = []
        for start in range(0, len(self.gyro_times), GYRO_BATCH):
            times = self.gyro_times[start:start + GYRO_BATCH]
            record = {"k": "gyro_samples", "t": times[-1] + 1_000_000, "n": len(times), "ts": times,
                      "x": [0.125] * len(times), "y": [-0.5] * len(times), "z": [0.0625] * len(times)}
            self.gyro_records.append(record)
        self.records.extend(self.gyro_records)

    # ---- подкладывание сбоев ----

    def cut_gyro(self, from_ns: int, to_ns: int) -> None:
        """Убирает отсчёты со временем в ``(from_ns, to_ns)`` (оба конца остаются): между ними дыра."""
        self.gyro_times = [ts for ts in self.gyro_times if not from_ns < ts < to_ns]
        self.rebuild_gyro()

    def reject_input(self, index: int, ingest: str) -> None:
        """Кадр ``index`` не дошёл до стабилизатора (``no_geometry`` / ``bad_timing``), как пишет телефон.

        У такого кадра нет отчёта о подаче (``push``) и выхода; у ``no_geometry`` нет и геометрии, подстановки времени не было.
        """
        record = self.inputs[index]
        record["ingest"] = ingest
        del record["push"]
        if ingest == "no_geometry":
            del record["geometry"]
            record["timing"]["fallback"] = "none"
        if index in self.outputs:
            self.remove_record(self.outputs.pop(index))

    def remove_record(self, record: dict) -> None:
        self.records = [r for r in self.records if r is not record]
