"""Слой «Speed & Encoder» в команде ``at``: что известно про скорость кадра, пакет которого стоит на этом времени файла.

Раздел ``records.speed_encoder`` результата ``at``: процессор шага по стадиям (и остаток до base ``cpu_ns``), показ
кодеру с задержкой от подачи, пакет кодера с задержкой кодера, запись в файл (замок, запись, ожидание очереди
записи), подсказка системе и ближайшее показание нагрева/батареи. Числа — те же формулы, что у ``lost``/``time``
(``chain_intervals``). Неоднозначная связь показ <-> пакет — не число, а проблема (``problems``, код выхода 1).
"""

from __future__ import annotations

from flight_recorder_log import int_field
from flight_recorder_speed import EncoderChain, SpeedIndex
from flight_recorder_speed_frames import CPU_STAGES, chain_intervals, format_ms, link_problem_text
from flight_recorder_timeline import FrameRecords


def _chain_for_submit(index: SpeedIndex, frame: FrameRecords, submit: dict) -> EncoderChain | None:
    """Показ кодеру, чья метка равна ``pts_ns`` подачи пакета (подача и показ одного кадра могут быть не единственными)."""
    for chain in index.chains_of_frame(frame.sensor_ns):
        if chain.present["pts_ns"] == submit.get("pts_ns"):
            return chain
    return None


def speed_section_of_frame(index: SpeedIndex, frame: FrameRecords, submit: dict, problems: list[str]) -> dict:
    """Раздел ``speed_encoder`` результата ``at``; ``problems`` пополняется неоднозначной связью."""
    chain = _chain_for_submit(index, frame, submit)
    write = chain.write if chain is not None and chain.write is not None else index.video_write_of_submit(submit)  # без encoder_output — по пакету файла
    section: dict = {"layer_enabled": index.layer_enabled, "video_step_cpu": None, "chain": None, "performance_hint": None,
                     "power_sample": index.nearest_power_sample(frame.sensor_ns),
                     "write": None if write is None else {"record": write, "lock_wait_ns": int_field(write, "lock_wait_ns"), "write_ns": int_field(write, "write_ns")}}
    step_cpu = index.step_cpu_of(frame.seq, frame.sensor_ns)
    if step_cpu is not None:
        base_cpu = int_field(frame.video_steps[0], "cpu_ns") if frame.video_steps else None
        stage_sum = sum(int_field(step_cpu, f"{stage}_ns") or 0 for stage in CPU_STAGES)
        section["video_step_cpu"] = {"record": step_cpu, "base_cpu_ns": base_cpu, "stage_sum_ns": stage_sum,
                                     "unaccounted_ns": None if base_cpu is None else base_cpu - stage_sum}
    section["performance_hint"] = index.hint_of(frame.seq, frame.sensor_ns)
    if chain is not None:
        metrics, counters, flags = chain_intervals(chain)
        section["chain"] = {"present": chain.present, "output": chain.output, "output_state": str(chain.output_state),
                            "write": chain.write, "write_state": str(chain.write_state), "packets": chain.packets, "metrics": metrics,
                            "counters": counters, "flags": flags}
        problem = link_problem_text(chain)
        if problem is not None:
            problems.append(problem)
    return section


def render_speed_lines(section: dict | None) -> list[str]:
    """Строки раздела ``speed_encoder`` для текста ``at``; ``None`` (старый результат) — пусто."""
    if section is None:
        return []
    lines = [] if section["layer_enabled"] else ["  Speed & Encoder: слой выключен на этой записи (header.layers) — только основа"]
    cpu = section["video_step_cpu"]
    if cpu is not None:
        record = cpu["record"]
        stages = ", ".join(f"{stage}={format_ms(int_field(record, f'{stage}_ns'))}" for stage in CPU_STAGES)
        lines.append(
            f"  video_step_cpu: {stages}; остаток до cpu_ns={format_ms(cpu['unaccounted_ns'])} мс (cpu_ns={format_ms(cpu['base_cpu_ns'])}); "
            f"очередь: ждёт кадров {record.get('queued_frames')}, картинок кодера в полёте {record.get('encoder_images_in_flight')}, удержано {record.get('encoder_images_held')}"
        )
    chain = section["chain"]
    if chain is not None:
        metrics, present = chain["metrics"], chain["present"]
        lines.append(
            f"  encoder_present: pts_ns={present.get('pts_ns')} {present.get('outcome')} вызов {format_ms(int_field(present, 'present_call_ns'))} мс, "
            f"задержка от подачи {format_ms(metrics.get('encoder_present_delay'))} мс, ещё ждут показа {present.get('in_flight_after')}"
        )
        output = chain["output"]
        if output is not None:
            lines.append(
                f"  encoder_output: {output.get('backend')}/{output.get('write_mode')} raw_pts_us={output.get('raw_pts_us')} "
                f"задержка кодера {format_ms(metrics.get('encoder_latency'))} мс, слив ждал {format_ms(output.get('dequeue_wait_ns'))} мс, "
                f"занят {format_ms(output.get('busy_ns'))} мс, release {format_ms(output.get('release_ns'))} мс, "
                f"ожидание места {format_ms(metrics.get('writer_handoff_wait'))} мс, глубина очереди {output.get('queue_depth', '-')}"
            )
        if chain["flags"]:
            lines.append(f"  флаги связи: {', '.join(chain['flags'])}")
    elif section["layer_enabled"]:
        lines.append("  encoder_present: показа кодеру этого кадра в журнале нет")
    write = section.get("write")
    if write is not None:  # запись в файл показываем и без цепочки (нет encoder_output): она найдена по пакету файла
        record = write["record"]
        queue_wait = chain["metrics"].get("writer_queue_wait") if chain is not None else None
        lines.append(
            f"  muxer_write: {record.get('backend')}/{record.get('track')} ожидание очереди записи {format_ms(queue_wait)} мс, "
            f"замок {format_ms(write['lock_wait_ns'])} мс, запись {format_ms(write['write_ns'])} мс"
            + (" (ждал старта муксера в буфере)" if record.get("buffered_before_start") else "")
        )
    hint = section["performance_hint"]
    if hint is not None:
        lines.append(
            f"  performance_hint: цель {format_ms(int_field(hint, 'target_ns'))} мс, отправлено {format_ms(int_field(hint, 'actual_ns'))} мс "
            f"(cpu {format_ms(int_field(hint, 'cpu_ns'))} + gpu {format_ms(int_field(hint, 'gpu_ns'))}), отчёт {hint.get('report')}, цель {hint.get('target_update')}"
        )
    power = section["power_sample"]
    if power is not None:
        temp = power.get("battery_temp_dc")
        lines.append(
            f"  ближайший power_sample: нагрев {power.get('thermal_status')}, запас {power.get('headroom', 'н/д')}, "
            f"батарея {'н/д' if temp is None else f'{temp / 10:.1f} °C'}, зарядка {power.get('charging')}, питание {power.get('power_source')}"
        )
    return lines
