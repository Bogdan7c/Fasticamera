#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Помощники интеграционных тестов. Каждый тестовый файл использует свою часть, поэтому
//! `dead_code` здесь разрешён (общий модуль подключается в каждый бинарник целиком).
#![allow(dead_code)]

pub mod inputs;
pub mod processing;
pub mod stab;
pub mod three_a;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use frame_journal::record::{
    BaseRecord, CameraFrameRecord, EncoderSubmitKind, EncoderSubmitOutcome, EncoderSubmitRecord, EventRecord,
    FrameLostReason, MetaState, MuxerBackend, MuxerPacketOutcome, MuxerPacketRecord, MuxerTrack, ScreenPresentedRecord,
    ScreenTickOutcome, ScreenTickRecord, StaticLabel, VideoStepGpuRecord, VideoStepOutcome, VideoStepRecord,
};
use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalLayer,
    JournalService, JournalSummaryGrid, LayerSet, RecordingJournalEnd, RecordingJournalStart, RecordingMode,
    RecordingSummary, SceneJournalStart, SettingsSnapshot, ShaderSummaryRecord, SummaryExtent, SummaryFrameKey,
    SummaryShape, SummaryShapeError, SummaryUnit, VideoInfo,
};
use serde_json::Value;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Временный каталог с уборкой (`tempfile` в зависимости не входит).
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("frame-journal-it-{}-{label}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Частые такты: тесты идут быстро.
pub fn fast_config() -> JournalConfig {
    JournalConfig {
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        prehistory_ms: 500,
        ..JournalConfig::default()
    }
}

pub fn service_in(directory: &Path, config: JournalConfig) -> JournalService {
    JournalService::new(config, JournalDirectory::new(directory)).unwrap()
}

pub fn enable(service: &JournalService) {
    service.set_desired(JournalDesired::enabled(LayerSet::empty()));
}

/// Набор слоёв с одним продуктовым слоем «Обработка и зум».
pub fn processing_zoom_layers() -> LayerSet {
    LayerSet::empty().with(JournalLayer::ProcessingZoom)
}

/// Включает журнал с продуктовым слоем «Обработка и зум» и заданной сеткой зон.
pub fn enable_processing_zoom(service: &JournalService, grid: JournalSummaryGrid) {
    service.set_desired(JournalDesired::enabled(processing_zoom_layers()).with_summary_grid(grid));
}

/// Поля тестовой сводки: два, чтобы видеть раскладку «по полям».
pub const SUMMARY_FIELDS: &[&str] = &["clipped_px", "luma_q1023_sum"];

/// Слово тестовой сводки кадра `seq` для зоны `zone` и поля `field`: по числу видно, чьё оно.
pub fn summary_word(seq: u64, zone: usize, field: usize) -> u32 {
    (seq * 1000) as u32 + (zone * SUMMARY_FIELDS.len() + field) as u32
}

/// Сводка стадии `video_tail` кадра `seq` на сетке `grid` (числа см. [`summary_word`]).
pub fn summary_record(seq: u64, grid: JournalSummaryGrid) -> Result<ShaderSummaryRecord, SummaryShapeError> {
    let words: Vec<u32> = (0..grid.zone_count())
        .flat_map(|zone| (0..SUMMARY_FIELDS.len()).map(move |field| summary_word(seq, zone, field)))
        .collect();
    ShaderSummaryRecord::new(
        SummaryFrameKey {
            seq,
            sensor_ns: 1_000 * seq as i64,
            slot: (seq % 3) as u32,
        },
        SummaryShape {
            stage: StaticLabel::new("video_tail"),
            variant: StaticLabel::new("ha_dual_lut"),
            unit: SummaryUnit::Pixel,
            field_names: SUMMARY_FIELDS,
            grid,
            extent: SummaryExtent {
                width: 1920,
                height: 1080,
            },
            group: SummaryExtent { width: 64, height: 8 },
        },
        &words,
    )
}

pub fn start_for(file_name: &str) -> RecordingJournalStart {
    RecordingJournalStart {
        app: AppInfo {
            version: "0.1.0".to_owned(),
            build_type: "release".to_owned(),
        },
        device: DeviceInfo {
            model: "test-phone".to_owned(),
        },
        mode: RecordingMode::Video,
        video: VideoInfo {
            file_name: file_name.to_owned(),
            container: "mov".to_owned(),
            muxer_backend: "rust_mov".to_owned(),
            width: 1920,
            height: 1080,
            fps: 60.0,
            codec: "hevc".to_owned(),
            dynamic_range: "sdr".to_owned(),
            stabilization: "standard".to_owned(),
        },
        settings: SettingsSnapshot::new()
            .with_flag("flight_recorder", true)
            .with_text("resolution", "1080p"),
        thermal_at_start: None,
        power_at_start: None,
        performance_hint: None,
    }
}

/// Старт журнала сцены `scene_id` в каталоге `scene_directory` (каталог должен существовать).
pub fn scene_start_for(scene_directory: &Path, scene_id: &str) -> SceneJournalStart {
    SceneJournalStart {
        app: AppInfo {
            version: "0.1.0".to_owned(),
            build_type: "release".to_owned(),
        },
        device: DeviceInfo {
            model: "test-phone".to_owned(),
        },
        settings: SettingsSnapshot::new().with_flag("raw_scene", true),
        thermal_at_start: None,
        power_at_start: None,
        performance_hint: None,
        scene_id: frame_journal::record::SceneJournalId::new(scene_id).unwrap(),
        scene_directory: scene_directory.to_path_buf(),
    }
}

pub fn begin(service: &JournalService, file_name: &str) -> PathBuf {
    match service.begin_recording(start_for(file_name)) {
        BeginOutcome::Started { path } => path,
        other => panic!("begin_recording: {other:?}"),
    }
}

pub fn end(service: &JournalService) -> RecordingSummary {
    match service.end_recording(RecordingJournalEnd::now()) {
        EndOutcome::Finished(summary) => summary,
        other => panic!("end_recording: {other:?}"),
    }
}

/// Читает журнал построчно; каждая строка обязана быть валидным JSON.
pub fn read_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}

/// Ждёт, пока условие станет истинным; возвращает, сколько ждали.
pub fn wait_until(limit: Duration, mut condition: impl FnMut() -> bool) -> Option<Duration> {
    let started = Instant::now();
    while started.elapsed() < limit {
        if condition() {
            return Some(started.elapsed());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    None
}

pub fn camera_frame(seq: u64) -> BaseRecord {
    BaseRecord::CameraFrame(CameraFrameRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        frame_number: Some(seq as i64),
        exposure_ns: Some(8_000_000),
        iso: Some(100),
        frame_duration_ns: Some(16_666_666),
        meta: MetaState::Paired,
        missing_reason: None,
    })
}

/// По одной записи каждого вида основы (события и действия — отдельными вызовами в тестах).
pub fn one_of_each_kind(seq: u64) -> Vec<BaseRecord> {
    vec![
        camera_frame(seq),
        BaseRecord::VideoStep(VideoStepRecord {
            seq,
            sensor_ns: 1,
            slot: 0,
            route: StaticLabel::new("direct"),
            wait_ns: 1,
            cpu_ns: 2,
            outcome: VideoStepOutcome::Submitted,
        }),
        BaseRecord::VideoStepGpu(VideoStepGpuRecord {
            seq,
            sensor_ns: 1,
            slot: 0,
            gpu_total_ns: 3,
            denoise_align_ns: None,
            isp_warp_ns: None,
            encoder_compose_ns: None,
        }),
        BaseRecord::EncoderSubmit(EncoderSubmitRecord {
            seq: Some(seq),
            sensor_ns: 1,
            pts_ns: 2,
            kind: EncoderSubmitKind::Live,
            outcome: EncoderSubmitOutcome::Queued,
            drop_reason: None,
            encoder_present_id: None,
        }),
        BaseRecord::MuxerPacket(MuxerPacketRecord {
            backend: MuxerBackend::RustMov,
            track: MuxerTrack::Video,
            raw_pts_us: 1,
            file_pts_us: Some(1),
            size_bytes: 10,
            key_frame: true,
            outcome: MuxerPacketOutcome::Written,
            forced_step_us: None,
        }),
        BaseRecord::ScreenTick(ScreenTickRecord {
            tick: seq,
            outcome: ScreenTickOutcome::Presented,
            swapchain_gen: 1,
            present_id: Some(seq),
            shown_seq: Some(seq),
            shown_sensor_ns: Some(1),
        }),
        BaseRecord::ScreenPresented(ScreenPresentedRecord {
            swapchain_gen: 1,
            present_id: seq,
            actual_ns: 5,
            desired_ns: Some(4),
        }),
        BaseRecord::Event(EventRecord::FrameLost {
            reason: FrameLostReason::EncoderBusy,
            seq: Some(seq),
            sensor_ns: None,
            pts_ns: None,
            lost_frames: None,
            frame_number: None,
            place: None,
        }),
    ]
}
