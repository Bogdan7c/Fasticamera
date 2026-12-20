//! Общий стенд тестов видеопути поверх настоящего `VulkanDisplayBackend` (RADV): бэкенд с присоединённой surface, поток
//! камеры и гироскоп с нулевыми отсчётами (`Bench`). Используют `vulkan_video_live_orientation` и
//! `vulkan_video_stabilization_mode`; сам включающий тест объявляет соседние стенды (`denoise_rig`, `lens_flip_rig`...).

#![allow(
    dead_code,
    clippy::expect_used,
    clippy::panic,
    reason = "общий стенд интеграционных тестов видеопути: падение сигнализирует о провале"
)]

use std::sync::Arc;

use camera_contract::geometry::{PixelSize, SensorOrientation};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig, StreamEpoch};
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{
    EncoderAttachRequest, RecordBoundary, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoPathPhase,
    VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome, VideoProbeSinkDiagnostics,
    VideoStabilizationAttachConfig,
};
use render_loop::vulkan_backend::VulkanDisplayBackend;
use video_contract::{HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, VideoFps};
use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode, VideoOrientationHint};

use crate::denoise_rig;
use crate::lens_flip_rig::{
    BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, offer_with_noise, passport_for, render_config, timing_at,
};
use crate::support::{Journal, fake_surface};
use crate::video_path_rig::{
    RenderWithVideoSteps as _, START_AT_ANY_FRAME, arm_spec, disarm_and_settle, settle_attach,
};
use crate::viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use crate::vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

/// Глубина окна look-ahead стенда (кадров): хвост стопа дописывают следующие кадры камеры.
pub const LOOK_AHEAD: usize = 3;

/// Сколько раз «дождаться простоя GPU и подать кадр» в [`Bench::drive_and_settle`]: с запасом сверх глубины цепочки
/// отложенного освобождения (слоты шагов, кольцо кадров в полёте).
const SETTLE_ROUNDS: usize = 4;
/// Шаг кадров стенда (60 к/с).
pub const FRAME_STEP_NS: i64 = 16_666_667;

/// Спецификация взвода со стабилизацией и ориентацией «верха» `orientation`.
pub fn stabilized_spec(orientation: VideoOrientationHint) -> VideoArmSpec {
    stabilized_spec_with(SpecOptions::standard(orientation))
}

/// Что задать в спецификации взвода со стабилизацией (по умолчанию [`SpecOptions::standard`] — прежний стенд).
#[derive(Debug, Clone, Copy)]
pub struct SpecOptions {
    /// Режим стабилизации.
    pub mode: StabilizationMode,
    /// Глубина look-ahead спецификации (кадров).
    pub look_ahead_frames: usize,
    /// Поведение горизонта (`Horizon` без него не выравнивает).
    pub horizon_behavior: HorizonBehavior,
    /// Ориентация «верха» файла.
    pub orientation: VideoOrientationHint,
    /// Чувствительность сглаживания.
    pub sensitivity: StabilizationSensitivity,
    /// Реакция на быструю панораму.
    pub pan_response: PanResponseCurve,
}

impl SpecOptions {
    /// Прежняя спецификация стенда: `Standard`, глубина [`LOOK_AHEAD`], горизонт выключен.
    pub fn standard(orientation: VideoOrientationHint) -> Self {
        Self {
            mode: StabilizationMode::Standard,
            look_ahead_frames: LOOK_AHEAD,
            horizon_behavior: HorizonBehavior::Disabled,
            orientation,
            sensitivity: StabilizationSensitivity::default(),
            pan_response: PanResponseCurve::default(),
        }
    }
}

/// Спецификация взвода со стабилизацией по `options`.
pub fn stabilized_spec_with(options: SpecOptions) -> VideoArmSpec {
    VideoArmSpec {
        stab_margin_cells: StabilizationMarginCells { width: 4, height: 2 },
        stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
            mode: options.mode,
            look_ahead_frames: options.look_ahead_frames,
            horizon_behavior: options.horizon_behavior,
            ois_mode: OisCompensationMode::PureGyro,
            horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
            orientation_hint: options.orientation,
            sensitivity: options.sensitivity,
            pan_response: options.pan_response,
            ..Default::default()
        }),
        ..arm_spec(
            ENCODER_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    }
}

/// Что собрать в стенде [`Bench`]: сенсор, журнал, глубина look-ahead потока и источник движения.
pub struct BenchSetup {
    /// Размер сенсора (буфера) камеры стенда.
    pub sensor_size: PixelSize,
    /// Приёмник журнала «чёрного ящика»; `None` — журнала нет.
    pub journal: Option<frame_journal::JournalSink>,
    /// Глубина очереди look-ahead потока кадров (кадров): не меньше глубины стабилизатора.
    pub look_ahead_frames: usize,
    /// Источник движения (гироскоп 400 Гц и, по сценарию, гравитация).
    pub motion: Arc<denoise_rig::FakeMotionSource>,
}

impl BenchSetup {
    /// Прежний стенд: без журнала, нулевой гироскоп, глубина [`LOOK_AHEAD`].
    pub fn with_sensor(sensor_size: PixelSize) -> Self {
        Self {
            sensor_size,
            journal: None,
            look_ahead_frames: LOOK_AHEAD,
            motion: denoise_rig::FakeMotionSource::new(true),
        }
    }
}

/// Стенд: настоящий бэкенд с присоединённой surface, поток камеры и источник гироскопа с нулевыми отсчётами.
pub struct Bench {
    pub backend: VulkanDisplayBackend,
    pub stream: RawFrameStream,
    pub epoch: StreamEpoch,
    pub returned: Arc<Returned>,
    pub journal: Arc<Journal>,
    pub motion: Arc<denoise_rig::FakeMotionSource>,
    pub frame_index: u64,
    pub sequence: i64,
    pub now_ns: i64,
}

impl Bench {
    pub fn start() -> Option<Self> {
        Self::start_with_sensor(BACK_SIZE)
    }

    /// Стенд с сенсором заданного размера (для проверок области обработки нужен сенсор, где поле режима не упирается
    /// в границы кадра).
    pub fn start_with_sensor(sensor_size: PixelSize) -> Option<Self> {
        Self::start_with(BenchSetup::with_sensor(sensor_size))
    }

    /// Стенд по полному описанию: сенсор, приёмник журнала, глубина look-ahead потока и источник движения (со
    /// сценарием или нулевой).
    pub fn start_with(setup: BenchSetup) -> Option<Self> {
        Self::start_with_importer(
            setup,
            Box::new(|context| Ok(Box::new(BullseyeImporter::new(context.clone())))),
        )
    }

    /// Стенд с готовыми картинками камер размеров `sizes`: импорт кадра не ждёт GPU (для тестов с занятым GPU).
    pub fn start_with_prebuilt_images(setup: BenchSetup, sizes: Vec<PixelSize>) -> Option<Self> {
        Self::start_with_importer(
            setup,
            Box::new(move |context| {
                Ok(Box::new(BullseyeImporter::with_prebuilt_images(
                    context.clone(),
                    &sizes,
                )?))
            }),
        )
    }

    fn start_with_importer(
        setup: BenchSetup,
        importer: render_loop::vulkan_backend::CameraImporterFactory,
    ) -> Option<Self> {
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            video_look_ahead_frames: u32::try_from(setup.look_ahead_frames).expect("глубина look-ahead"),
            ..RawFrameStreamConfig::default()
        });
        let motion = setup.motion;
        let mut backend = headless_camera_backend_with_white_or_skip(
            &render_config(),
            stream.viewfinder(),
            importer,
            held_white(MANUAL_KELVIN),
        )?;
        if let Some(sink) = setup.journal {
            // Приёмник журнала подключается ДО присоединения surface (пока статистику не забрала сессия показа).
            backend = backend.with_journal(sink);
        }
        backend = backend.with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));
        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
            .expect("surface");
        let passport = Arc::new(passport_for("2", setup.sensor_size, SensorOrientation::Degrees90));
        let epoch = stream.producer().begin_stream(passport).epoch;
        Some(Self {
            backend,
            stream,
            epoch,
            returned: Arc::new(Returned::default()),
            journal,
            motion,
            frame_index: 0,
            sequence: 1,
            now_ns: GRAY_TS,
        })
    }

    /// Подаёт `count` кадров камеры и рисует по тику на кадр.
    pub fn drive(&mut self, count: usize) {
        for _ in 0..count {
            self.now_ns += FRAME_STEP_NS;
            self.motion.push_zero_gyro_up_to(self.now_ns);
            offer_with_noise(&self.stream, self.epoch, self.now_ns, self.sequence, &self.returned);
            self.sequence += 1;
            assert_presented_or_skipped(
                self.backend
                    .render_with_video_steps(timing_at(self.frame_index, self.now_ns)),
            );
            self.frame_index += 1;
        }
    }

    /// Подаёт `count` кадров и доводит отложенное освобождение объектов до установившегося числа.
    ///
    /// Объект старой цепочки или картинки отпускается на ближайшем кадре ПОСЛЕ того, как наблюдено завершение работы
    /// GPU над ним. Кадры идут подряд, и успел ли GPU закончить предыдущий к началу следующего, зависит от скорости
    /// GPU: снимок живых объектов сразу после `drive` ловил то отпущенное, то ещё нет (на занятой машине число
    /// плавало на один образ). Поэтому после кадров: дождаться простоя GPU и подать один кадр (он наблюдает завершение
    /// ВСЕГО прежнего и отпускает всё, что положено); раз за разом, пока не кончатся отпускаемые за кадр объекты
    /// (`SETTLE_ROUNDS` кругов с запасом). Число объектов после этого определяется числом кадров, а не скоростью GPU.
    pub fn drive_and_settle(&mut self, count: usize) {
        self.drive(count);
        for _ in 0..SETTLE_ROUNDS {
            self.backend.context().wait_idle().expect("GPU простаивает");
            self.drive(1);
        }
        self.backend.context().wait_idle().expect("GPU простаивает");
    }

    pub fn probe(&mut self) -> VideoProbeSinkDiagnostics {
        self.backend
            .diagnostics()
            .viewfinder
            .expect("диагностика видоискателя")
            .video_probe
    }

    pub fn command(&mut self, command: VideoProbeCommand) -> VideoProbeCommandOutcome {
        self.backend.apply_video_probe_command(command)
    }

    /// Подключение кодера со своей ориентацией файла (стенд `attach_encoder_command` берёт её из спецификации).
    pub fn attach_with_file_orientation(
        &mut self,
        spec: &VideoArmSpec,
        file_orientation: VideoOrientationHint,
    ) -> VideoProbeCommandOutcome {
        let surface = fake_surface(&self.journal, 11);
        let answer = self.command(VideoProbeCommand::AttachEncoder(EncoderAttachRequest {
            surface,
            expected: spec.encoder_format(),
            starts_at: START_AT_ANY_FRAME,
            file_orientation,
        }));
        // Цель строится на служебном потоке: стенд доводит подключение до итога пробуждениями потока.
        settle_attach(&mut self.backend, answer)
    }

    /// Штатный стоп: граница на последнем снятом кадре, хвост look-ahead дописывают следующие кадры камеры.
    pub fn stop_normally(&mut self) {
        let ends_at = RecordBoundary::from_nanos(self.now_ns);
        assert_eq!(
            self.command(VideoProbeCommand::DetachEncoder { ends_at }),
            VideoProbeCommandOutcome::Applied
        );
        // Хвост дописывают следующие кадры камеры; закрытие кодера доводят пробуждения потока (не больше 20 кадров).
        for _ in 0..20 {
            if self.probe().phase == VideoPathPhase::Armed {
                break;
            }
            self.drive(1);
        }
        assert_eq!(
            self.probe().phase,
            VideoPathPhase::Armed,
            "стоп завершён: кодер отключён, превью живёт"
        );
    }

    pub fn finish(mut self) {
        disarm_and_settle(&mut self.backend);
        self.stream.producer().end_stream(self.epoch);
        assert!(self.backend.detach().is_some());
        assert_no_validation_errors(self.backend.context());
    }
}
