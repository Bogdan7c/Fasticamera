"""Слой «Speed & Encoder» (сессия 02): индексы и связи записей слоя между собой и с основой.

Связи строятся ТОЛЬКО явными ключами записей (решение E2: арифметикой начала отсчёта нельзя):

    шаг:             ``seq`` + ``sensor_ns``  (video_step <-> video_step_cpu <-> video_step_gpu <-> performance_hint)
    подача -> показ: ``encoder_submit.pts_ns`` == ``encoder_present.pts_ns``
    показ -> пакет:  ``encoder_present.pts_ns`` ~ ``encoder_output.raw_pts_us * 1000`` (допуск ``pts_match_tolerance_ns``)
    пакет -> файл:   (``track``, ``raw_pts_us``) у ``encoder_output`` <-> ``muxer_write`` <-> base ``muxer_packet``

Связь «показ <-> пакет» только ВЗАИМНО ОДНОЗНАЧНАЯ: если к одному показу подходят два пакета (или к одному пакету
два показа) в допуске, цепочка помечается ``AMBIGUOUS`` и числа не выдумываются — потребитель печатает «неоднозначно».
Модуль только читает журнал и ничего не печатает. Числа и статистика — в ``flight_recorder_speed_frames``.
"""

from __future__ import annotations

from bisect import bisect_left, bisect_right
from dataclasses import dataclass, field
from enum import StrEnum

from flight_recorder_config import Thresholds
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_timeline import Timeline

SPEED_LAYER_NAME = "speed_encoder"  # имя слоя в header.layers
# Виды записей слоя (всё, что отдаёт ``JournalLayer::SpeedEncoder``).
SPEED_KINDS = ("video_step_cpu", "encoder_present", "encoder_output", "muxer_write", "performance_hint")

PRESENT_OK = "presented"
TRACK_VIDEO = "video"
TRACK_AUDIO = "audio"


class LinkState(StrEnum):
    """Что известно про звено цепочки: найдено однозначно, нет, неоднозначно или звено не применимо."""

    LINKED = "linked"
    MISSING = "missing"
    AMBIGUOUS = "ambiguous"
    NOT_APPLICABLE = "not_applicable"  # у показа с исходом failed пакета быть не может


@dataclass
class EncoderChain:
    """Путь одного показа кадра кодеру: подача -> показ -> пакет кодера -> запись в файл (+ пакет основы)."""

    present: dict
    submit: dict | None = None  # encoder_submit той же метки (queued); None — нет или не единственная
    output: dict | None = None
    output_state: LinkState = LinkState.MISSING
    output_candidates: list[dict] = field(default_factory=list)  # при неоднозначности — все подходящие пакеты кодера
    write: dict | None = None  # muxer_write видеодорожки этого пакета
    write_state: LinkState = LinkState.MISSING
    packets: list[dict] = field(default_factory=list)  # base muxer_packet (video, written) с тем же raw_pts_us

    @property
    def is_ambiguous(self) -> bool:
        return LinkState.AMBIGUOUS in (self.output_state, self.write_state)


class SpeedIndex:
    """Записи слоя и основы питания, разложенные по ключам связи, и цепочки показ -> пакет -> запись."""

    def __init__(self, journal: Journal, timeline: Timeline, thresholds: Thresholds) -> None:
        self.journal = journal
        self.timeline = timeline
        self._tolerance_ns = thresholds.pts_match_tolerance_ns
        layers = journal.header.get("layers")
        self.layer_enabled = isinstance(layers, list) and SPEED_LAYER_NAME in layers
        self.step_cpu_by_key: dict[tuple[int, int], dict] = {}
        self.hints_by_key: dict[tuple[int, int], dict] = {}
        self.presents: list[dict] = []
        self.outputs: list[dict] = []
        self.writes: list[dict] = []
        self.power_samples: list[dict] = []
        self.unreadable_records = 0  # записи слоя без ключей связи: пропущены, но посчитаны (не молчим)
        self._collect_records()
        self.presents.sort(key=lambda present: present["pts_ns"])
        self.outputs.sort(key=lambda output: output["raw_pts_us"])
        self.writes.sort(key=lambda write: write["write_start_ns"])
        self.power_samples.sort(key=lambda sample: sample["t"])
        # Метки в нс, по возрастанию: бинарный поиск связи не пересобирает их на каждый показ (журналы бывают на минуты).
        self._output_ns = [output["raw_pts_us"] * 1000 for output in self.outputs]
        self._present_ns = [present["pts_ns"] for present in self.presents]
        self._power_times = [sample["t"] for sample in self.power_samples]
        self._writes_by_key: dict[tuple[str, int], list[dict]] = {}
        for write in self.writes:
            self._writes_by_key.setdefault((write["track"], write["raw_pts_us"]), []).append(write)
        self._base_packets_by_raw: dict[int, list[dict]] = {}
        for packet in timeline.video_packets:
            self._base_packets_by_raw.setdefault(packet["raw_pts_us"], []).append(packet)
        self.chains: list[EncoderChain] = [self._build_chain(present) for present in self.presents]
        self._chains_by_sensor_ns: dict[int, list[EncoderChain]] = {}
        self._chain_by_write_id: dict[int, EncoderChain] = {}
        self._chain_by_output_id: dict[int, EncoderChain] = {}
        for chain in self.chains:
            if chain.output is not None:
                self._chain_by_output_id[id(chain.output)] = chain
            self._chains_by_sensor_ns.setdefault(chain.present["sensor_ns"], []).append(chain)
            if chain.write is not None:
                self._chain_by_write_id[id(chain.write)] = chain
        for chains in self._chains_by_sensor_ns.values():  # первой — удавшийся показ живой подачи: он и есть кадр в файле
            chains.sort(key=lambda chain: (str_field(chain.present, "outcome") != PRESENT_OK, str_field(chain.present, "kind") != "live"))

    # ---- разбор записей ----

    def _collect_records(self) -> None:
        for record in self.journal.records:
            kind = record.get("k")
            if kind == "video_step_cpu":
                self._keep_by_step_key(record, self.step_cpu_by_key)
            elif kind == "performance_hint":
                self._keep_by_step_key(record, self.hints_by_key)
            elif kind == "encoder_present":
                self._keep_if(record, self.presents, ("pts_ns", "sensor_ns"))
            elif kind == "encoder_output":
                self._keep_if(record, self.outputs, ("raw_pts_us", "dequeued_ns"))
            elif kind == "muxer_write":
                if str_field(record, "track") is not None:
                    self._keep_if(record, self.writes, ("raw_pts_us", "write_start_ns"))
                else:
                    self.unreadable_records += 1
            elif kind == "power_sample":
                self.power_samples.append(record)

    def _keep_by_step_key(self, record: dict, store: dict[tuple[int, int], dict]) -> None:
        seq, sensor_ns = int_field(record, "seq"), int_field(record, "sensor_ns")
        if seq is None or sensor_ns is None:
            self.unreadable_records += 1
        else:
            store.setdefault((seq, sensor_ns), record)

    def _keep_if(self, record: dict, store: list[dict], required: tuple[str, ...]) -> None:
        if all(int_field(record, name) is not None for name in required):
            store.append(record)
        else:
            self.unreadable_records += 1

    # ---- связи ----

    def _build_chain(self, present: dict) -> EncoderChain:
        submits = [s for s in self.timeline.all_submits_by_pts.get(present["pts_ns"], []) if s.get("outcome") == "queued"]
        chain = EncoderChain(present=present, submit=submits[0] if len(submits) == 1 else None)
        if str_field(present, "outcome") != PRESENT_OK:
            chain.output_state = LinkState.NOT_APPLICABLE
            chain.write_state = LinkState.NOT_APPLICABLE
            return chain
        candidates = self._outputs_near(present["pts_ns"])
        if not candidates:
            return chain
        chain.output_candidates = candidates
        if len(candidates) > 1:
            chain.output_state = LinkState.AMBIGUOUS
            return chain
        output = candidates[0]
        if len(self._presented_near(output["raw_pts_us"] * 1000)) > 1:  # два показа претендуют на один пакет
            chain.output_state = LinkState.AMBIGUOUS
            return chain
        chain.output, chain.output_state = output, LinkState.LINKED
        chain.packets = self._base_packets_by_raw.get(output["raw_pts_us"], [])
        writes = self._writes_by_key.get((TRACK_VIDEO, output["raw_pts_us"]), [])
        if len(writes) > 1:
            chain.write_state = LinkState.AMBIGUOUS
        elif writes:
            chain.write, chain.write_state = writes[0], LinkState.LINKED
        return chain

    def _outputs_near(self, pts_ns: int) -> list[dict]:
        low = bisect_left(self._output_ns, pts_ns - self._tolerance_ns)
        high = bisect_right(self._output_ns, pts_ns + self._tolerance_ns)
        return self.outputs[low:high]

    def _presented_near(self, pts_ns: int) -> list[dict]:
        """Показы с исходом ``presented`` и меткой в допуске от ``pts_ns`` (неудавшиеся пакета не дают)."""
        low = bisect_left(self._present_ns, pts_ns - self._tolerance_ns)
        high = bisect_right(self._present_ns, pts_ns + self._tolerance_ns)
        return [present for present in self.presents[low:high] if str_field(present, "outcome") == PRESENT_OK]

    # ---- запросы ----

    def chains_of_frame(self, sensor_ns: int) -> list[EncoderChain]:
        """Цепочки показов кодеру кадра; первая — живая подача (она и есть кадр в файле), если есть."""
        return self._chains_by_sensor_ns.get(sensor_ns, [])

    def chain_of_write(self, write: dict) -> EncoderChain | None:
        return self._chain_by_write_id.get(id(write))

    def video_write_of_frame(self, sensor_ns: int) -> dict | None:
        """Запись видеопакета кадра в файл (``muxer_write``) БЕЗ требования связи с ``encoder_output``.

        Сначала цепочка показ -> пакет кодера -> запись; нет её (``encoder_output`` нет или связь спорная, как на ПК-стенде) —
        запись по пакету файла: подача кадра -> ``muxer_packet`` -> (видео, ``raw_pts_us``). Не единственная — ``None``.
        """
        chains = self.chains_of_frame(sensor_ns)
        if chains and chains[0].write is not None:
            return chains[0].write
        frame = self.timeline.frame(sensor_ns)
        for submit in [] if frame is None else frame.submits:
            write = self.video_write_of_submit(submit)
            if write is not None:
                return write
        return None

    def video_write_of_submit(self, submit: dict) -> dict | None:
        """Запись пакета подачи через пакет файла (подача -> ``muxer_packet`` -> ``muxer_write``); не единственная — ``None``."""
        packets = self.timeline.packets_of_submit.get(id(submit), [])
        writes = self._writes_by_key.get((TRACK_VIDEO, packets[0]["raw_pts_us"]), []) if len(packets) == 1 else []
        return writes[0] if len(writes) == 1 else None

    def chain_of_output(self, output: dict) -> EncoderChain | None:
        """Цепочка, к которой пакет кодера привязан однозначно; ``None`` — пакет без показа или связь неоднозначна."""
        return self._chain_by_output_id.get(id(output))

    def step_cpu_of(self, seq: int | None, sensor_ns: int) -> dict | None:
        return None if seq is None else self.step_cpu_by_key.get((seq, sensor_ns))

    def hint_of(self, seq: int | None, sensor_ns: int) -> dict | None:
        return None if seq is None else self.hints_by_key.get((seq, sensor_ns))

    def nearest_power_sample(self, time_ns: int) -> dict | None:
        """Ближайшее по времени показание монитора нагрева и батареи (раз в ~2 с)."""
        if not self.power_samples:
            return None
        index = bisect_left(self._power_times, time_ns)
        around = self.power_samples[max(index - 1, 0) : index + 1]
        return min(around, key=lambda sample: abs(sample["t"] - time_ns))

    def writes_of_track(self, track: str) -> list[dict]:
        return [write for write in self.writes if write["track"] == track]

    def ambiguous_chains(self) -> list[EncoderChain]:
        return [chain for chain in self.chains if chain.is_ambiguous]

    def has_any_speed_records(self) -> bool:
        return bool(self.step_cpu_by_key or self.presents or self.outputs or self.writes or self.hints_by_key)
