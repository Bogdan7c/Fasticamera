//! Стенд пар `Dual-Cam`: две камеры, бэкенд и подача кадров по периодам 30 к/с (общий для тестов пар и прямой записи).

use std::sync::Arc;

use camera_contract::geometry::SensorOrientation;
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig, StreamEpoch, ViewfinderPacing};
use render_loop::backend::DisplayBackend;
use render_loop::config::RenderLoopConfig;
use render_loop::viewfinder::{
    DualCamArm, DualCamRenderConfig, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode,
};
use render_loop::vulkan_backend::{CameraImporterFactory, SharedFrameSumSink, VulkanDisplayBackend};
use video_contract::{PipGeometry, VideoFps};

use super::DualCamColorImporter;
use super::{offer_dual, offer_dual_with_hints};
use crate::lens_flip_rig::{
    BACK_SIZE, DISPLAY_SIZE, ENCODER_EXTENT, FRONT_SIZE, passport_for, render_config, timing_at,
};
use crate::support::{Journal, fake_surface};
use crate::video_path_rig::{RenderWithVideoSteps as _, arm_spec};
use crate::viewfinder_rig::{self, GRAY_TS, MANUAL_KELVIN, Returned};
use crate::vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_frame_sums_or_skip,
    headless_camera_backend_with_white_or_skip, held_white,
};

/// Период файла 30 к/с, нс.
pub const PERIOD_30_NS: i64 = 1_000_000_000 / 30;
/// Фронталка опережает заднюю на постоянную фазу (меньше полупериода): каждая задняя — своя пара.
pub const FRONT_PHASE_LEAD_NS: i64 = 7_000_000;
/// Сколько кадров пишется в файл.
pub const RECORDED_FRAMES: usize = 24;
/// Номера кадров фронталки отделены от задней, чтобы импортёр различал их.
pub const FRONT_SEQUENCE_OFFSET: i64 = 1_000;

/// Две камеры, бэкенд и подача кадров стенда.
pub struct DualRig {
    pub backend: VulkanDisplayBackend,
    pub primary: RawFrameStream,
    pub secondary: RawFrameStream,
    pub primary_epoch: StreamEpoch,
    pub secondary_epoch: StreamEpoch,
    pub primary_returned: Arc<Returned>,
    pub secondary_returned: Arc<Returned>,
    pub frame_index: u64,
    pub sequence: i64,
    pub now_ns: i64,
}

impl DualRig {
    pub fn new() -> Option<Self> {
        Self::with_config(render_config())
    }

    /// Стенд с заданной конфигурацией цикла рендера (например, половинное превью прямых шагов).
    pub fn with_config(config: RenderLoopConfig) -> Option<Self> {
        Self::with_wiring(config, None, None)
    }

    /// Стенд с приёмником сумм и картинок кадров.
    pub fn with_frame_sums(config: RenderLoopConfig, frame_sums: SharedFrameSumSink) -> Option<Self> {
        Self::with_wiring(config, None, Some(frame_sums))
    }

    /// Стенд с журналом «чёрного ящика»: приёмник подключается ДО присоединения surface (пока статистику не забрала
    /// сессия показа).
    pub fn with_journal(sink: frame_journal::JournalSink) -> Option<Self> {
        Self::with_wiring(render_config(), Some(sink), None)
    }

    fn with_wiring(
        config: RenderLoopConfig,
        journal_sink: Option<frame_journal::JournalSink>,
        frame_sums: Option<SharedFrameSumSink>,
    ) -> Option<Self> {
        let stream_config = RawFrameStreamConfig {
            viewfinder_pacing: ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            ..RawFrameStreamConfig::default()
        };
        let primary = RawFrameStream::new(stream_config.clone());
        let secondary = RawFrameStream::new(stream_config);
        let importer: CameraImporterFactory = Box::new(|ctx| Ok(Box::new(DualCamColorImporter::new(ctx.clone()))));
        let (frames, white) = (primary.viewfinder(), held_white(MANUAL_KELVIN));
        let backend = match frame_sums {
            Some(sink) => headless_camera_backend_with_frame_sums_or_skip(&config, frames, importer, white, sink),
            None => headless_camera_backend_with_white_or_skip(&config, frames, importer, white),
        }?;
        let mut backend = backend.with_secondary_camera_frames(secondary.viewfinder());
        if let Some(sink) = journal_sink {
            backend = backend.with_journal(sink);
        }
        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 30), DISPLAY_SIZE)
            .expect("display surface");
        let rear = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
        let front = Arc::new(passport_for("1", FRONT_SIZE, SensorOrientation::Degrees270));
        let primary_epoch = primary.producer().begin_stream(rear).epoch;
        let secondary_epoch = secondary.producer().begin_stream(front).epoch;
        Some(Self {
            backend,
            primary,
            secondary,
            primary_epoch,
            secondary_epoch,
            primary_returned: Arc::new(Returned::default()),
            secondary_returned: Arc::new(Returned::default()),
            frame_index: 0,
            sequence: 1,
            now_ns: GRAY_TS,
        })
    }

    /// Один период 30 к/с: кадр фронталки (с опережением фазы), кадр задней, тик рендера. Метка задней — ответ.
    pub fn tick_both_cameras(&mut self) -> i64 {
        self.tick_both_cameras_shaped(-FRONT_PHASE_LEAD_NS, viewfinder_rig::capture_hints())
    }

    /// Период обеих камер с заданным сдвигом метки кадра фронталки от метки задней (`front_minus_rear_ns`: меньше
    /// нуля — фронталка снята раньше, как обычно) и подсказками HAL фронталки. Кадр фронталки подаётся ДО кадра
    /// задней. Ответ — метка задней.
    pub fn tick_both_cameras_shaped(
        &mut self,
        front_minus_rear_ns: i64,
        front_hints: camera_contract::frame_passport::CaptureColorHints,
    ) -> i64 {
        self.now_ns += PERIOD_30_NS;
        let rear_ts = self.now_ns - 10_000_000;
        offer_dual_with_hints(
            &self.secondary,
            self.secondary_epoch,
            rear_ts + front_minus_rear_ns,
            self.sequence + FRONT_SEQUENCE_OFFSET,
            &self.secondary_returned,
            front_hints,
        );
        offer_dual(
            &self.primary,
            self.primary_epoch,
            rear_ts,
            self.sequence,
            &self.primary_returned,
        );
        self.sequence += 1;
        assert_presented_or_skipped(
            self.backend
                .render_with_video_steps(timing_at(self.frame_index, self.now_ns)),
        );
        // Показ картинок шага кодеру идёт после завершения шага: тик теста ждёт его, как раньше ждал сабмит.
        viewfinder_rig::flush_encoder_presents(&mut self.backend, self.now_ns);
        self.frame_index += 1;
        rear_ts
    }

    pub fn finish(mut self) {
        self.primary.producer().end_stream(self.primary_epoch);
        self.secondary.producer().end_stream(self.secondary_epoch);
        assert!(self.backend.detach().is_some());
        let primary = self.primary.counters();
        let secondary = self.secondary.counters();
        assert_eq!(primary.leaked_leases, 0, "primary={primary:?}");
        assert_eq!(secondary.leaked_leases, 0, "secondary={secondary:?}");
        assert_no_validation_errors(self.backend.context());
    }
}

/// Спецификация 30 к/с с `Dual-Cam` (или без).
pub fn spec_30(dual_cam: DualCamArm) -> VideoArmSpec {
    VideoArmSpec {
        dual_cam,
        ..arm_spec(
            ENCODER_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps30,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    }
}

pub fn rear_plus_front() -> DualCamArm {
    DualCamArm::RearPlusFront(DualCamRenderConfig {
        // Спецификация включает режим сама: флаг здесь не обязан стоять (взвод выставляет его).
        enabled: false,
        pip: PipGeometry::default(),
        mirror_front_in_output: false,
    })
}

impl DualRig {
    /// Период, в котором подаётся только кадр задней (второй камеры нет или её поток кончился). Ответ — метка задней.
    pub fn tick_rear_only(&mut self) -> i64 {
        self.now_ns += PERIOD_30_NS;
        let rear_ts = self.now_ns - 10_000_000;
        offer_dual(
            &self.primary,
            self.primary_epoch,
            rear_ts,
            self.sequence,
            &self.primary_returned,
        );
        self.sequence += 1;
        assert_presented_or_skipped(
            self.backend
                .render_with_video_steps(timing_at(self.frame_index, self.now_ns)),
        );
        viewfinder_rig::flush_encoder_presents(&mut self.backend, self.now_ns);
        self.frame_index += 1;
        rear_ts
    }

    /// Период, когда поток задней ушёл (холодная смена объектива): только кадр фронталки. Ответ — его метка.
    pub fn tick_front_only(&mut self) -> i64 {
        self.now_ns += PERIOD_30_NS;
        let front_ts = self.now_ns - 10_000_000 - FRONT_PHASE_LEAD_NS;
        offer_dual(
            &self.secondary,
            self.secondary_epoch,
            front_ts,
            self.sequence + FRONT_SEQUENCE_OFFSET,
            &self.secondary_returned,
        );
        self.sequence += 1;
        assert_presented_or_skipped(
            self.backend
                .render_with_video_steps(timing_at(self.frame_index, self.now_ns)),
        );
        // Показ картинок шага кодеру идёт после завершения шага: тик теста ждёт его, как раньше ждал сабмит.
        viewfinder_rig::flush_encoder_presents(&mut self.backend, self.now_ns);
        self.frame_index += 1;
        front_ts
    }
}

impl DualRig {
    /// Период, в котором фронталка снимает на `FRONT_PHASE_LEAD_NS` ПОЗЖЕ задней: её кадр приходит после кадра
    /// задней этого периода (обрабатывается на следующем пробуждении). Ответ — метка задней.
    pub fn tick_front_lagging(&mut self, previous_front_ts: Option<i64>) -> (i64, i64) {
        self.now_ns += PERIOD_30_NS;
        let rear_ts = self.now_ns - 10_000_000;
        if let Some(front_ts) = previous_front_ts {
            offer_dual(
                &self.secondary,
                self.secondary_epoch,
                front_ts,
                self.sequence + FRONT_SEQUENCE_OFFSET,
                &self.secondary_returned,
            );
        }
        offer_dual(
            &self.primary,
            self.primary_epoch,
            rear_ts,
            self.sequence,
            &self.primary_returned,
        );
        self.sequence += 1;
        assert_presented_or_skipped(
            self.backend
                .render_with_video_steps(timing_at(self.frame_index, self.now_ns)),
        );
        // Показ картинок шага кодеру идёт после завершения шага: тик теста ждёт его, как раньше ждал сабмит.
        viewfinder_rig::flush_encoder_presents(&mut self.backend, self.now_ns);
        self.frame_index += 1;
        (rear_ts, rear_ts + FRONT_PHASE_LEAD_NS)
    }
}
