//! Старты стенда с приёмником журнала «чёрного ящика» и размерами ([`SwitchGeometry`]), а также кадры без чтения
//! картинки, холостые тики и снятие взвода с диагностикой (сессия flight-recorder 04): всё, что нужно сценам журнала.
//! Дочерний модуль стенда: достаёт до его приватных полей и помощников.

use std::collections::HashMap;
use std::sync::Arc;

use camera_contract::geometry::SensorOrientation;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend as _;
use render_loop::viewfinder::{VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode};
use video_contract::VideoFps;
use video_stabilization::VideoOrientationHint;

use super::metering::automatic_exposure_links;
use super::{ReadBack, SceneImporter, SceneNoise, ScenePattern, Stabilization, SwitchBench, SwitchGeometry};
use crate::denoise_rig;
use crate::lens_flip_rig::{DISPLAY_SIZE, passport_for, render_config, timing_at};
use crate::live_orientation_rig::{Bench, FRAME_STEP_NS, stabilized_spec};
use crate::support::{Journal, fake_surface};
use crate::video_path_rig::{RenderWithVideoSteps as _, arm, arm_spec};
use crate::viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use crate::vulkan_support::{headless_camera_backend_with_white_or_skip, held_white};

impl SwitchBench {
    /// Полный вариант с приёмником журнала «чёрного ящика» (подключается ДО присоединения surface).
    pub fn start_scene_journaled(
        noise: SceneNoise,
        pattern: ScenePattern,
        last_frame_with_patch: Option<i64>,
        stabilization: Stabilization,
        auto_exposure: Option<render_loop::config::AutoExposureConfig>,
        journal_sink: frame_journal::JournalSink,
    ) -> Option<Self> {
        Self::start_scene_sized(
            SwitchGeometry::DEFAULT,
            noise,
            pattern,
            last_frame_with_patch,
            stabilization,
            auto_exposure,
            journal_sink,
        )
    }

    /// Самый полный вариант: ещё и размеры сенсора и файла стенда.
    pub fn start_scene_sized(
        geometry: SwitchGeometry,
        noise: SceneNoise,
        pattern: ScenePattern,
        last_frame_with_patch: Option<i64>,
        stabilization: Stabilization,
        auto_exposure: Option<render_loop::config::AutoExposureConfig>,
        journal_sink: frame_journal::JournalSink,
    ) -> Option<Self> {
        let mut config = render_config();
        if let Some(auto_exposure) = auto_exposure {
            config.viewfinder.auto_exposure = auto_exposure;
        }
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            video_look_ahead_frames: crate::live_orientation_rig::LOOK_AHEAD as u32,
            ..RawFrameStreamConfig::default()
        });
        let motion = denoise_rig::FakeMotionSource::new(true);
        let mut backend = headless_camera_backend_with_white_or_skip(
            &config,
            stream.viewfinder(),
            Box::new(move |context| {
                Ok(Box::new(SceneImporter {
                    context: context.clone(),
                    sensor: geometry.sensor,
                    noise,
                    pattern,
                    last_frame_with_patch,
                    entries: HashMap::new(),
                    counters: ImportCacheCounters::default(),
                }))
            }),
            held_white(MANUAL_KELVIN),
        )?;
        if auto_exposure.is_some() {
            backend = backend.with_auto_exposure(automatic_exposure_links());
        }
        backend = backend.with_journal(journal_sink);
        backend = backend.with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));
        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
            .expect("surface");
        let passport = Arc::new(passport_for("2", geometry.sensor, SensorOrientation::Degrees90));
        let epoch = stream.producer().begin_stream(passport).epoch;
        let mut bench = Bench {
            backend,
            stream,
            epoch,
            returned: Arc::new(Returned::default()),
            journal,
            motion,
            frame_index: 0,
            sequence: 1,
            now_ns: GRAY_TS,
        };
        let spec = match stabilization {
            Stabilization::Off => arm_spec(
                geometry.file,
                VideoProbeColorMode::Sdr8,
                VideoFps::Fps60,
                VideoProbeChainMode::UnifiedVideoIsp,
            ),
            Stabilization::StandardWithStillGyro => VideoArmSpec {
                target_extent: geometry.file,
                ..stabilized_spec(VideoOrientationHint::Landscape0)
            },
        };
        arm(&mut bench.backend, spec);
        Some(Self { bench })
    }

    /// Кадр камеры и тик рендера БЕЗ чтения картинки назад (4K: читать каждый кадр — сотни мегабайт). Кадр попадает в
    /// цепочку так же, как у [`Self::frame`].
    pub fn frame_without_picture(&mut self) {
        let _no_picture_requested = self.try_frame_reading(ReadBack::Skip);
    }

    /// Кадр без чтения картинки, после которого стенд ждёт, пока видеокарта закончит всё отправленное.
    ///
    /// На телефоне в 1080p60 видеокарта успевает шаг видео (~10 мс) раньше следующего кадра камеры (16,7 мс), поэтому
    /// вердикт подгонки совмещения кадра N уже собран, когда готовится кадр N+1, и шумодав берёт опору от него (в 4K60
    /// шаг бывает длиннее периода, и вердикт там опаздывает — этот случай стенд не воспроизводит). Стенд подаёт
    /// кадры без пауз на виртуальных часах, а вердикт забирается неблокирующим опросом fence: под нагрузкой ПК он не
    /// успевал, цепочка опор рвалась не так, как на телефоне, и исход теста зависел от нагрузки (`sim-04`). Ожидание
    /// после кадра возвращает стенду порядок телефона: вердикт всегда собран ровно через один кадр.
    pub fn frame_without_picture_gpu_settled(&mut self) {
        self.frame_without_picture();
        self.bench.backend.context().wait_idle().expect("GPU простаивает");
    }

    /// `count` тиков рендера без новых кадров камеры (поток закрыт или молчит).
    pub fn idle_ticks(&mut self, count: usize) {
        let bench = &mut self.bench;
        for _ in 0..count {
            bench.now_ns += FRAME_STEP_NS;
            bench.motion.push_zero_gyro_up_to(bench.now_ns);
            crate::vulkan_support::assert_presented_or_skipped(
                bench
                    .backend
                    .render_with_video_steps(timing_at(bench.frame_index, bench.now_ns)),
            );
            bench.frame_index += 1;
        }
    }

    /// Снятие взвода (собраны все слоты), затем диагностика видоискателя ПОСЛЕ сбора: счётчики шумодава и параметров
    /// включают всё, что успело собраться, и сверяются с журналом.
    pub fn finish_reporting(mut self) -> render_loop::viewfinder::ViewfinderDiagnostics {
        crate::video_path_rig::disarm_and_settle(&mut self.bench.backend);
        let diagnostics = self.bench.backend.diagnostics().viewfinder.expect("vf");
        self.bench.stream.producer().end_stream(self.bench.epoch);
        assert!(self.bench.backend.detach().is_some());
        diagnostics
    }
}
