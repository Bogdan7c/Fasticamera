"""Команда ``stab-export``: вырезка отрезка журнала для повтора и тюнинга стабилизатора на ПК (FR15).

Вырезка — обычный журнал того же формата (``stab-replay`` читает её как журнал): заголовок, ``stab_config`` экземпляров,
все записи слоя и сырые отсчёты в окне и итог. Строки записей копируются ДОСЛОВНО (байт в байт, в порядке файла): числа
не пересериализуются, поэтому повтор на ПК видит те же биты, что телефон. Окно по времени сенсора выходных кадров отрезка
``[S0, S1]`` (так же, как у ``time``/``stab`` — ``--from/--to`` или ``--seq-from/--seq-to``):

    [S0 - прогрев - до, S1 + охват look-ahead + после],  прогрев = stab_export_warmup_s + охват look-ahead

(``stab_export_*`` в ``flight_recorder_thresholds.toml``). Охват look-ahead — наибольшее ``look_ahead.future_span_ns``
выходных кадров отрезка (иначе ``look_ahead_frames`` x период кадра).

Вырезка обрывается на границе вызова стабилизатора: выходы, рождённые подачами ПОСЛЕ конца вырезки, не входят
(``dropped_tail_outputs`` отчёта; ``_cut_at_call_boundary``).

Правила содержимого:
  * ``stab_input``/``stab_frame``/``stab_grid`` — по ``sensor_ns`` в окне; ``stab_config`` — все записи экземпляров вырезки
    (они редкие и часто старше окна: без них повтор не знает настроек);
  * ``gyro_samples`` — ЦЕЛЫМИ пачками, если хоть один их отсчёт попал в окно отсчётов. Окно отсчётов — окно выше,
    расширенное до окон подачи (``push.window_*``) и «высокой воды» (``gyro_hwm_ns``) попавших кадров (``clock_offset`` у
    кадра сдвигает время гироскопа относительно сенсора; повтор отдаёт стабилизатору отсчёты до ``gyro_hwm_ns`` каждой подачи)
    и на ``stab_gyro_gap_ms`` назад (повтор проверяет историю гироскопа до первого окна). Лишние отсчёты на краях пачек
    считаются и печатаются (они повтору не мешают);
  * ``stab_control`` — операции перед кадрами вырезки и последняя смена ориентации ДО неё (она задаёт состояние в начале;
    её ``before_frame_id`` переносится на первую подачу вырезки: единственная правка строки, повтор иначе применил бы её
    ПОСЛЕ всех кадров как «хвостовую»; перенос перечислен в отчёте, ``carried_controls``);
  * события потерь полосы (``journal_records_lost{lane: stabilization}``) внутри вырезки копируются как есть, итог пишется
    с суммой их ``count`` в ``records_lost``. Потерянные записи НЕ придумываются: дыры ``frame_id`` только перечислены в отчёте.
"""

from __future__ import annotations

import json
import statistics
from dataclasses import dataclass, field
from pathlib import Path

from flight_recorder_config import Thresholds
from flight_recorder_log import Journal, int_field
from flight_recorder_stab import LAYER_OFF_NOTE, STAB_LAYER_NAME, StabIndex, child, gyro_points_of_record
from flight_recorder_stab_report import select_output_frames
from flight_recorder_time import TimeSelection
from flight_recorder_timeline import Timeline

HOLES_REPORT_LIMIT = 10  # сколько дыр frame_id печатать в тексте (в --json — все)
ORIENTATION_OPS = frozenset({"orientation_live", "orientation_freeze", "orientation_release"})
LAYER_RECORD_KINDS = ("stab_input", "stab_frame", "stab_grid", "gyro_samples", "stab_control", "stab_config")


@dataclass
class CutWindow:
    """Что попадает в вырезку: окно сенсора, окно отсчётов гироскопа и диапазон ``frame_id`` кадров по экземплярам."""

    sensor_from_ns: int
    sensor_to_ns: int
    gyro_from_ns: int
    gyro_to_ns: int
    instances: set[int]
    frame_id_range: dict[int, tuple[int, int]]  # экземпляр -> (наименьший, наибольший) frame_id вырезки
    first_input_id: dict[int, int] = field(default_factory=dict)  # экземпляр -> frame_id первой подачи вырезки
    # Смены ориентации ДО окна: (экземпляр, before_frame_id, op) -> новый before_frame_id (первая подача вырезки).
    carried_controls: dict[tuple[int, int, str], int] = field(default_factory=dict)
    # Экземпляры, у которых вырезка доходит до их последней подачи в журнале: после неё вызовов не будет, кроме хвостовых
    # операций (flush) и выданных ими выходов, и всё это остаётся в вырезке. У остальных вырезка обрывается на границе вызова.
    ends_with_instance: set[int] = field(default_factory=set)

    def wants(self, record: dict) -> bool:
        """Попадает ли строка журнала в вырезку (без учёта событий потерь: их выбирают по меткам журнала отдельно)."""
        kind = record.get("k")
        if kind in ("stab_input", "stab_frame", "stab_grid"):
            sensor_ns = int_field(record, "sensor_ns")
            return sensor_ns is not None and self.sensor_from_ns <= sensor_ns <= self.sensor_to_ns
        if kind == "stab_config":
            return int_field(record, "instance") in self.instances
        if kind == "stab_control":
            return self._wants_control(record)
        if kind == "gyro_samples":
            points = gyro_points_of_record(record) if isinstance(record.get("t"), int) else None
            return points is not None and any(self.gyro_from_ns <= point.ts <= self.gyro_to_ns for point in points)
        return False

    def _wants_control(self, record: dict) -> bool:
        instance, before_id = int_field(record, "instance"), int_field(record, "before_frame_id")
        if instance is None or before_id is None or instance not in self.frame_id_range:
            return False
        low, high = self.frame_id_range[instance]
        if instance in self.ends_with_instance and before_id > high:
            return True  # хвостовая операция экземпляра (flush после последней подачи): повтор применяет её после всех кадров
        return low <= before_id <= high or (instance, before_id, str(record.get("op"))) in self.carried_controls

    def line_for(self, record: dict, text: str) -> str:
        """Строка вырезки: дословная, кроме смены ориентации ДО окна — её ``before_frame_id`` переносится на первую подачу.

        Повтор привязывает операцию к подаче по ``before_frame_id``; операция, чей кадр в вырезку не вошёл, считается
        «хвостовой» и применилась бы ПОСЛЕ всех кадров. Перенос ставит её туда, где она задаёт состояние в начале окна.
        """
        if record.get("k") != "stab_control":
            return text
        key = (record.get("instance"), record.get("before_frame_id"), str(record.get("op")))
        if key not in self.carried_controls:  # смена ориентации внутри окна: строка дословная
            return text
        moved = dict(record, before_frame_id=self.carried_controls[key])
        return json.dumps(moved, ensure_ascii=False, separators=(",", ":"))


def _look_ahead_span_ns(index: StabIndex, rows: list, warnings: list[str]) -> int:
    """Охват look-ahead: наибольшее ``future_span_ns`` выходных кадров отрезка; иначе кадры из конфига x период кадра."""
    spans = [v for v in (int_field(child(row.frame, "look_ahead"), "future_span_ns") for row in rows) if v is not None]
    if spans:
        return max(spans)
    ordered = sorted(row.sensor_ns for row in rows)
    steps = [b - a for a, b in zip(ordered, ordered[1:]) if b > a]
    frames = index.look_ahead_frames_of(rows[0].frame["instance"])
    if frames and steps:
        return round(frames * statistics.median(steps))
    warnings.append("охват look-ahead неизвестен (у кадров нет look_ahead.future_span_ns, нет конфига): окно вырезки без него")
    return 0


def _build_window(index: StabIndex, rows: list, thresholds: Thresholds, warnings: list[str]) -> tuple[CutWindow, dict]:
    start_ns, end_ns = min(row.sensor_ns for row in rows), max(row.sensor_ns for row in rows)
    span_ns = _look_ahead_span_ns(index, rows, warnings)
    warmup_ns = round(thresholds.stab_export_warmup_s * 1e9) + span_ns
    sensor_from = start_ns - warmup_ns - round(thresholds.stab_export_margin_before_ms * 1e6)
    sensor_to = end_ns + span_ns + round(thresholds.stab_export_margin_after_ms * 1e6)
    included_inputs = [r for r in index.inputs if sensor_from <= r["sensor_ns"] <= sensor_to]
    included = [*included_inputs, *(r for r in index.frames if sensor_from <= r["sensor_ns"] <= sensor_to)]
    windows = [(int_field(child(r, "push"), "window_from_ns"), int_field(child(r, "push"), "window_to_ns")) for r in included_inputs]
    valid = [(low, high) for low, high in windows if low is not None and high is not None and high > 0]
    # Повтор отдаёт стабилизатору отсчёты до «высокой воды» каждой подачи (gyro_hwm_ns): она тоже должна быть в вырезке.
    high_waters = [v for v in (int_field(r, "gyro_hwm_ns") for r in included_inputs) if v is not None]
    gap_margin_ns = round(thresholds.stab_gyro_gap_ms * 1e6)  # повтор проверяет историю гироскопа на допуск дыры до первого окна
    gyro_from = min([sensor_from, *(low for low, _ in valid)]) - gap_margin_ns
    gyro_to = max([sensor_to, *(high for _, high in valid), *high_waters])
    ranges: dict[int, tuple[int, int]] = {}
    for record in included:
        low, high = ranges.get(record["instance"], (record["frame_id"], record["frame_id"]))
        ranges[record["instance"]] = (min(low, record["frame_id"]), max(high, record["frame_id"]))
    window = CutWindow(sensor_from, sensor_to, gyro_from, gyro_to, set(ranges), ranges)
    window.ends_with_instance = {
        instance for instance in ranges if not any(r["instance"] == instance and r["sensor_ns"] > sensor_to for r in index.inputs)
    }
    for instance, (low, _) in ranges.items():  # состояние ориентации в начале окна задаёт последняя смена ДО него
        window.first_input_id[instance] = min((r["frame_id"] for r in included_inputs if r["instance"] == instance), default=low)
        earlier = [c for c in index.controls if c["instance"] == instance and c["before_frame_id"] < low and c.get("op") in ORIENTATION_OPS]
        if earlier:
            last = max(earlier, key=lambda control: control["before_frame_id"])
            window.carried_controls[(instance, last["before_frame_id"], str(last.get("op")))] = window.first_input_id[instance]
    summary = {
        "selected_frames": len(rows), "selected_sensor_ns": [start_ns, end_ns], "look_ahead_span_ns": span_ns, "warmup_ns": warmup_ns,
        "sensor_window_ns": [sensor_from, sensor_to], "gyro_window_ns": [gyro_from, gyro_to],
    }
    return window, summary


def _read_lines(path: Path) -> list[tuple[str, dict]]:
    """Все читаемые строки журнала (текст как есть + разобранная запись) в порядке файла; нечитаемые пропускаются."""
    pairs = []
    for text in path.read_text(encoding="utf-8", errors="replace").split("\n"):
        if not text.strip():
            continue
        try:
            parsed = json.loads(text)
        except json.JSONDecodeError:
            continue
        if isinstance(parsed, dict):
            pairs.append((text, parsed))
    return pairs


def _frame_id_holes(chosen: list[dict]) -> list[dict]:
    """Дыры в номерах ``frame_id`` подач внутри вырезки: потерянные записи, которые вырезка не может воссоздать."""
    holes = []
    for instance in sorted({r["instance"] for r in chosen}):
        ids = sorted(r["frame_id"] for r in chosen if r["instance"] == instance)
        holes.extend({"instance": instance, "after_frame_id": a, "before_frame_id": b} for a, b in zip(ids, ids[1:]) if b > a + 1)
    return holes


def build_stab_export(journal: Journal, timeline: Timeline, thresholds: Thresholds, selection: TimeSelection, out_path: Path) -> dict:
    """Пишет вырезку в ``out_path`` и возвращает отчёт (``problems`` не пуст — файл НЕ записан)."""
    index = StabIndex(journal)
    warnings, problems = list(journal.warnings), []
    report: dict = {"file": str(journal.path), "out": str(out_path), "layer_enabled": index.layer_enabled, "selection": selection.describe(),
                    "written": False, "window": None, "counts": {}, "gyro": None, "lane_losses_in_cut": [], "frame_id_holes": [], "carried_controls": [], "dropped_tail_outputs": [],
                    "warnings": warnings, "problems": problems}
    if not index.layer_enabled:
        problems.append(LAYER_OFF_NOTE)
        return report
    if selection == TimeSelection():
        problems.append("нужен отрезок: --from/--to (секунды видеофайла) или --seq-from/--seq-to (вырезка всей записи не делается)")
        return report
    if out_path.resolve() == journal.path.resolve():
        problems.append("--out совпадает с исходным журналом: вырезка не должна его перезаписывать")
        return report
    rows = select_output_frames(index, timeline, selection)
    if not rows:
        problems.append(f"в отрезке ({selection.describe()}) нет выходных кадров стабилизатора")
        return report
    window, report["window"] = _build_window(index, rows, thresholds, warnings)
    pairs = _read_lines(journal.path)
    chosen = [(text, record) for text, record in pairs if record.get("k") != "header" and record.get("k") != "footer" and window.wants(record)]
    chosen, dropped_tail = _cut_at_call_boundary(pairs, chosen, window)
    report["dropped_tail_outputs"] = [
        {key: record[key] for key in ("instance", "frame_id", "seq", "sensor_ns")} for _, record in dropped_tail
    ]
    if dropped_tail:
        warnings.append(f"отброшено хвостовых выходов {len(dropped_tail)}: их подачи (а выход рождается в вызове подачи кадра X + глубина look-ahead) в вырезку не вошли")
    # Метки журнала записей окна без конфигов (конфиг старше окна и растянул бы диапазон до начала записи).
    cut_times = [record["t"] for _, record in chosen if isinstance(record.get("t"), int) and record.get("k") != "stab_config"]
    losses = [(text, record) for text, record in pairs if _is_lane_loss(record) and cut_times and min(cut_times) <= record.get("t", -1) <= max(cut_times)]
    lines = [window.line_for(record, text) for text, record in _file_order(pairs, chosen, losses)]
    chosen_records = [record for _, record in chosen]
    counts = {kind: sum(1 for record in chosen_records if record.get("k") == kind) for kind in LAYER_RECORD_KINDS}
    report["counts"] = counts
    report["gyro"] = _gyro_counts(chosen_records, window)
    report["frame_id_holes"] = _frame_id_holes([r for r in chosen_records if r.get("k") == "stab_input"])
    report["lane_losses_in_cut"] = [record for _, record in losses]
    report["carried_controls"] = [
        {"instance": key[0], "op": key[2], "original_before_frame_id": key[1], "before_frame_id": new_id} for key, new_id in window.carried_controls.items()
    ]
    lost_total = sum(int_field(record, "count") or 0 for _, record in losses)
    if losses:
        warnings.append(f"в вырезке есть потери полосы stabilization: {len(losses)} событий, {lost_total} записей; вырезка неполна, повтор по ней недостоверен")
    if report["frame_id_holes"]:
        warnings.append(f"в подачах вырезки дыры в frame_id: {len(report['frame_id_holes'])} (потерянные записи не воссоздаются)")
    header_text = next(text for text, record in pairs if record.get("k") == "header")
    ended_ns = max(cut_times, default=int_field(journal.header, "started_ns") or 0)
    footer = {"k": "footer", "ended_ns": ended_ns, "counts": {kind: n for kind, n in counts.items() if n}, "events": {"journal_records_lost": len(losses)} if losses else {},
              "records_lost": lost_total}
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text("\n".join([header_text, *lines, json.dumps(footer, ensure_ascii=False)]) + "\n", encoding="utf-8")
    report["written"] = True
    return report


def _cut_at_call_boundary(
    pairs: list[tuple[str, dict]], chosen: list[tuple[str, dict]], window: CutWindow
) -> tuple[list[tuple[str, dict]], list[tuple[str, dict]]]:
    """Обрывает вырезку на границе ВЫЗОВА стабилизатора: ``(оставленные строки, отброшенные хвостовые выходы)``.

    Выход кадра X рождается в вызове подачи кадра X + глубина look-ahead и пишется в журнал ДО ``stab_input`` этого вызова.
    Значит, выход нужен повтору только пока в вырезке есть подача, в чьём вызове он родился: оставляем ``stab_frame``, стоящие
    в файле РАНЬШЕ последней вошедшей ``stab_input`` своего экземпляра (её собственный вызов выдал выходы прямо перед ней),
    остальные отбрасываем — повтор не мог бы их выдать и счёл бы потерянными (``missing_in_replay``).
    Признак — порядок строк в файле, а не метка ``t`` (равные метки не должны решать) и не глубина look-ahead (выдача по
    бюджету задержки не равна заданному числу кадров). Экземпляры, у которых вырезка доходит до конца (``ends_with_instance``),
    не обрезаются: после последней подачи выходы выдаёт только ``flush``, а его операция входит в вырезку.
    """
    position = {id(record): index for index, (_, record) in enumerate(pairs)}
    last_input: dict[int, int] = {}
    for _, record in chosen:
        if record.get("k") == "stab_input":
            last_input[record["instance"]] = max(last_input.get(record["instance"], -1), position[id(record)])
    kept, dropped = [], []
    for item in chosen:
        record = item[1]
        past_boundary = (
            record.get("k") == "stab_frame"
            and record["instance"] not in window.ends_with_instance
            and position[id(record)] > last_input.get(record["instance"], -1)
        )
        (dropped if past_boundary else kept).append(item)
    return kept, dropped


def _is_lane_loss(record: dict) -> bool:
    return record.get("k") == "event" and record.get("event") == "journal_records_lost" and record.get("lane") == STAB_LAYER_NAME


def _file_order(pairs: list[tuple[str, dict]], chosen: list[tuple[str, dict]], losses: list[tuple[str, dict]]) -> list[tuple[str, dict]]:
    """Выбранные строки и события потерь в ИСХОДНОМ порядке файла (по идентичности объекта разобранной записи)."""
    wanted = {id(record) for _, record in (*chosen, *losses)}
    return [(text, record) for text, record in pairs if id(record) in wanted]


def _gyro_counts(chosen_records: list[dict], window: CutWindow) -> dict:
    """Сколько сырых отсчётов в вырезке, сколько из них в окне и сколько лишних на краях целых пачек."""
    inside = outside = 0
    for record in chosen_records:
        if record.get("k") != "gyro_samples":
            continue
        for point in gyro_points_of_record(record) or []:
            if window.gyro_from_ns <= point.ts <= window.gyro_to_ns:
                inside += 1
            else:
                outside += 1
    return {"records": sum(1 for r in chosen_records if r.get("k") == "gyro_samples"), "samples_in_window": inside, "samples_outside_window": outside}


def render_export_text(report: dict) -> str:
    lines = [f"Вырезка стабилизации: {report['selection']}; исходный журнал {report['file']}"]
    if report["window"] is not None:
        window = report["window"]
        lines.append(
            f"  выходных кадров отрезка {window['selected_frames']}; охват look-ahead {window['look_ahead_span_ns'] / 1e6:.1f} мс, прогрев {window['warmup_ns'] / 1e6:.1f} мс; "
            f"окно сенсора {window['sensor_window_ns'][0]}..{window['sensor_window_ns'][1]} нс, окно отсчётов {window['gyro_window_ns'][0]}..{window['gyro_window_ns'][1]} нс"
        )
    if report["written"]:
        counts = ", ".join(f"{kind}={count}" for kind, count in report["counts"].items())
        gyro = report["gyro"]
        lines.append(f"  записано в {report['out']}: {counts}")
        lines.append(f"  отсчёты гироскопа: пачек {gyro['records']}, в окне {gyro['samples_in_window']}, лишних на краях пачек {gyro['samples_outside_window']}")
        for dropped in report["dropped_tail_outputs"][:HOLES_REPORT_LIMIT]:
            lines.append(f"  отброшен хвостовой выход (его подача вне вырезки): экземпляр {dropped['instance']}, frame_id {dropped['frame_id']}, seq {dropped['seq']}")
        for carried in report["carried_controls"]:
            lines.append(f"  смена ориентации до окна ({carried['op']}, перед frame_id {carried['original_before_frame_id']}) перенесена на первую подачу вырезки, frame_id {carried['before_frame_id']}")
        for hole in report["frame_id_holes"][:HOLES_REPORT_LIMIT]:
            lines.append(f"  ДЫРА в подачах: экземпляр {hole['instance']}, после frame_id {hole['after_frame_id']} сразу {hole['before_frame_id']}")
    lines.extend(f"ПРОБЛЕМА: {problem}" for problem in report["problems"])
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)
