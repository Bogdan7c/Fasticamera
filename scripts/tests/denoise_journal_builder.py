"""Синтетический журнал со слоями ``denoise`` и ``processing_zoom`` для тестов инструмента (имена полей — договор брифа сессии 04).

``DenoiseJournalBuilder`` — это ``JournalBuilder`` сессии 01 (кадры камеры, шаги, подачи, пакеты файла: из них инструмент
находит время кадра в файле) плюс записи шумодава на каждый кадр с ИЗВЕСТНЫМИ числами:

  * ``denoise_frame`` (t = съёмка + 9 мс, как у отправки шага) — исход ``folded``, а на кадрах, объявленных сбросом
    (``cpu_restart``), ``restarted`` с причиной; ``history.frames_held`` считается от последнего сброса;
  * base-событие ``denoise_reset`` на каждый сброс процессора (как пишет телефон при отправке шага);
  * ``denoise_align`` (t = съёмка + 3 кадра: вердикт видеокарты приходит ПОСЛЕ fence, в файле он стоит позже записей
    процессора следующих кадров) со статусом ``applied_image_fit`` и 24 плитками; ``gpu_reset`` делает кадр
    ``fallback_reset`` и добавляет base-событие ``denoise_gpu_reset``;
  * ``zoom_plan`` на каждый кадр (``zoom_plans=False`` отключает).

Тест подкладывает сбой одним вызовом (``cpu_restart``, ``gpu_reset``, ``frame``, ``align``…) и проверяет то, что печатает
инструмент. Записи пересобираются при записи в файл (``lines``), поэтому порядок вызовов не важен.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402

PREHISTORY_MS = 2000  # ``header.config.prehistory_ms`` умолчания журнала
FLUSH_INTERVAL_MS = 250  # ``header.config.flush_interval_ms`` умолчания журнала
HISTORY_LIMIT = 16  # предел накопления в записи ``history.limit``
SUBMIT_OFFSET_NS = 9_000_000  # запись кадра процессора стоит через столько после съёмки
ALIGN_LATE_NS = 3 * base.FRAME_PERIOD_NS + 5_000_000  # вердикт видеокарты — после fence, через 3 кадра
TILE_COUNT = 24  # плитки совмещения 6x4
GRID_CELLS = (56, 56)  # выход сводок в ячейках мозаики
SUMMARY_GROUP = (14, 14)  # рабочая группа сводки временного слоя: плитка выхода 14x14
ZONE_GRID = (2, 2)  # сетка зон сводок в тестах: зона = 28x28 ячеек = 784
# Настоящая геометрия сводок стадий шумодава продукта 1080p60 на выходе 160x110 ячеек при заказанной сетке 8x8 (снято со стенда
# ПК): у каждой стадии своя рабочая группа, и эффективные сетки зон РАЗНЫЕ. Тесты, которые сопоставляют зоны стадий между собой,
# обязаны брать эту геометрию, иначе общая сетка скроет ошибку сопоставления «по номеру зоны».
REAL_STAGE_GEOMETRY = {
    "denoise_hot": {"grid": (5, 8), "group": (32, 2)},
    "denoise_temporal": {"grid": (8, 8), "group": (14, 14)},
    "denoise_readout": {"grid": (5, 8), "group": (32, 2)},
    "denoise_spatial": {"grid": (8, 7), "group": (16, 16)},
}
REAL_EXTENT = (160, 110)


def seq_of(index: int) -> int:
    return base.FIRST_SEQ + index


class DenoiseJournalBuilder(base.JournalBuilder):
    """Журнал сессии 01 + слои ``denoise`` и ``processing_zoom`` с известными числами."""

    def __init__(self, frame_count: int = 60, *, layers: tuple[str, ...] = ("denoise", "processing_zoom"), zoom_plans: bool = True, **kwargs) -> None:
        super().__init__(frame_count, **kwargs)
        self.header["layers"] = list(layers)
        # Как у настоящего заголовка: длина предыстории и период сброса на диск (сверка счётчиков считает по ним покрытие журнала).
        self.header["config"] = {"prehistory_ms": PREHISTORY_MS, "flush_interval_ms": FLUSH_INTERVAL_MS}
        self.layers = layers
        self.zoom_plans = zoom_plans
        self.cpu_restarts: dict[int, dict] = {}  # индекс кадра -> объект restart записи
        self.gpu_resets: dict[int, dict] = {}  # индекс кадра -> числа решателя
        self.frame_overrides: dict[int, dict] = {}  # индекс кадра -> поля, поверх записи denoise_frame
        self.align_overrides: dict[int, dict] = {}  # индекс кадра -> поля, поверх записи denoise_align
        self.held_overrides: dict[int, int] = {}  # индекс кадра -> frames_held (вместо счёта от сброса)
        self.without_frame_record: set[int] = set()  # кадры без denoise_frame (потеряны полосой), base-событие остаётся
        self.without_align_record: set[int] = set()  # кадры без denoise_align и без события видеокарты
        self.base_events = True
        self.permanent: list[dict] = []  # записи, которые не пересобираются
        self._generated: list[dict] = []

    # ---- что подложить ----

    def cpu_restart(self, index: int, reason: str = "motion_unavailable", **restart_fields) -> None:
        """Кадр ``index`` — сброс памяти процессором; поля ``restart`` (cause, motion, anchor_missing…) добавляются как есть."""
        self.cpu_restarts[index] = {"reason": reason, **restart_fields}

    def gpu_reset(self, index: int, usable_tiles: int = 3, inlier_tiles: int = 1, required_inliers: int = 6) -> None:
        """Видеокарта на кадре ``index`` сказала «запасной сброс» (запись совмещения и событие основы)."""
        self.gpu_resets[index] = {"usable_tiles": usable_tiles, "inlier_tiles": inlier_tiles, "required_inliers": required_inliers}

    def gpu_follow_up(self, index: int) -> None:
        """Кадр ``index`` — хвост гонки конвейера после сброса на кадре раньше: слот в полёте отвечает «сброс» с нулями (решатель не запускался)."""
        self.gpu_reset(index, usable_tiles=0, inlier_tiles=0, required_inliers=0)
        self.align(index, attempted_tiles=0)

    def frame(self, index: int, **fields) -> None:
        self.frame_overrides.setdefault(index, {}).update(fields)

    def align(self, index: int, **fields) -> None:
        self.align_overrides.setdefault(index, {}).update(fields)

    def event(self, t_ns: int, name: str, **fields) -> dict:
        record = {"k": "event", "t": t_ns, "event": name, **fields}
        self.permanent.append(record)
        return record

    def action(self, t_ns: int, name: str, **fields) -> dict:
        record = {"k": "action", "t": t_ns, "action": name, **fields}
        self.permanent.append(record)
        return record

    def zoom_changed(self, index: int, from_kind: str = "wide", to_kind: str = "sharp", switches: int = 1) -> None:
        self.permanent.append({"k": "zoom_plan_changed", "t": self.frame_t(index) - 1_000_000, "seq": seq_of(index), "sensor_ns": self.sensor_ns(index),
                               "from": from_kind, "to": to_kind, "switches": switches})

    def stream_changed(self, index: int | None, cause: str = "new_passport", generation: int = 2, t_ns: int | None = None) -> None:
        """Смена потока; ``index=None`` — без ключа кадра (``stream_inactive``), время задаётся ``t_ns``."""
        record = {"k": "stream_change", "t": t_ns if t_ns is not None else self.frame_t(index) - 2_000_000, "generation": generation, "camera": "0", "cause": cause}
        if index is not None:
            record.update({"seq": seq_of(index), "sensor_ns": self.sensor_ns(index)})
        self.permanent.append(record)

    def params(self, index: int, changed: list[str], **values) -> None:
        self.permanent.append({"k": "processing_params", "t": self.frame_t(index) - 3_000_000, "seq": seq_of(index), "sensor_ns": self.sensor_ns(index),
                               "changed": changed, **values})

    def summary(self, index: int, stage: str, zones: dict[str, list[int]], *, variant: str = "v", grid: tuple[int, int] = ZONE_GRID,
                extent: tuple[int, int] = GRID_CELLS, group: tuple[int, int] = SUMMARY_GROUP) -> dict:
        record = {"k": "shader_summary", "t": self.frame_t(index) + 1_000_000, "seq": seq_of(index), "sensor_ns": self.sensor_ns(index), "slot": index % 3,
                  "stage": stage, "variant": variant, "unit": "cell", "grid": list(grid), "extent": list(extent), "group": list(group), "zones": zones}
        self.permanent.append(record)
        return record

    def stage_summary(self, index: int, stage: str, zones: dict[str, list[int]], *, variant: str = "v") -> dict:
        """Сводка стадии шумодава с НАСТОЯЩЕЙ геометрией продукта (``REAL_STAGE_GEOMETRY``): у стадий разные сетки зон."""
        geometry = REAL_STAGE_GEOMETRY[stage]
        return self.summary(index, stage, zones, variant=variant, grid=geometry["grid"], extent=REAL_EXTENT, group=geometry["group"])

    def temporal_summary(self, index: int, rejected_share_by_zone: list[float], *, evaluated_per_zone: int = 784, restart_cells: int = 0) -> dict:
        """Сводка ``denoise_temporal`` кадра на сетке ``ZONE_GRID``: в каждой зоне ``evaluated_per_zone`` оценённых ячеек, из них доля
        отказов из ``rejected_share_by_zone`` (остальные — полное доверие, средний d2 принятых 1)."""
        refused = [round(share * evaluated_per_zone) for share in rejected_share_by_zone]
        accepted = [evaluated_per_zone - cells for cells in refused]
        zones = {
            "restart_cells": [restart_cells] * len(refused), "full_trust_cells": accepted, "partial_trust_cells": [0] * len(refused),
            "rejected_cells": refused, "unexplained_cells": [0] * len(refused),
            "accepted_d2_q64_sum": [64 * cells for cells in accepted], "weight_q1023_sum": [1023 * evaluated_per_zone] * len(refused),
        }
        return self.summary(index, "denoise_temporal", zones, variant="catmull_rom")

    # ---- сборка ----

    def frame_t(self, index: int) -> int:
        return self.sensor_ns(index) + SUBMIT_OFFSET_NS

    def _frame_record(self, index: int, held: int, restart: dict | None) -> dict:
        outcome = "restarted" if restart is not None else "folded"
        record = {
            "k": "denoise_frame", "t": self.frame_t(index), "seq": seq_of(index), "sensor_ns": self.sensor_ns(index), "slot": index % 3,
            "policy": {"state": "active", "context": "video_1080p", "strength": "standard",
                       "layers": {"hot_pixels": True, "temporal": True, "alignment": True, "spatial": "chroma_half3x3"}},
            "outcome": outcome, "history": {"frames_held": held, "limit": HISTORY_LIMIT}, "planned_gpu_mode": "restart" if restart else "fold",
            "noise": {"source": "device_table", "iso": 800, "exposure_ns": 8_000_000, "shot": [1.0] * 4, "read": [2.0] * 4, "averaging_factor": 1.0},
            "knobs": {"temporal": {"strength": 1.0, "strictness_sigmas": 2.0}},
        }
        if restart is not None:
            record["restart"] = dict(restart)
        else:
            record["fold"] = {"alignment": "motion", "skipped_frames": 0, "grid_carry": False, "soft_rebase": False, "keyframe_promoted": False}
        record.update(self.frame_overrides.get(index, {}))
        return record

    def _align_record(self, index: int) -> dict:
        gpu = self.gpu_resets.get(index)
        tiles = [{"status": "converged", "offset_px": [0.5, -0.25], "gain": 1.0, "bias": 0.0} for _ in range(TILE_COUNT)]
        record = {
            "k": "denoise_align", "t": self.sensor_ns(index) + ALIGN_LATE_NS, "seq": seq_of(index), "sensor_ns": self.sensor_ns(index), "slot": index % 3,
            "status": "applied_image_fit", "model": "affine", "usable_tiles": 20, "inlier_tiles": 18, "attempted_tiles": TILE_COUNT, "required_inliers": 6,
            "residual_px": 0.1, "expected_error_px": 0.2, "soft_rebase": False, "promoted_keyframe": False,
            "model_f_ratio": 4.5, "model_rss_perspective": 0.75,
            "frame_to_anchor": [[1, 0, 0], [0, 1, 0], [0, 0, 1]], "tile_grid": [6, 4], "tiles": tiles,
        }
        if gpu is not None:
            for number in range(10):
                tiles[number] = {"status": "not_converged", "offset_px": [0.0, 0.0], "gain": 1.0, "bias": 0.0}
            record.update({"status": "fallback_reset", "model": "none", "model_f_ratio": None, "model_rss_perspective": None, **gpu})
        record.update(self.align_overrides.get(index, {}))
        return record

    def _regenerate(self) -> None:
        self.records = [record for record in self.records if not any(record is old for old in self._generated)]
        self._generated = []
        held = 0
        for index in range(self.frame_count):
            restart = self.cpu_restarts.get(index)
            held = 0 if restart is not None else min(held + 1, HISTORY_LIMIT)
            if index in self.held_overrides:
                held = self.held_overrides[index]
            generated: list[dict] = []
            if "denoise" in self.layers:
                if index not in self.without_frame_record:
                    generated.append(self._frame_record(index, held, restart))
                if index not in self.without_align_record:
                    generated.append(self._align_record(index))
            if restart is not None and self.base_events:
                generated.append({"k": "event", "t": self.frame_t(index) + 1, "event": "denoise_reset", "seq": seq_of(index), "sensor_ns": self.sensor_ns(index),
                                  **{key: value for key, value in restart.items() if key in ("reason", "cause")}})
            if index in self.gpu_resets and self.base_events and index not in self.without_align_record:
                generated.append({"k": "event", "t": self.sensor_ns(index) + ALIGN_LATE_NS + 1, "event": "denoise_gpu_reset", "seq": seq_of(index),
                                  "sensor_ns": self.sensor_ns(index), **self.gpu_resets[index]})
            if self.zoom_plans and "processing_zoom" in self.layers:
                generated.append({"k": "zoom_plan", "t": self.frame_t(index) - 500_000, "seq": seq_of(index), "sensor_ns": self.sensor_ns(index), "kind": "wide",
                                  "source": "ingest_book", "sampling": "native", "crop": [0, 0, 4000, 3000], "output_cells": [1920, 1080], "read_step_milli": 1000,
                                  "zoom": 1.0, "switches": 0})
            self._generated.extend(generated)
            self.records.extend(generated)

    def lines(self, *, footer: bool = True) -> list[str]:
        self._regenerate()
        saved = self.records
        self.records = [*saved, *self.permanent]
        try:
            return super().lines(footer=footer)
        finally:
            self.records = saved


class DenoiseToolMixin:
    """Запуск инструмента с разбором ``--json`` для тестов слоя."""

    def tool_json(self, builder: base.JournalBuilder, *arguments: str, name: str = "VID_test.journal.jsonl") -> dict:
        journal = builder.write(self.directory / name)  # type: ignore[attr-defined]
        code, out, err = base.run_tool([arguments[0], str(journal), *arguments[1:], "--json"])
        self.assertEqual(code, 0, err + out)  # type: ignore[attr-defined]
        return json.loads(out)
