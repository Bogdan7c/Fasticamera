//! Координатор второго потока камеры `Dual-Cam` PiP внутри [`super::session::CameraSession`].
//!
//! Владеет жизненным циклом вторичного [`LeaseLedger`], кэшем параметров `IspParamsCache`,
//! импортёром `AHardwareBuffer`, ожиданиями acquire-fence и ленивой облегчённой цепочкой GPU
//! [`SecondaryIspChain`] без шумодава. Любой кадр второй камеры обрабатывается zero-copy в том
//! же командном буфере и освобождается по тем же правилам сабмита, что и основная камера.

pub mod compose;
mod secondary_isp;

use std::sync::Arc;

use ash::vk;
use camera_contract::frame_passport::StreamPassport;
use camera_contract::geometry::SensorOrientation;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::SubmissionSerial;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::swapchain::DisplayColorSpace;
use gpu_vulkan::sync::{GpuReleaseFence, WaitSemaphore, import_wait_fence};
use isp_model::color::chromaticity::Chromaticity;
use isp_model::color::dng::DngColorProfile;
use isp_model::color::white_point::{CctDuv, chromaticity_from_cct_duv};
use isp_model::exposure::ExposureGain;
use isp_model::lens_shading::LensShadingControl;
use isp_model::look::model::LookModelSettings;
use isp_model::output::OutputProfile;
use isp_model::params::IspParams;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{ViewfinderIspConfig, gamut_for_display};
use look_contract::{LookSettings, ToneBaseModel};
use raw_frame_stream::{RawFrameLease, ViewfinderFrames, ViewfinderPoll};

use self::compose::{PreparedLayer, ResolvedPipPair, project_pip_for_encoder, resolve_pip_layers};
use self::secondary_isp::SecondaryIspChain;
use super::isp_params::{IspParamsCache, ParamsOutcome};
use super::lease::{FrameChange, LeaseLedger};
use super::white_balance::HalWhiteTracker;
use super::{CameraFrameImporter, CameraPipelines, SharedImporterFactory};
use crate::config::ViewfinderToneConfig;
use crate::viewfinder::{DualCamRenderConfig, DualCamRenderDiagnostics};

const LOG_TARGET: &str = "fasticamera::render::dual_cam";

/// Порог гистерезиса AWB второй камеры по цветовой температуре (майреды) и оттенку (`Duv`):
/// порог меньше порога заметности (< 1 JND), чтобы покадровый шум `COLOR_CORRECTION_GAINS` HAL
/// не вызывал пересчёт матриц и перепекание двух `65³` `DualLut65` 3D-LUT на каждом 30 Гц кадре.
const SECONDARY_WHITE_MIRED_DEADBAND: f64 = 8.0;
const SECONDARY_WHITE_DUV_DEADBAND: f64 = 0.0025;

/// Стабилизирует белую точку второй камеры полосой нечувствительности по майредам и `Duv`.
fn stabilize_secondary_white(previous: Option<CctDuv>, observed: CctDuv) -> CctDuv {
    if let Some(prev) = previous
        && (observed.temperature.mired() - prev.temperature.mired()).abs() < SECONDARY_WHITE_MIRED_DEADBAND
        && (observed.duv.0 - prev.duv.0).abs() < SECONDARY_WHITE_DUV_DEADBAND
    {
        return prev;
    }
    observed
}

/// Слой, подготовленный из нового кадра второй камеры на этом тике рендера.
pub(super) struct PendingSecondaryFrame {
    lease: RawFrameLease,
    wait: WaitSemaphore,
    source: MosaicSource,
    params: IspParams,
    orientation: SensorOrientation,
    stream: StreamGeneration,
    sequence: u64,
    display_color_space: DisplayColorSpace,
}

/// Решение `prepare_tick` по второй камере на текущий тик vsync.
pub(super) enum PreparedSecondary {
    /// Режим выключен либо второго потока нет: ничего не импортируем и не держим.
    Inactive,
    /// Нового кадра нет (`NoNewFrame`): можно переиспользовать готовый `VideoOutputImage`.
    ReuseCached,
    /// Вторая камера остановилась: нужно сбросить её поток параметров и очистить кэш импортов на простое.
    StreamInactive,
    /// Поступил новый кадр второй камеры — нужно прогнать `SecondaryIspChain` в текущем сабмите.
    NewFrame(Box<PendingSecondaryFrame>),
}

impl PreparedSecondary {
    pub(super) fn has_new_frame(&self) -> bool {
        matches!(self, Self::NewFrame(_))
    }

    pub(super) fn wait_semaphore(&self) -> Option<&WaitSemaphore> {
        match self {
            Self::NewFrame(frame) => Some(&frame.wait),
            _ => None,
        }
    }
}

/// Проверяет, может ли GPU ещё читать `SecondaryIspChain` после `last_used`.
fn isp_chain_in_flight(last_used: Option<SubmissionSerial>, completed: SubmissionSerial) -> bool {
    last_used.is_some_and(|serial| serial > completed)
}

/// Очищает `last_used`, если соответствующий GPU-submit уже завершился.
fn clear_if_completed(last_used: &mut Option<SubmissionSerial>, completed: SubmissionSerial) {
    if !isp_chain_in_flight(*last_used, completed) {
        *last_used = None;
    }
}

/// Владелец вторичного потока и его GPU-состояния внутри `CameraSession`.
pub(in crate::vulkan_backend::camera) struct DualCamCoordinator {
    frames: Option<Arc<ViewfinderFrames>>,
    importer: Box<dyn CameraFrameImporter>,
    ledger: LeaseLedger<RawFrameLease>,
    waits_in_flight: Vec<(SubmissionSerial, WaitSemaphore)>,
    params: IspParamsCache,
    hal_white: HalWhiteTracker,
    applied_white: Option<CctDuv>,
    dng_profile: Option<DngColorProfile>,
    stream_passport: Option<Arc<StreamPassport>>,
    stream_generation: StreamGeneration,
    isp_chain: Option<SecondaryIspChain>,
    last_isp_chain_serial: Option<SubmissionSerial>,
    pending_deactivate: bool,
    isp_config: ViewfinderIspConfig,
    frame_slots: usize,
    config: DualCamRenderConfig,
    diagnostics: DualCamRenderDiagnostics,
    primary_inactive_since_ns: Option<i64>,
    context: GpuContext,
}

impl DualCamCoordinator {
    /// Создаёт координатор для сессии показа. Импортёр создаётся лёгким (0 GPU-аллокаций до первого кадра).
    #[expect(
        clippy::too_many_arguments,
        reason = "собирает координатор из уже существующих параметров сессии"
    )]
    pub(super) fn new(
        context: &GpuContext,
        frames: Option<Arc<ViewfinderFrames>>,
        make_importer: &SharedImporterFactory,
        isp_config: ViewfinderIspConfig,
        frame_slots: usize,
        tone: ViewfinderToneConfig,
        look_model: Arc<LookModelSettings>,
        look: Arc<LookSettings>,
        tone_base: ToneBaseModel,
        lens_shading: LensShadingControl,
        config: DualCamRenderConfig,
    ) -> Result<Self, Box<super::CameraImportError>> {
        let importer = make_importer.make(context).map_err(Box::new)?;
        let params = IspParamsCache::default()
            .with_tone(tone)
            .with_lens_shading(lens_shading)
            .with_look_model(look_model)
            .with_look(look)
            .with_tone_base_model(tone_base);
        Ok(Self {
            frames,
            importer,
            ledger: LeaseLedger::default(),
            waits_in_flight: Vec::new(),
            params,
            hal_white: HalWhiteTracker::default(),
            applied_white: None,
            dng_profile: None,
            stream_passport: None,
            stream_generation: StreamGeneration(0),
            isp_chain: None,
            last_isp_chain_serial: None,
            pending_deactivate: false,
            isp_config,
            frame_slots,
            config,
            diagnostics: DualCamRenderDiagnostics {
                enabled: config.enabled,
                ..DualCamRenderDiagnostics::default()
            },
            primary_inactive_since_ns: None,
            context: context.clone(),
        })
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    pub(super) fn config(&self) -> DualCamRenderConfig {
        self.config
    }

    pub(super) fn diagnostics(&self) -> DualCamRenderDiagnostics {
        self.diagnostics.clone()
    }

    /// Синхронизирует `DualCamRenderConfig` и параметры обработки (Look/ToneBase/LensShading).
    pub(super) fn sync_settings(
        &mut self,
        config: DualCamRenderConfig,
        look: &Arc<LookSettings>,
        tone_base: ToneBaseModel,
        lens_shading: LensShadingControl,
        all_gpu_idle: bool,
    ) {
        self.config = config;
        self.diagnostics.enabled = config.enabled;
        self.params.set_look(Arc::clone(look));
        self.params.set_tone_base(tone_base);
        self.params.set_lens_shading(lens_shading);
        if all_gpu_idle {
            self.last_isp_chain_serial = None;
        }
        if !config.enabled && self.isp_chain.is_some() {
            if all_gpu_idle
                && self.last_isp_chain_serial.is_none()
                && self.ledger.is_empty()
                && self.waits_in_flight.is_empty()
            {
                self.isp_chain = None;
                self.pending_deactivate = false;
            } else {
                self.pending_deactivate = true;
            }
        } else if config.enabled {
            self.pending_deactivate = false;
        }
    }

    /// Опрашивает `secondary_frames` и импортирует новый кадр (или переиспользует кэшированный).
    pub(super) fn prepare_tick(
        &mut self,
        serial: SubmissionSerial,
        display_color_space: DisplayColorSpace,
        output_profile: OutputProfile,
        fallback_white: Chromaticity,
        gpu_idle: bool,
    ) -> PreparedSecondary {
        if gpu_idle {
            self.last_isp_chain_serial = None;
        }
        if self.pending_deactivate
            && gpu_idle
            && self.last_isp_chain_serial.is_none()
            && self.ledger.is_empty()
            && self.waits_in_flight.is_empty()
        {
            self.isp_chain = None;
            self.pending_deactivate = false;
        }

        let Some(frames) = self.frames.as_ref() else {
            return PreparedSecondary::Inactive;
        };

        let update = frames.poll_for_vsync(std::time::Instant::now());
        if !self.config.enabled {
            if let ViewfinderPoll::NewFrame(lease) = update {
                lease.release_unused();
            } else if matches!(update, ViewfinderPoll::StreamInactive) {
                self.reset_stream_state();
            }
            if gpu_idle
                && self.last_isp_chain_serial.is_none()
                && self.ledger.is_empty()
                && self.waits_in_flight.is_empty()
                && self.importer.imports_alive() > 0
            {
                self.importer.release_all_imports_gpu_idle();
            }
            return PreparedSecondary::Inactive;
        }

        let lease = match update {
            ViewfinderPoll::NewFrame(lease) => lease,
            ViewfinderPoll::NoNewFrame => {
                if self
                    .isp_chain
                    .as_ref()
                    .is_some_and(|chain| chain.display_source().is_some())
                {
                    self.diagnostics.secondary_reused_ticks += 1;
                }
                return PreparedSecondary::ReuseCached;
            }
            ViewfinderPoll::StreamInactive => {
                self.reset_stream_state();
                if let Some(chain) = self.isp_chain.as_mut() {
                    chain.invalidate_stream();
                }
                return PreparedSecondary::StreamInactive;
            }
        };

        self.bind_stream_if_changed(lease.passport());
        let gamut = gamut_for_display(display_color_space);
        let white = self.resolve_white(lease.passport(), fallback_white);
        let decision = self.params.prepare_with_output_profile(
            lease.passport(),
            white,
            ExposureGain::UNITY,
            gamut,
            output_profile,
        );
        let (ParamsOutcome::Resolved | ParamsOutcome::Unchanged | ParamsOutcome::ReusedAfterFailure(_)) =
            decision.outcome
        else {
            self.diagnostics.secondary_frame_failures += 1;
            lease.release_unused();
            return PreparedSecondary::ReuseCached;
        };
        let Some(params) = self.params.current().cloned() else {
            self.diagnostics.secondary_frame_failures += 1;
            lease.release_unused();
            return PreparedSecondary::ReuseCached;
        };

        let need_new_chain = self
            .isp_chain
            .as_ref()
            .is_none_or(|chain| !chain.matches_passport(lease.passport(), self.frame_slots));
        if need_new_chain {
            if self.isp_chain.is_some() && (!gpu_idle || self.last_isp_chain_serial.is_some()) {
                // Дожидаемся завершения всех submit, читавших старую GPU-цепочку, перед её заменой.
                lease.release_unused();
                return PreparedSecondary::ReuseCached;
            }
            match SecondaryIspChain::new(&self.context, &self.isp_config, self.frame_slots, lease.passport()) {
                Ok(chain) => self.isp_chain = Some(chain),
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "не удалось создать SecondaryIspChain");
                    self.diagnostics.secondary_frame_failures += 1;
                    lease.release_unused();
                    return PreparedSecondary::ReuseCached;
                }
            }
        }

        let source = match self.importer.import_frame(&lease, serial) {
            Ok(source) => source,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "ошибка импорта кадра второй камеры");
                self.diagnostics.secondary_frame_failures += 1;
                lease.release_unused();
                return PreparedSecondary::ReuseCached;
            }
        };
        let wait = match lease
            .acquire_fence()
            .map_err(|error| error.to_string())
            .and_then(|fence| import_wait_fence(&self.context, fence).map_err(|e| e.to_string()))
        {
            Ok(wait) => wait,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "ошибка acquire-fence второй камеры");
                self.diagnostics.secondary_frame_failures += 1;
                lease.release_unused();
                return PreparedSecondary::ReuseCached;
            }
        };

        self.diagnostics.secondary_frames_imported += 1;
        let passport = lease.passport();
        PreparedSecondary::NewFrame(Box::new(PendingSecondaryFrame {
            orientation: passport.stream.sensor_orientation,
            sequence: passport.sequence.0,
            lease,
            wait,
            source,
            params,
            stream: self.stream_generation,
            display_color_space,
        }))
    }

    /// Записывает проход `SecondaryIspChain` внутри командного буфера показа (`acquire → ISP → release`).
    pub(super) fn record_secondary_isp(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        pending: &PendingSecondaryFrame,
    ) -> bool {
        let Some(chain) = self.isp_chain.as_mut() else {
            return false;
        };
        pending.source.record_acquire_for(
            &self.context,
            command_buffer,
            gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage::Compute,
        );
        let result = chain.record_frame(
            command_buffer,
            slot,
            &pending.source,
            &pending.params,
            pending.display_color_space,
            pending.orientation,
            pending.stream,
            pending.sequence,
        );
        pending.source.record_release_for(
            &self.context,
            command_buffer,
            gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage::Compute,
        );
        match result {
            Ok(baked_lut) => {
                self.diagnostics.secondary_frames_rendered += 1;
                if baked_lut {
                    self.diagnostics.secondary_lut_bakes += 1;
                }
                true
            }
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "ошибка SecondaryIspChain");
                self.diagnostics.secondary_frame_failures += 1;
                false
            }
        }
    }

    /// Готовый исходник второй камеры для экранного компоновщика (`PipCompositor`).
    pub(super) fn secondary_display_source(
        &self,
    ) -> Option<(
        gpu_vulkan::storage_image::SampledImageView,
        gpu_vulkan::source_window::SourceWindow,
    )> {
        if !self.config.enabled {
            return None;
        }
        self.isp_chain.as_ref()?.display_source()
    }

    /// Готовит пару слоёв и карточку PiP для показа на экране (`None` если вторичный кадр ещё не готов).
    #[allow(dead_code)]
    pub(super) fn resolve_display_pip(
        &self,
        pipelines: &CameraPipelines,
        destination: gpu_vulkan::compositor::LogicalRect,
        primary_blur_px: f32,
        prefer_held_primary: bool,
    ) -> Option<(ResolvedPipPair, PipCardStyle)> {
        if !self.config.enabled {
            return None;
        }
        let (sec_img, sec_win) = self.isp_chain.as_ref()?.display_source()?;
        let (pri_img, pri_win) = pipelines.primary_display_source(prefer_held_primary)?;
        let pip_card = compose::project_pip_for_display(destination, &self.config.pip);
        let pair = resolve_pip_layers(
            PreparedLayer {
                image: pri_img,
                window: pri_win,
                blur_radius_px: primary_blur_px,
            },
            PreparedLayer {
                image: sec_img,
                window: sec_win,
                blur_radius_px: 0.0,
            },
            self.config.pip.window_source,
            destination,
            pip_card.rect,
        );
        Some((pair, pip_card))
    }

    /// Готовит пару слоёв `(base, pip)` и карточку для записи одного файла видеокодера.
    pub(super) fn resolve_encoder_pip(
        &self,
        pipelines: &CameraPipelines,
        encoder_extent: vk::Extent2D,
        primary_initial_orientation: SensorOrientation,
        primary_blur_px: f32,
    ) -> Option<(PipLayerSource, PipLayerSource, PipCardStyle)> {
        if !self.config.enabled {
            return None;
        }
        let (sec_img, sec_win) = self
            .isp_chain
            .as_ref()?
            .encoder_source(primary_initial_orientation, self.config.mirror_front_in_output)?;
        let (pri_img, pri_win) = pipelines.live_video_source()?;
        let pip_card = project_pip_for_encoder(encoder_extent, primary_initial_orientation, &self.config.pip);
        let base_rect = gpu_vulkan::compositor::LogicalRect {
            x: 0,
            y: 0,
            width: encoder_extent.width,
            height: encoder_extent.height,
        };
        let pair = resolve_pip_layers(
            PreparedLayer {
                image: pri_img,
                window: pri_win,
                blur_radius_px: primary_blur_px,
            },
            PreparedLayer {
                image: sec_img,
                window: sec_win,
                blur_radius_px: 0.0,
            },
            self.config.pip.window_source,
            base_rect,
            pip_card.rect,
        );
        Some((pair.base, pair.pip, pip_card))
    }

    pub(super) fn note_display_pip_composed(&mut self) {
        self.diagnostics.pip_frames_composed_display += 1;
    }

    pub(super) fn note_encoder_pip_composed(&mut self) {
        self.diagnostics.pip_frames_composed_encoder += 1;
    }

    /// Возвращает плавный радиус размытия `0..=10 px` (рампа `120 мс`) для удержанной основной
    /// камеры на время её холодного переоткрытия (`0.6× ↔ 1×`), пока фронталка в `Dual-Cam` жива.
    pub(super) fn primary_display_blur_px(&mut self, inactive_or_held: bool, now_mono_ns: i64) -> f32 {
        if !inactive_or_held || !self.config.enabled {
            self.primary_inactive_since_ns = None;
            return 0.0;
        }
        let since = *self.primary_inactive_since_ns.get_or_insert(now_mono_ns);
        let elapsed = now_mono_ns.saturating_sub(since).max(0) as f32;
        let t = (elapsed / 120_000_000.0).clamp(0.0, 1.0);
        let smooth = t * t * (3.0 - 2.0 * t);
        smooth * 10.0
    }

    pub(super) fn has_retiring_leases(&self) -> bool {
        self.ledger.needs_release_fence(FrameChange::Keep)
    }

    pub(super) fn collect_slot(&mut self, slot: usize) {
        if let Some(chain) = self.isp_chain.as_mut() {
            chain.collect_slot(slot);
            if let Some(us) = chain.last_gpu_us() {
                self.diagnostics.secondary_isp_gpu_us_last = Some(us);
            }
        }
    }

    pub(super) fn retire_completed(&mut self, completed: SubmissionSerial) {
        self.importer.retire_completed(completed);
        self.waits_in_flight.retain(|(serial, _)| *serial > completed);
        self.diagnostics.secondary_leases_released_by_completion +=
            self.ledger.release_retiring_completed(completed) as u64;
        clear_if_completed(&mut self.last_isp_chain_serial, completed);
        if self.pending_deactivate
            && self.last_isp_chain_serial.is_none()
            && self.ledger.is_empty()
            && self.waits_in_flight.is_empty()
        {
            self.isp_chain = None;
            self.pending_deactivate = false;
        }
        if !self.config.enabled
            && self.last_isp_chain_serial.is_none()
            && self.ledger.is_empty()
            && self.waits_in_flight.is_empty()
            && self.importer.imports_alive() > 0
        {
            // При непрерывном основном превью GPU может не уходить в полный idle, но вторичный импорт
            // уже полностью завершил все свои submit и может быть безопасно освобождён.
            self.importer.release_all_imports_gpu_idle();
        }
    }

    pub(super) fn needs_release_fence(&self, prepared: &PreparedSecondary) -> bool {
        let change = match prepared {
            PreparedSecondary::NewFrame(_) => FrameChange::Consume,
            _ => FrameChange::Keep,
        };
        self.ledger.needs_release_fence(change)
    }

    pub(super) fn release_retiring_after_fence(&mut self, fence: GpuReleaseFence) {
        let _ = self.ledger.release_retiring_after_fence(fence);
    }

    pub(super) fn on_submit_succeeded(&mut self, prepared: PreparedSecondary, serial: SubmissionSerial) {
        if self.isp_chain.is_some() && (matches!(prepared, PreparedSecondary::NewFrame(_)) || self.config.enabled) {
            // Любой submit при активной цепочке (включая ReuseCached/HoldLastFrame) мог привязать её VkImageView.
            self.last_isp_chain_serial = Some(serial);
        }
        if let PreparedSecondary::NewFrame(frame) = prepared {
            self.waits_in_flight.push((serial, frame.wait));
            self.ledger
                .commit_submitted(FrameChange::Consume, Some(frame.lease), serial);
        }
    }

    pub(super) fn on_submit_not_submitted(&mut self, slot: usize, prepared: PreparedSecondary) {
        if let Some(chain) = self.isp_chain.as_mut() {
            chain.note_frame_not_submitted(slot);
        }
        if let PreparedSecondary::NewFrame(frame) = prepared {
            frame.lease.release_unused();
            drop(frame.wait);
        }
    }

    pub(super) fn release_unused_before_submit(&mut self, prepared: PreparedSecondary) {
        if let PreparedSecondary::NewFrame(frame) = prepared {
            frame.lease.release_unused();
            drop(frame.wait);
        }
    }

    pub(super) fn shutdown(mut self, gpu_idle: bool) -> DualCamRenderDiagnostics {
        if gpu_idle {
            let released = self.ledger.release_all_after_gpu_idle();
            self.diagnostics.secondary_leases_released_after_idle += released as u64;
            self.importer.release_all_imports_gpu_idle();
            self.waits_in_flight.clear();
            self.isp_chain = None;
            self.diagnostics
        } else {
            let leaked = self.ledger.leak_all();
            self.diagnostics.secondary_leases_leaked_on_teardown += leaked as u64;
            let diag = self.diagnostics.clone();
            let Self {
                importer,
                waits_in_flight,
                isp_chain,
                ..
            } = self;
            std::mem::forget(importer);
            std::mem::forget(waits_in_flight);
            std::mem::forget(isp_chain);
            diag
        }
    }

    fn reset_stream_state(&mut self) {
        self.stream_passport = None;
        self.dng_profile = None;
        self.hal_white.reset();
        self.applied_white = None;
        self.params.forget_stream();
    }

    fn bind_stream_if_changed(&mut self, passport: &camera_contract::frame_passport::RawFramePassport) {
        if self
            .stream_passport
            .as_ref()
            .is_some_and(|prev| Arc::ptr_eq(prev, &passport.stream))
        {
            return;
        }
        self.stream_passport = Some(Arc::clone(&passport.stream));
        self.stream_generation = StreamGeneration(self.stream_generation.0.wrapping_add(1));
        self.hal_white.reset();
        self.applied_white = None;
        self.dng_profile = DngColorProfile::from_calibration_sets(&passport.stream.color_calibration).ok();
    }

    fn resolve_white(
        &mut self,
        passport: &camera_contract::frame_passport::RawFramePassport,
        fallback_white: Chromaticity,
    ) -> Chromaticity {
        if let (Some(details), Some(profile)) = (passport.capture.details(), self.dng_profile.as_ref())
            && let Some(cct) = self.hal_white.observe(&details.color, profile)
        {
            let stable = stabilize_secondary_white(self.applied_white, cct);
            self.applied_white = Some(stable);
            if let Ok(chroma) = chromaticity_from_cct_duv(stable) {
                return chroma;
            }
        }
        fallback_white
    }
}

#[cfg(test)]
mod tests {
    use isp_model::color::temperature::Kelvin;
    use isp_model::color::white_point::Duv;

    use super::*;

    fn cct(kelvin: f64, duv: f64) -> CctDuv {
        CctDuv {
            temperature: Kelvin(kelvin),
            duv: Duv(duv),
        }
    }

    #[test]
    fn first_observation_is_accepted_verbatim() {
        let obs = cct(4321.5, 0.0012);
        let applied = stabilize_secondary_white(None, obs);
        assert_eq!(applied, obs);
    }

    #[test]
    fn sub_deadband_jitter_keeps_exact_previous_white() {
        // 5000 K = 200 mired; +4 mired -> ~4902 K (< 8 mired), d_duv = 0.0015 (< 0.0025).
        let prev = cct(5000.0, 0.0010);
        let jitter = cct(4902.0, 0.0024);
        assert!((jitter.temperature.mired() - prev.temperature.mired()).abs() < SECONDARY_WHITE_MIRED_DEADBAND);
        assert!((jitter.duv.0 - prev.duv.0).abs() < SECONDARY_WHITE_DUV_DEADBAND);

        let stable = stabilize_secondary_white(Some(prev), jitter);
        assert_eq!(stable, prev);
    }

    #[test]
    fn real_cct_or_tint_shift_updates_applied_white() {
        let prev = cct(5000.0, 0.0);
        // 4700 K = 212.77 mired -> Δ = 12.77 mired (>= 8).
        let shifted_cct = cct(4700.0, 0.0);
        assert_eq!(stabilize_secondary_white(Some(prev), shifted_cct), shifted_cct);

        // Δduv = 0.003 (>= 0.0025).
        let shifted_duv = cct(5000.0, 0.003);
        assert_eq!(stabilize_secondary_white(Some(prev), shifted_duv), shifted_duv);
    }

    #[test]
    fn isp_chain_in_flight_tracks_partial_and_full_completions() {
        assert!(!isp_chain_in_flight(None, SubmissionSerial(0)));
        assert!(!isp_chain_in_flight(None, SubmissionSerial(10)));

        let last_used = Some(SubmissionSerial(5));
        assert!(isp_chain_in_flight(last_used, SubmissionSerial(4)));
        assert!(!isp_chain_in_flight(last_used, SubmissionSerial(5)));
        assert!(!isp_chain_in_flight(last_used, SubmissionSerial(6)));
    }

    #[test]
    fn clear_if_completed_preserves_inflight_serial_until_retired() {
        let mut last_used = Some(SubmissionSerial(7));

        clear_if_completed(&mut last_used, SubmissionSerial(6));
        assert_eq!(last_used, Some(SubmissionSerial(7)));

        clear_if_completed(&mut last_used, SubmissionSerial(7));
        assert_eq!(last_used, None);

        let mut already_none = None;
        clear_if_completed(&mut already_none, SubmissionSerial(8));
        assert_eq!(already_none, None);
    }
}
