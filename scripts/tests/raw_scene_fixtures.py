"""Образец отчёта ``raw_scene`` (как его присылает сценарий ``video-budget`` при включённой RAW-сцене) для тестов ПК-проверок."""

from __future__ import annotations

import copy

SCENES_DIRECTORY = "/storage/emulated/0/Android/data/dev.fasticamera/files/raw-scenes"
SCENE_NAME = "20261218-101500"


def sample_report(acceptance: str = "measure_only") -> dict:
    """Здоровый отчёт: сцена закрыта остановкой, разгон кончился, потерь рекордера нет."""
    return {
        "kind": "raw_scene",
        "plan": {"duration_ms": 10000, "acceptance": acceptance, "actions": ["zoom"]},
        "scene": {"name": SCENE_NAME, "directory": f"{SCENES_DIRECTORY}/{SCENE_NAME}", "closed": True},
        "recording": {"recorded_ms": 10020, "stop": "pressed_by_scenario", "actions": []},
        "findings": {
            "ending": {"kind": "stopped"},
            "main": {"frames": 600, "segments": 1, "useful_frames": 480, "useful_ms": 7990.5},
            "warm_up": {
                "planned_ms": 2000.0,
                "reached": True,
                "end_frame": {"stream": "main", "sequence": 120, "index": 120},
            },
            "memory": {
                "recorded": True,
                "reset": [{"owner": "denoise_history", "stream": "main", "sequence": 0}],
                "kept": ["white"],
                "white_kept": True,
            },
            "losses": {
                "camera_lost_frames": 0,
                "recorder_lost_frames": 0,
                "discarded_on_stream_change": 0,
                "frames_without_full_result": 0,
                "pauses": 0,
                "stream_changes": 0,
            },
            "reader_pool_exhaustions": 0,
            "sensors": [
                {"file": "gravity.jsonl", "kind": "gravity", "samples": 500, "lost_samples": 0, "loss_events": 0, "rate_hz": 50.0},
                {"file": "gyro.jsonl", "kind": "gyroscope", "samples": 2000, "lost_samples": 0, "loss_events": 0, "rate_hz": 200.0},
            ],
        },
        "inputs": {
            "journal_schema": 3,
            "input_lines": 1850,
            "inputs_by_kind": {"camera_frame": 1200, "sensor_delivery": 600, "settings_state": 1, "look_recipe": 1},
            "missing_ordinals": 0,
            "repeated_at_file_start": {"settings_state": 1, "look_recipe": 1},
            "settings_snapshot": "matches_journal_state",
            "versions_present": True,
            "stabilizer_deliveries_on_scene_frames": 600,
            "main_stream_frames": 600,
            "problems": [],
        },
        "cost": {
            "full_result": {
                "window": "from_screen_settled_to_scene_read",
                "copies": 600,
                "copy_failures": 0,
                "callback_thread_ms_total": 30.0,
                "callback_thread_ms_avg": 0.05,
                "callback_thread_ms_max_since_process_start": 0.4,
            },
            "hub_locks": lock_cost(),
            "recorder": recorder_cost(),
            "orientation_rate_hz": 50.0,
            "not_captured": [],
        },
        "skipped": [
            {"section": "video_path_timing_window", "why": "not_applicable_to_scene", "detail": "нет окна"},
            {"section": "three_a_window", "why": "not_applicable_to_scene", "detail": "нет окна"},
        ],
        "heat": {"start": {"status": "none", "headroom": 0.1}, "end": {"status": "light", "headroom": 0.3}},
        "steps": [{"name": "raw_scene_record", "passed": True, "duration_ms": 12000, "detail": "сцена закончилась"}],
        "violations": [],
    }


def phase(p50: float, count: int = 600) -> dict:
    """Сводка одной фазы, как её пишет сценарий (мс)."""
    return {"count": count, "p50_ms": p50, "p95_ms": p50 * 1.5, "max_ms": p50 * 3, "total_ms": p50 * count}


def lock_cost() -> dict:
    """Замок хаба за окно (одна роль — полный набор ролей не нужен строке)."""
    role = {"samples": 600, "total_ms": 3.0, "avg_ms": 0.005, "max_ms_since_process_start": 0.2}
    return {
        "window": "from_screen_settled_to_scene_read",
        "camera_wait": role,
        "camera_hold": role,
        "consumers_wait": role,
        "consumers_hold": role,
    }


def recorder_cost(sensor_count: int = 3, secondary: bool = False) -> dict:
    """Цена рекордера: стадии, запись на накопитель отдельно от прочей работы писателя, датчики, счётчики."""
    stage = {"stage_frame": phase(8.0), "write_blob": phase(1.0), "wait_for_cell": phase(0.2, 12), "switch_stream": phase(45.0, 2)}
    kinds = ["gyroscope", "accelerometer", "gravity", "light", "magnetometer", "pressure"]
    sensors = [
        {
            "name": f"sensor-{index}",
            "kind": kinds[index % len(kinds)],
            "state": "read",
            "samples_recorded": 2000 + index,
            "samples_lost": index,
            "loss_events": 1,
            "samples_rejected": 0,
            "subscription_non_finite": 2 if index == 1 else None,
        }
        for index in range(sensor_count)
    ]
    sensors.append({"name": "late", "kind": "light", "state": "not_read"})
    return {
        "stages": {
            "main": stage,
            **({"secondary": stage} if secondary else {}),
            "writer": {
                "frame_call": phase(15.0),
                "frame_bytes_to_storage": phase(13.0),
                "frame_other_work": phase(2.0),
                "sensor_round": phase(0.4, 3000),
                "audio_item": phase(0.1, 900),
                "control_command": phase(0.3, 4),
            },
        },
        "sensors": sensors,
        "counters": {
            "frames_without_full_result": 0,
            "frames_dropped_while_paused": 0,
            "frames_discarded_on_stream_change": 0,
            "stream_changes": 0,
            "staging_cells_reallocated": 0,
            "sensor_samples_rejected": 1,
            "audio_items_rejected": 0,
            "memory_rows_rejected": 0,
        },
        "stop_ms": 12.5,
        "finish_ms": 480.0,
    }


def passed_result(report: dict | None = None) -> dict:
    """Результат сценария «прошёл» с отчётом сцены."""
    return {"scenario": "video-budget", "status": "passed", "report": copy.deepcopy(report or sample_report())}


def mutated(acceptance: str = "measure_only", **changes: object) -> dict:
    """Результат с отчётом, в котором по путям ``a.b.c`` заменены значения (``None`` убирает ключ)."""
    result = passed_result(sample_report(acceptance))
    for path, value in changes.items():
        node = result["report"]
        parts = path.split("__")
        for part in parts[:-1]:
            node = node[part]
        if value is None:
            node.pop(parts[-1], None)
        else:
            node[parts[-1]] = value
    return result
