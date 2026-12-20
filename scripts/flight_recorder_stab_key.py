"""Ключ потока стабилизатора и источник геометрии камеры (sim-04d): ``stab_input.stream`` и ``stab_input.geometry.source``.

``stab_input.stream = {"camera": "2", "epoch": 3}`` — ключ ПОТОКА, на котором стабилизатор принял кадр. Эпоха приёма должна
меняться ровно один раз на смену потока камеры: новый ключ — новая память приёма. Смена ключа (камера или эпоха) между соседними
подачами одного экземпляра (по возрастанию ``seq``) бывает двух видов:

  * законная — сменилась камера (переворот, объектив) ИЛИ камера та же, но поток останавливали: между подачами в журнале есть
    действие ``camera_stream_inactive`` (его ``t`` между ``t`` предыдущей и ``t`` текущей подачи);
  * лишняя — камера та же, потока никто не останавливал, а ключ сменился. Это дефект: память приёма сброшена без причины
    (``stab_key_extra_change``).

Сводка: «смен камеры N, смен ключа стабилизатора M, лишних K» (N — смены поля ``camera`` в ключе, M — все смены ключа, K — лишние).

``geometry.source``: ``profile`` — геометрия камеры из профиля устройства; ``assumed`` — придумана (профиля нет или он не знает эту
камеру: фокус долей ширины кадра, сдвиг часов гироскопа ноль), поправка стабилизатора может быть заметно неверной. Аномалия
``stab_geometry_assumed`` — по одной на камеру с числом кадров. Старый журнал поля не знает: источник неизвестен, аномалии нет.

Старые журналы без ``stream`` в подачах читаются как раньше: такие подачи в разбор ключа не входят.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol

from flight_recorder_log import Journal, int_field, str_field

KIND_EXTRA_KEY_CHANGE = "stab_key_extra_change"
KIND_GEOMETRY_ASSUMED = "stab_geometry_assumed"
STREAM_INACTIVE_ACTION = "camera_stream_inactive"
GEOMETRY_ASSUMED = "assumed"
UNKNOWN_CAMERA = "?"


class _Sink(Protocol):
    def add(self, kind: str, record: dict, text: str, *, frame_ref: dict | None = None) -> None: ...


@dataclass(frozen=True)
class StreamKey:
    camera: str
    epoch: int

    def __str__(self) -> str:
        return f"(камера {self.camera}, эпоха {self.epoch})"


def stream_key_of(record: dict) -> StreamKey | None:
    """Ключ потока подачи или ``None`` (журнал старше sim-04d или поле битое)."""
    stream = record.get("stream")
    if not isinstance(stream, dict):
        return None
    camera, epoch = str_field(stream, "camera"), int_field(stream, "epoch")
    return None if camera is None or epoch is None else StreamKey(camera, epoch)


@dataclass(frozen=True)
class KeyChange:
    """Смена ключа между двумя соседними подачами экземпляра."""

    record: dict  # подача, на которой ключ сменился
    instance: int
    previous: StreamKey
    current: StreamKey
    camera_changed: bool
    stream_stopped_between: bool

    @property
    def is_extra(self) -> bool:
        """Лишняя: камера та же и потока никто не останавливал."""
        return not self.camera_changed and not self.stream_stopped_between


def stream_stop_times(journal: Journal) -> list[int]:
    """Метки ``t`` действий ``camera_stream_inactive`` (поток камеры остановлен)."""
    return sorted(r["t"] for r in journal.records if r.get("k") == "action" and r.get("action") == STREAM_INACTIVE_ACTION)


def key_changes(inputs: list[dict], stop_times: list[int]) -> list[KeyChange]:
    """Все смены ключа по подачам ``stab_input`` каждого экземпляра, в порядке времени записи."""
    keyed: dict[int, list[tuple[dict, StreamKey]]] = {}
    for record in inputs:
        key, instance = stream_key_of(record), int_field(record, "instance")
        if key is not None and instance is not None and int_field(record, "seq") is not None:
            keyed.setdefault(instance, []).append((record, key))
    changes: list[KeyChange] = []
    for instance, rows in keyed.items():
        rows.sort(key=lambda row: row[0]["seq"])  # порядок подачи кадров, а не порядок строк файла
        for (before, old), (after, new) in zip(rows, rows[1:]):
            if old == new:
                continue
            stopped = any(before["t"] <= time <= after["t"] for time in stop_times)
            changes.append(KeyChange(after, instance, old, new, old.camera != new.camera, stopped))
    return sorted(changes, key=lambda change: change.record["t"])


def geometry_assumed_by_camera(inputs: list[dict]) -> dict[str, list[dict]]:
    """Подачи с придуманной геометрией по камерам ключа (нет ключа — камера ``?``), по возрастанию ``seq``."""
    found: dict[str, list[dict]] = {}
    for record in inputs:
        geometry = record.get("geometry")
        if isinstance(geometry, dict) and geometry.get("source") == GEOMETRY_ASSUMED:
            key = stream_key_of(record)
            found.setdefault(UNKNOWN_CAMERA if key is None else key.camera, []).append(record)
    return {camera: sorted(rows, key=lambda row: row.get("seq", 0)) for camera, rows in found.items()}


# ---- сводка ----


def stream_key_summary(inputs: list[dict], journal: Journal) -> dict:
    """Раздел сводки: смены камеры, смены ключа, лишние и камеры с придуманной геометрией (с числом кадров)."""
    changes = key_changes(inputs, stream_stop_times(journal))
    return {
        "keyed_inputs": sum(1 for record in inputs if stream_key_of(record) is not None),
        "camera_changes": sum(1 for change in changes if change.camera_changed),
        "key_changes": len(changes),
        "extra_key_changes": sum(1 for change in changes if change.is_extra),
        "geometry_assumed_frames": {camera: len(rows) for camera, rows in geometry_assumed_by_camera(inputs).items()},
    }


def render_stream_key_lines(section: dict) -> list[str]:
    """Строка сводки про ключ потока (и про придуманную геометрию, если она была)."""
    if not section["keyed_inputs"]:
        return ["  ключ потока стабилизатора: в подачах ключа нет (журнал старше sim-04d)"]
    lines = [
        f"  ключ потока стабилизатора: смен камеры {section['camera_changes']}, смен ключа стабилизатора {section['key_changes']}, "
        f"лишних {section['extra_key_changes']}"
    ]
    if section["geometry_assumed_frames"]:
        cameras = ", ".join(f"камера {camera}: {count} кадров" for camera, count in section["geometry_assumed_frames"].items())
        lines.append(f"  геометрия придумана, а не из профиля (geometry.source=assumed): {cameras}")
    return lines


# ---- аномалии ----


def find_stream_key_anomalies(journal: Journal, inputs: list[dict], sink: _Sink) -> None:
    """``stab_key_extra_change`` на каждую лишнюю смену ключа и ``stab_geometry_assumed`` на каждую камеру с придуманной геометрией."""
    for change in key_changes(inputs, stream_stop_times(journal)):
        if change.is_extra:
            sink.add(
                KIND_EXTRA_KEY_CHANGE,
                change.record,
                f"ключ стабилизатора сменился лишний раз: {change.previous} -> {change.current} на seq={change.record['seq']} "
                f"(экземпляр {change.instance}): камера та же, а потока никто не останавливал (между подачами нет {STREAM_INACTIVE_ACTION}); "
                "память приёма стабилизатора начата заново без причины",
            )
    for camera, rows in geometry_assumed_by_camera(inputs).items():
        first_seq, last_seq = rows[0].get("seq"), rows[-1].get("seq")
        sink.add(
            KIND_GEOMETRY_ASSUMED,
            rows[0],
            f"геометрия камеры {camera} придумана, а не из профиля (geometry.source=assumed): {len(rows)} кадров подачи (seq {first_seq}..{last_seq}); "
            "фокус взят долей ширины кадра, сдвиг часов гироскопа — ноль, поэтому поправка стабилизатора может быть заметно неверной",
        )
