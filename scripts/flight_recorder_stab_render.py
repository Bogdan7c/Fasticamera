"""Текст команды ``stab``: из словаря отчёта (``flight_recorder_stab_report``) — короткие строки для человека.

Углы в тексте — градусы, скорости — °/с, время — мс; в ``--json`` те же числа остаются словарём без округления.
"""

from __future__ import annotations


def _num(value: float | None, digits: int = 2) -> str:
    return "н/д" if value is None else f"{value:.{digits}f}"


def _mean_max(spread: dict | None, digits: int = 2) -> str:
    return "н/д" if spread is None else f"{spread['mean']:.{digits}f}/{spread['max']:.{digits}f}"


def _config_line(config: dict) -> str:
    budget = config["latency_budget_ms"]
    return (
        f"экземпляр {config['instance']}: режим {config['mode']}, look-ahead {config['look_ahead_frames']} кадров, "
        f"бюджет задержки {_num(budget, 1)} мс, версия алгоритма {config['algorithm_version']}, записи конфига {config['reasons']}"
    )


def _row_lines(row: dict) -> list[str]:
    """Две строки на группу: движение и поправка, затем упор/ограничитель/горизонт/гироскоп."""
    outcomes = ", ".join(f"{name}={count}" for name, count in row["outcomes"].items())
    correction = row["correction_deg"]
    corrections = " ".join(f"{axis}={_mean_max(correction[axis])}" for axis in ("x", "y", "z"))
    limiter = row["limiter_deg"]
    limiter_text = " ".join(f"{name}={_num(limiter[name]['max_abs'])}" for name in ("swing_x", "swing_y", "roll"))
    look = row["look_ahead"]
    horizon = row["horizon"]
    gyro = row["gyro"]
    push = row["push"]
    gyro_text = (
        f"гироскоп {gyro['rate_hz']:.0f} Гц, наибольший промежуток {gyro['max_gap_ms']:.1f} мс"
        if gyro is not None
        else f"гироскоп (по подаче) отсчётов в окне от {push['samples_min'] if push['samples_min'] is not None else 'н/д'}, промежуток до {_num(push['max_spacing_ms'], 1)} мс"
    )
    head = (
        f"{row['label']}: кадров {row['frames']} (seq {row['seq_first']}..{row['seq_last']}; {outcomes}); "
        f"скорость камеры ср/макс {_mean_max(row['camera_speed_deg_s'])} °/с, сглаженная {_mean_max(row['smoothed_speed_deg_s'])} °/с; "
        f"поправка ср/макс° {corrections}; автозум {_mean_max(row['auto_zoom'], 3)}, кроп {_mean_max(row['crop_scale'], 3)}"
    )
    tail = (
        f"    упор {row['clamped_frames']}/{row['frames']} ({row['clamped_share'] * 100:.0f}%), сетка у границы (grid_boundary_flag) {row['grid_boundary_frames']}, "
        f"запасная сетка {row['fallback_grid_frames']}, запас до края мин {_num(row['edge_margin_px_min'], 1)} px, "
        f"сдвиг сетки макс {_num(row['grid_shift_max_px'], 1)} px; ограничитель макс° {limiter_text}; "
        f"look-ahead мин {look['future_frames_min']} кадров/{_num(look['future_span_ms_min'], 1)} мс, сужение мин {_num(look['narrowing_min'], 2)}; "
        f"горизонт: наклон камеры макс {_num(horizon['camera_roll_deg_max_abs'])}°, применённый крен макс {_num(horizon['applied_roll_deg_max_abs'])}°, "
        f"упор горизонта {horizon['at_limit_frames']} кадров; {gyro_text}"
    )
    lines = [head, tail]
    if row["non_finite_frames"]:
        lines.append(f"    НЕЧИСЛО в записях: {row['non_finite_frames']} кадров (числа выше посчитаны без них)")
    return lines


def render_stab_text(report: dict) -> str:
    lines = [f"Стабилизация: {report['selection']}; выходных кадров {report['frames']}; режимы {', '.join(report['modes']) or 'н/д'}"]
    lines.extend(f"Конфиг: {_config_line(config)}" for config in report["configs"])
    lines.extend(f"ВАЖНО: {note}" for note in report["notes"])
    if report["total"] is not None:
        lines.append("Итого по отрезку:")
        lines.extend(f"  {line}" for line in _row_lines({"label": "отрезок", **report["total"]}))
        lines.append(f"По {'кадрам' if report['per'] == 'frame' else 'секундам файла'}:")
        for row in report["rows"]:
            lines.extend(f"  {line}" for line in _row_lines(row))
    lines.extend(f"ПРОБЛЕМА: {problem}" for problem in report["problems"])
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)
