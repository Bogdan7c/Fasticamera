//! Общий стенд «запись видео на настоящем бэкенде» для тестов журнала «чёрного ящика»: бэкенд с подставным кодером,
//! камера, которая шлёт кадры, и сценарии `steady_run` (без потерь) и `busy_encoder_run` (кодер занят окно кадров).
//! Вынесено из `vulkan_flight_journal.rs`, чтобы тесты слоёв журнала (скорость и кодер) пользовались тем же стендом,
//! а не его копией.

#![allow(dead_code, reason = "каждый тест берёт своё подмножество помощников")]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение сигнализирует о провале"
)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use crate::flight_journal_rig::JournalFile;
use crate::video_path_rig::RenderWithVideoSteps as _;
use crate::video_path_rig::{
    EncoderBusyGate, EncoderLog, RecordingSink, arm_and_attach_sink, arm_spec, stop_and_disarm,
    wake_until_viewfinder_queue_is_empty,
};
use crate::viewfinder_rig::{ViewfinderBench, flush_encoder_presents, frame_timestamp, neutral_gray, offer, timing};
use frame_journal::JournalSink;
use render_loop::backend::DisplayBackend as _;
use render_loop::config::{
    DisplayColorConfig, DisplayPresentTiming, RenderLoopConfig, VideoPathAbConfig, ViewfinderConfig, WhiteBalanceConfig,
};
use render_loop::viewfinder::{
    RecordBoundary, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeSinkDiagnostics,
    VideoProbeTargetExtent,
};
use serde_json::Value;
use video_contract::VideoFps;

pub const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };

pub fn bench_config(display_present: DisplayPresentTiming) -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: WhiteBalanceConfig {
                max_hidden_frames: 0,
                ..WhiteBalanceConfig::default()
            },
            ..ViewfinderConfig::default()
        },
        video_path_ab: VideoPathAbConfig {
            display_present,
            ..VideoPathAbConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

/// Единая видеоцепочка: картинка «для показа» знает, какой кадр в ней лежит (связь «показ ↔ кадр»).
pub fn unified_spec() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

/// Итог запуска: что увидел подставной кодер и счётчики потерь.
pub struct Run {
    /// `(present_id, pts)` каждого кадра, принятого `queue_present` кодера.
    pub presented: Vec<(u32, i64)>,
    pub probe: VideoProbeSinkDiagnostics,
}

impl Run {
    pub fn presented_pts(&self) -> Vec<i64> {
        self.presented.iter().map(|&(_, pts)| pts).collect()
    }

    /// Числа, которые обязаны совпасть у запусков с включённым и выключенным журналом.
    pub fn deterministic_counters(&self) -> [u64; 6] {
        [
            self.probe.frames_composed,
            self.probe.drops_camera_lost,
            self.probe.drops_queue_overflow,
            self.probe.drops_encoder_busy,
            self.probe.drops_render_not_live,
            self.probe.drops_encoder_error,
        ]
    }
}

/// Стенд записи: бэкенд с подставным кодером и пробуждения потока, которыми тест управляет по событиям сценария
/// («поток успевает» = очередь видоискателя пуста, а не пауза).
pub struct RecordingStand {
    pub bench: ViewfinderBench,
    pub log: Arc<Mutex<EncoderLog>>,
    pub busy_gate: EncoderBusyGate,
    pub next_wake: u64,
    pub total_frames: usize,
}

impl RecordingStand {
    /// `None` — GPU пропущен осознанно.
    pub fn start(journal: JournalSink, total_frames: usize) -> Option<Self> {
        let mut bench = ViewfinderBench::start_with_journal(
            &bench_config(DisplayPresentTiming::default()),
            neutral_gray(),
            total_frames,
            journal,
        )?;
        let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
        let busy_gate = sink.busy_gate();
        arm_and_attach_sink(
            &mut bench.backend,
            unified_spec(),
            Box::new(sink),
            RecordBoundary::from_nanos(frame_timestamp(0)),
        );
        Some(Self {
            bench,
            log,
            busy_gate,
            next_wake: 0,
            total_frames,
        })
    }

    /// Камера присылает кадр `index` (метка сенсора — функция номера; номер кадра камеры — `index + 1`).
    pub fn camera_delivers(&self, index: usize) {
        offer(
            &self.bench.stream,
            self.bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &self.bench.returned,
        );
    }

    /// Одно пробуждение потока: шаги видео и кадр показа.
    pub fn wake(&mut self) {
        self.bench.backend.render_with_video_steps(timing(self.next_wake));
        self.next_wake += 1;
    }

    /// Пробуждение и ожидание, пока поток разберёт очередь до конца.
    pub fn wake_and_catch_up(&mut self) {
        self.wake();
        let Self { bench, next_wake, .. } = self;
        wake_until_viewfinder_queue_is_empty(&bench.stream, || {
            bench.backend.render_with_video_steps(timing(*next_wake));
            *next_wake += 1;
        });
    }

    /// Дописывает запись, останавливает её на последнем кадре, снимает итог и освобождает стенд (после снятия
    /// взвода собраны и времена GPU всех шагов).
    pub fn finish(mut self) -> Run {
        self.wake_and_catch_up();
        flush_encoder_presents(&mut self.bench.backend, frame_timestamp(self.total_frames));
        let probe = self.bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
        let presented = self.log.lock().expect("log").presented.clone();
        stop_and_disarm(
            &mut self.bench.backend,
            RecordBoundary::from_nanos(frame_timestamp(self.total_frames - 1)),
        );
        self.bench.finish();
        Run { presented, probe }
    }
}

/// Запись без потерь: камера шлёт кадр на пробуждение, поток успевает.
pub fn steady_run(journal: JournalSink, frames: usize) -> Option<Run> {
    let mut stand = RecordingStand::start(journal, frames)?;
    for index in 0..frames {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
    Some(stand.finish())
}

/// Запись, в которой кодер «занят» для кадров `first_busy..first_busy + busy_frames` (ворота закрывает тест).
pub fn busy_encoder_run(journal: JournalSink, frames: usize, first_busy: usize, busy_frames: usize) -> Option<Run> {
    let mut stand = RecordingStand::start(journal, frames)?;
    let busy_end = first_busy + busy_frames;
    for index in 0..frames {
        if index == first_busy {
            stand.busy_gate.hold_encoder_busy();
        }
        if index == busy_end {
            stand.busy_gate.release_encoder();
            stand.wake_and_catch_up();
        }
        stand.camera_delivers(index);
        if (first_busy..busy_end).contains(&index) {
            // Кодер занят: поток просыпается, но разобрать очередь не может — кадры копятся.
            stand.wake();
        } else {
            stand.wake_and_catch_up();
        }
    }
    Some(stand.finish())
}

/// Целое поле записи как `u64` (номера кадров и показов).
pub fn unsigned(record: &Value, field: &str) -> u64 {
    record[field]
        .as_u64()
        .unwrap_or_else(|| panic!("поле `{field}` не неотрицательное целое в {record}"))
}

/// Множество `(seq, sensor_ns, slot)` записей `kind`.
pub fn step_keys(file: &JournalFile, kind: &str) -> BTreeSet<(u64, i64, u64)> {
    file.of_kind(kind)
        .into_iter()
        .map(|record| {
            (
                unsigned(record, "seq"),
                JournalFile::int(record, "sensor_ns"),
                unsigned(record, "slot"),
            )
        })
        .collect()
}
