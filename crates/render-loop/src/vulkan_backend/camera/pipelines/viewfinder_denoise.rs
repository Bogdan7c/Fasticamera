//! Владелец продуктового GPU-шумодава живого видоискателя (`FusedDenoiser` + `MotionBridge`, сессия `09`).
//!
//! Обеспечивает:
//! * Ленивое создание `FusedDenoiser` с профилем [`FusedPipelineProfile::ViewfinderRaw`] (20 пайплайнов)
//!   под ёмкость превью (`plan.capacity_cells * 2` для `ScreenSize`, `valid_area` для `FullSensor`).
//! * Безопасный вывод объектов GPU из обращения через слотовый учёт (`retiring` + `slots_in_use`), чтобы
//!   `FusedDenoiser` никогда не уничтожался, пока ранний слот кольца кадров ещё на GPU (`VUID-vkDestroyPipeline-00765`).
//! * Ноль байт памяти шумодава и пирамид при `Off`, ноль байт пирамид при `GyroOnly` (`DN104`).
//! * Явные причины сброса временной памяти (`LensChanged`, `ModeChanged`, `StreamRestarted`,
//!   `ReturnedFromBackground`, `SurfaceLost`, `Reenabled`) и сохранение истории при смене выдержки,
//!   вида и переключении `Bilateral5x5 ↔ ChromaOnlyHalfRes` (`DN105`).

use std::sync::Arc;
use std::time::Instant;

use ash::vk;
use camera_contract::{
    frame_passport::{FrameCaptureMeta, FrameSequence, RawFramePassport},
    geometry::PixelRect,
    ids::CameraId,
};
use camera_motion::{DeviceMotionProfile, NoMotionReason, StreamEpoch, StreamKey};
use denoise_model::{
    ActiveDenoiseLayers, AlignmentReference, DenoisePresetBank, DenoiseStrength, FrameAlignment, FrameExposure,
    FusedSpatialMode, MemoryResetCause, NoiseThresholds, RestartReason, ViewfinderPolicyDecision,
    ViewfinderPolicyState, VramRetention,
};
use denoise_vulkan::{
    FusedCreateError, FusedDenoiser, FusedDenoiserConfig, FusedOutcome, FusedPipelineProfile, FusedRawConfig,
    FusedRawFrame, GridChangePolicy, TemporalFrameFacts,
};
use gpu_vulkan::context::GpuContext;
use isp_model::{exposure::LuminanceWeights, statistics::AwbStatistics};
use isp_vulkan::{
    normalized_plane::CleanedMosaic,
    quality::{QualityError, StreamGeneration},
    viewfinder::{
        FrontPassAwbMode, FrontPassSlotReport, IspStage, PreviewGridPlan, ViewfinderError, ViewfinderFrontPassConfig,
    },
};
use noise_model::{DeviceNoiseTable, FrameNoiseFacts, NoModelReason, NoiseModelSource, ProfilePlausibility};
use shell_contract::motion::MotionSource;

use super::front_levels::{FrontLevelsRoute, LevelsHook};
use super::{
    NewIspFrame,
    motion_bridge::{InlineAlignPlan, MotionBridge, PreparedMotion},
    viewfinder_denoise_policy::ViewfinderDenoisePolicyController,
};
use crate::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode, ViewfinderDenoisePolicy};
use crate::vulkan_backend::camera::{denoise_runtime::ViewfinderDenoiseRuntime, viewfinder_stats::DenoiseStats};

mod levels;

const LOG_TARGET: &str = "fasticamera::render::denoise";

/// Действующий набор `FusedDenoiser` со слотами кольца кадров, которые его ещё читают.
struct DenoiserSet {
    denoiser: FusedDenoiser,
    extent: vk::Extent2D,
    slots_in_use: Vec<bool>,
}

impl DenoiserSet {
    fn is_in_flight(&self) -> bool {
        self.slots_in_use.iter().any(|&used| used)
    }

    fn total_bytes(&self) -> u64 {
        self.denoiser.memory_bytes().total()
    }
}

/// Факты кадра, подготовленные ДО записи команд, для связи `prepare` → `record` → `submit`.
pub(super) struct PreparedDenoiseFrame {
    pub sequence: u64,
    pub layers: ActiveDenoiseLayers,
    pub needed_extent: vk::Extent2D,
    pub noise: NoiseThresholds,
    pub exposure: FrameExposure,
    pub stream_key: StreamKey,
    pub motion: PreparedMotion,
    pub explicit_reset: Option<MemoryResetCause>,
}

#[derive(Clone)]
struct InFlightRecord {
    outcome: FusedOutcome,
    explicit_reset: Option<MemoryResetCause>,
}

struct PendingSlotCommit {
    in_flight: InFlightRecord,
    target_stamp: Option<camera_motion::FrameStamp>,
    sensor_to_anchor: Option<camera_motion::TargetToReference>,
    recorded_anchor: bool,
    promoted_keyframe: bool,
    /// Память шумодава на этом кадре перенесена в новую сетку превью (смена плана зума), а не сброшена.
    memory_carried_to_new_grid: bool,
}

/// Управляет жизненным циклом `FusedDenoiser`, `MotionBridge` и адаптивной политики внутри показа видоискателя.
pub(super) struct ViewfinderDenoisePass {
    context: GpuContext,
    raw_config: FusedRawConfig,
    frame_slots: usize,
    presets: Arc<DenoisePresetBank>,
    strength: DenoiseStrength,
    noise_table: Option<Arc<DeviceNoiseTable>>,
    motion_bridge: MotionBridge,
    policy: ViewfinderDenoisePolicyController,
    live: Option<DenoiserSet>,
    retiring: Vec<DenoiserSet>,
    pending_reset: Option<MemoryResetCause>,
    /// Что делать с памятью при смене сетки превью; живёт дольше `FusedDenoiser` и отдаётся каждому новому.
    grid_change_policy: GridChangePolicy,
    last_camera: Option<CameraId>,
    last_stream_gen: Option<StreamGeneration>,
    last_preview_key: Option<(PixelRect, vk::Extent2D)>,
    prepared: Option<PreparedDenoiseFrame>,
    pending_slots: Vec<Option<PendingSlotCommit>>,
    pending_bypass_slots: Vec<Option<ViewfinderPolicyState>>,
}

impl ViewfinderDenoisePass {
    pub(super) fn new(
        context: &GpuContext,
        front_config: &ViewfinderFrontPassConfig,
        runtime: ViewfinderDenoiseRuntime,
        initial_reset: Option<MemoryResetCause>,
    ) -> Self {
        let raw_config = FusedRawConfig {
            awb_statistics: front_config.awb_statistics,
            lens_shading_map: front_config.lens_shading_map,
            largest_mosaic: front_config.largest_mosaic,
        };
        let mut motion_bridge = MotionBridge::new(
            context,
            front_config.frame_slots,
            runtime.motion_profile,
            runtime.motion_source,
        );
        // Видоискатель и видео всегда используют автономный скользящий ключевой кадр и SoftRebase.
        motion_bridge.enable_sliding_keyframe();
        let policy = ViewfinderDenoisePolicyController::new(runtime.policy_config, ViewfinderDenoisePolicy::default());
        Self {
            context: context.clone(),
            raw_config,
            frame_slots: front_config.frame_slots,
            presets: runtime.presets,
            strength: DenoiseStrength::default(),
            noise_table: runtime.noise_table,
            motion_bridge,
            policy,
            live: None,
            retiring: Vec::new(),
            pending_reset: initial_reset,
            grid_change_policy: GridChangePolicy::default(),
            last_camera: None,
            last_stream_gen: None,
            last_preview_key: None,
            prepared: None,
            pending_slots: (0..front_config.frame_slots).map(|_| None).collect(),
            pending_bypass_slots: vec![None; front_config.frame_slots],
        }
    }

    /// Переустанавливает профиль/источник движения (если переданы после конструктора) — не трогает живую память без нужды.
    #[allow(dead_code)]
    pub(super) fn update_runtime(
        &mut self,
        presets: Arc<DenoisePresetBank>,
        noise_table: Option<Arc<DeviceNoiseTable>>,
        motion_profile: Option<Arc<DeviceMotionProfile>>,
        motion_source: Option<Arc<dyn MotionSource>>,
    ) {
        self.presets = presets;
        self.noise_table = noise_table;
        let mut motion_bridge = MotionBridge::new(&self.context, self.frame_slots, motion_profile, motion_source);
        motion_bridge.enable_sliding_keyframe();
        self.motion_bridge = motion_bridge;
    }

    /// Общее кольцо живой подписки гироскопа (если активна).
    pub(super) fn gyro_ring(&self) -> Option<Arc<shell_contract::motion::MotionRing>> {
        self.motion_bridge.gyro_ring()
    }

    /// Передаёт внешнее общее кольцо гироскопа, чтобы не дублировать `ClaimedSensor::Gyro`.
    pub(super) fn set_external_gyro_ring(&mut self, ring: Option<Arc<shell_contract::motion::MotionRing>>) {
        self.motion_bridge.set_external_gyro_ring(ring);
    }

    pub(super) fn motion_source(&self) -> Option<Arc<dyn MotionSource>> {
        self.motion_bridge.motion_source()
    }

    pub(super) fn motion_profile(&self) -> Option<Arc<DeviceMotionProfile>> {
        self.motion_bridge.motion_profile()
    }

    /// Суммарная память GPU, занятая живым и уходящими шумодавами, байт.
    pub(super) fn denoise_memory_bytes(&self) -> u64 {
        let live_bytes = self.live.as_ref().map_or(0, DenoiserSet::total_bytes);
        let retiring_bytes: u64 = self.retiring.iter().map(DenoiserSet::total_bytes).sum();
        live_bytes + retiring_bytes
    }

    /// Память GPU, занятая пирамидами совмещения по картинке, байт.
    pub(super) fn alignment_memory_bytes(&self) -> u64 {
        self.motion_bridge.alignment_memory_bytes()
    }

    /// Сообщает проходу о жизненном событии (выход из фона или потеря поверхности).
    pub(super) fn note_lifecycle_reset(&mut self, cause: MemoryResetCause) {
        self.pending_reset = Some(cause);
        self.motion_bridge.invalidate_anchor();
    }

    /// Поток камеры остановился / сменился: прежняя история больше недействительна.
    pub(super) fn note_stream_inactive(&mut self) {
        self.pending_reset.get_or_insert(MemoryResetCause::StreamRestarted);
        self.last_stream_gen = None;
        self.last_preview_key = None;
        self.policy.reset_on_stream_change();
        self.motion_bridge.invalidate_anchor();
        if let Some(live) = self.live.as_mut() {
            live.denoiser.reset(MemoryResetCause::StreamRestarted);
        }
    }
    pub(super) fn note_awb_statistics(&mut self, statistics: &AwbStatistics, luminance: LuminanceWeights) {
        self.policy.note_awb_statistics(statistics, luminance);
    }
    pub(super) fn notify_burst(&mut self, now: Instant) {
        self.policy.notify_burst(now);
    }
    pub(super) fn is_active_for_record(&self) -> bool {
        self.prepared.is_some() && self.policy.last_decision().layers.is_any_active()
    }
    pub(super) fn note_bypass_recorded_in_slot(&mut self, slot: usize) {
        if let Some(entry) = self.pending_bypass_slots.get_mut(slot) {
            *entry = Some(self.policy.last_decision().state);
        }
    }

    /// Переключает контекст политики шумодава (видоискатель / видео) без пересоздания GPU-ресурсов.
    pub(super) fn set_context(&mut self, context: denoise_model::DenoiseContext) {
        self.policy.set_context(context);
    }

    /// Что делать с временной памятью, когда сетка превью сменилась между кадрами: видео с планами зума переносит её
    /// в новую сетку, остальные потоки (видоискатель) начинают заново.
    pub(super) fn set_grid_change_policy(&mut self, policy: GridChangePolicy) {
        self.grid_change_policy = policy;
        if let Some(live) = self.live.as_mut() {
            live.denoiser.set_grid_change_policy(policy);
        }
    }

    /// Начинается новая видеоцепочка (другой файл, поле обработки, запас стабилизатора): память шумодава прежней в неё
    /// не переносится, даже если политика разрешает перенос между планами зума внутри работающей цепочки.
    /// Если живого шумодава ещё нет, память и так начнётся с первого кадра.
    pub(super) fn restart_memory_for_new_chain(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.denoiser.reset(MemoryResetCause::ModeChanged);
        }
        self.motion_bridge.invalidate_anchor();
    }

    /// Синхронизирует политику, живые ресурсы GPU и гироскоп с настройками.
    pub(super) fn sync_mode(
        &mut self,
        mode: ViewfinderDenoiseMode,
        alignment: ViewfinderDenoiseAlignment,
        policy: ViewfinderDenoisePolicy,
        strength: DenoiseStrength,
    ) {
        self.strength = strength;
        let decision = self.policy.evaluate(policy, mode, alignment, None, Instant::now());
        self.apply_policy_decision(&decision);
    }

    fn apply_policy_decision(&mut self, decision: &ViewfinderPolicyDecision) {
        if !decision.layers.is_any_active() {
            self.prepared = None;
            if decision.vram == VramRetention::Release {
                self.retire_live();
                self.motion_bridge
                    .sync_mode(ViewfinderDenoiseMode::Off, ViewfinderDenoiseAlignment::GyroOnly);
            } else {
                self.motion_bridge.pause_preserving_vram();
                self.pending_reset.get_or_insert(MemoryResetCause::Reenabled);
            }
            return;
        }

        let temporal_mode = if decision.layers.uses_temporal() {
            ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3
        } else {
            ViewfinderDenoiseMode::Off
        };
        let eff_alignment = if decision.layers.uses_alignment() {
            ViewfinderDenoiseAlignment::GyroAndImage
        } else {
            ViewfinderDenoiseAlignment::GyroOnly
        };
        self.motion_bridge.sync_mode(temporal_mode, eff_alignment);

        if let Some(live) = self.live.as_mut() {
            live.denoiser.set_active_layers(decision.layers);
            live.denoiser.apply_preset_params(self.presets.preset(self.strength));
        }
        if decision.reset_on_resume && self.pending_reset.is_none() {
            self.pending_reset = Some(MemoryResetCause::Reenabled);
            self.motion_bridge.invalidate_anchor();
        }
    }

    /// Готовит политику, движение и факты шумодава ДО записи основного командного буфера (без GPU-ожиданий).
    #[allow(clippy::too_many_arguments, reason = "связь политики и кадров до записи")]
    pub(super) fn prepare_frame(
        &mut self,
        valid_area: PixelRect,
        preview_plan: Option<&PreviewGridPlan>,
        stream_gen: StreamGeneration,
        passport: &RawFramePassport,
        mode: ViewfinderDenoiseMode,
        alignment_policy: ViewfinderDenoiseAlignment,
        policy: ViewfinderDenoisePolicy,
    ) {
        let decision = self
            .policy
            .evaluate(policy, mode, alignment_policy, Some(passport), Instant::now());
        self.apply_policy_decision(&decision);
        if !decision.layers.is_any_active() {
            self.prepared = None;
            return;
        }

        let preview_key = preview_plan.map(|plan| (plan.source_crop, plan.output_cells));
        let needed_extent = match preview_plan {
            Some(plan) => vk::Extent2D {
                width: plan.capacity_cells.width * 2,
                height: plan.capacity_cells.height * 2,
            },
            None => vk::Extent2D {
                width: valid_area.size.width,
                height: valid_area.size.height,
            },
        };

        // Определяем явную причину сброса (линза / поток / сетка ScreenSize).
        let explicit_reset = self.detect_explicit_reset(&passport.stream.camera, stream_gen, preview_key);
        if explicit_reset.is_some() {
            self.motion_bridge.invalidate_anchor();
        }

        let noise = self.resolve_noise_thresholds(passport);
        let exposure = resolve_frame_exposure(passport);
        let stream_key = StreamKey {
            camera: passport.stream.camera.clone(),
            epoch: StreamEpoch(stream_gen.0),
        };
        let tolerance_px = self
            .presets
            .preset(self.strength)
            .temporal_params
            .alignment_tolerance
            .pixels();

        // Без модели шума или при выключенном временном слое пирамиды совмещения на GPU не тратим.
        let eff_alignment = if decision.layers.uses_alignment() {
            ViewfinderDenoiseAlignment::GyroAndImage
        } else {
            ViewfinderDenoiseAlignment::GyroOnly
        };
        let motion = if decision.layers.uses_temporal() && matches!(noise, NoiseThresholds::Ready(_)) {
            self.motion_bridge
                .prepare_alignment(passport, stream_gen, preview_plan, eff_alignment, tolerance_px)
        } else {
            self.motion_bridge.invalidate_anchor();
            PreparedMotion {
                alignment: FrameAlignment::Unavailable(NoMotionReason::DifferentStream),
                target_stamp: None,
                sensor_to_anchor: None,
                promoted_keyframe: false,
                inline_plan: InlineAlignPlan::Skip,
            }
        };

        self.prepared = Some(PreparedDenoiseFrame {
            sequence: passport.sequence.0,
            layers: decision.layers,
            needed_extent,
            noise,
            exposure,
            stream_key,
            motion,
            explicit_reset,
        });
    }

    /// Записывает проход `FusedDenoiser` (`RAW -> CellImageDn + AWB`) в `command_buffer` вместо `ViewfinderFrontPass`.
    pub(super) fn record_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        input: &NewIspFrame<'_>,
        mut levels: LevelsHook<'_>,
    ) -> Result<CleanedMosaic<'_>, ViewfinderError> {
        let Some(prepared) = self.prepared.take() else {
            return Err(ViewfinderError::InvalidConfig {
                what: "факты шумодава не подготовлены до записи кадра".to_owned(),
            });
        };
        if prepared.sequence != input.frame_number {
            return Err(ViewfinderError::InvalidConfig {
                what: format!(
                    "рассинхронизация кадра шумодава: подготовлен {}, записывается {}",
                    prepared.sequence, input.frame_number
                ),
            });
        }

        self.ensure_live_for_extent(prepared.needed_extent, prepared.layers.spatial)?;
        let Some(live) = self.live.as_mut() else {
            return Err(ViewfinderError::InvalidConfig {
                what: "внутренняя ошибка: живой FusedDenoiser отсутствует".to_owned(),
            });
        };

        let levels_summary = levels::resolve_levels(&mut levels, &mut live.denoiser, input.preview_plan.as_ref());
        live.denoiser.set_grid_change_policy(self.grid_change_policy);
        live.denoiser.set_active_layers(prepared.layers);
        live.denoiser.apply_preset_params(self.presets.preset(self.strength));

        // Важно: `ModeChanged` при изменении сетки `preview_key` внутри `ScreenSize` `FusedDenoiser::record_raw_inner`
        // распознаёт сам по `last_preview_key`; явные же сбросы камеры/потока/возврата подаём явно ДО `prepare_frame`.
        if let Some(cause) = prepared.explicit_reset
            && cause != MemoryResetCause::ModeChanged
        {
            live.denoiser.reset(cause);
        }

        live.denoiser.prepare_frame(&TemporalFrameFacts {
            stream: prepared.stream_key,
            sequence: FrameSequence(input.frame_number),
            noise: prepared.noise,
            alignment: prepared.motion.alignment,
            alignment_reference: AlignmentReference::AnchorFrame,
            exposure: prepared.exposure,
        });

        let awb_mode = if input.stages.contains(IspStage::AwbStatistics) {
            FrontPassAwbMode::Compute
        } else {
            FrontPassAwbMode::Skip
        };
        let raw_frame = FusedRawFrame {
            source: input.source,
            params: input.params,
            geometry: input.geometry,
            awb_mode,
            frame_slot: slot,
            stream: input.stream,
            sequence: input.frame_number,
        };

        let target_stamp = prepared.motion.target_stamp;
        let sensor_to_anchor = prepared.motion.sensor_to_anchor;
        let promoted_keyframe = prepared.motion.promoted_keyframe;
        let inline_plan = prepared.motion.inline_plan;
        let mut recorded_anchor = false;
        let motion_bridge = &mut self.motion_bridge;
        let mut inline_hook = |stage: &denoise_vulkan::InlineAlignmentStage| {
            let (patch, anchor) = motion_bridge.record_inline_stage(stage, &inline_plan, target_stamp.as_ref())?;
            recorded_anchor |= anchor;
            Ok(patch)
        };
        let record_res = match &input.preview_plan {
            Some(plan) => live.denoiser.record_preview_raw_with_alignment_and_summary(
                command_buffer,
                &raw_frame,
                plan,
                Some(&mut inline_hook),
                levels_summary,
            ),
            None => live.denoiser.record_from_raw_with_alignment_and_summary(
                command_buffer,
                &raw_frame,
                Some(&mut inline_hook),
                levels_summary,
            ),
        };

        match record_res {
            Ok(_) => {
                levels
                    .channel
                    .note_recorded(slot, FrontLevelsRoute::DenoisePack, levels_summary);
                if let Some(in_use) = live.slots_in_use.get_mut(slot) {
                    *in_use = true;
                }
                let outcome = live.denoiser.last_outcome().clone();
                if let Some(slot_entry) = self.pending_slots.get_mut(slot) {
                    *slot_entry = Some(PendingSlotCommit {
                        in_flight: InFlightRecord {
                            outcome,
                            explicit_reset: prepared.explicit_reset,
                        },
                        target_stamp,
                        sensor_to_anchor,
                        recorded_anchor,
                        promoted_keyframe,
                        memory_carried_to_new_grid: live.denoiser.last_was_grid_carry(),
                    });
                }
                Ok(live.denoiser.current_cleaned_mosaic())
            }
            Err(error) => Err(map_quality_error(error)),
        }
    }

    /// Фиксирует успешный сабмит кадра: обновляет статистику, политику и базу шагового совмещения.
    pub(super) fn finish_submitted(&mut self, slot: usize, stats: &mut DenoiseStats) {
        if let Some(bypass_state) = self.pending_bypass_slots.get_mut(slot).and_then(Option::take) {
            match bypass_state {
                ViewfinderPolicyState::DaylightBypass => stats.note_daylight_bypass_frame(),
                ViewfinderPolicyState::BurstBypass => stats.note_burst_bypass_frame(),
                ViewfinderPolicyState::Active | ViewfinderPolicyState::ManualOff => {}
            }
        }
        stats.note_policy_telemetry(self.policy.telemetry(self.live.is_some()));
        let Some(commit) = self.pending_slots.get_mut(slot).and_then(Option::take) else {
            stats.note_memory_bytes(self.denoise_memory_bytes(), self.alignment_memory_bytes());
            return;
        };
        let restarted = matches!(commit.in_flight.outcome, FusedOutcome::Restarted { .. });
        match &commit.in_flight.outcome {
            FusedOutcome::Folded { .. } => stats.note_folded(),
            FusedOutcome::Restarted { reason, .. } => {
                stats.note_restarted(reason);
                if let Some(explicit) = commit.in_flight.explicit_reset
                    && matches!(reason, RestartReason::FirstFrame)
                {
                    // Если набор пересоздан (например после SurfaceLost/Off/Reenabled), сохраняем реальную причину в отчёте.
                    stats.note_explicit_reset(explicit);
                }
            }
            FusedOutcome::NoFrameYet | FusedOutcome::Refused(_) | FusedOutcome::Failed => {}
        }
        if commit.memory_carried_to_new_grid {
            stats.note_grid_carried();
        }
        // Перенос памяти в новую сетку делает кадр смены новым якорем так же, как перезапуск: прежний якорь движения
        // лежал в старой сетке.
        let anchor_replaced = restarted || commit.memory_carried_to_new_grid;
        self.motion_bridge.commit_after_submit(
            anchor_replaced,
            commit.recorded_anchor,
            commit.promoted_keyframe,
            commit.target_stamp,
            commit.sensor_to_anchor,
        );
        stats.note_memory_bytes(self.denoise_memory_bytes(), self.alignment_memory_bytes());
    }

    /// Командный буфер не ушёл на GPU: откатывает учёт шумодава и встроенного GPU-совмещения.
    pub(super) fn note_frame_not_submitted(&mut self, slot: usize) {
        if let Some(entry) = self.pending_bypass_slots.get_mut(slot) {
            *entry = None;
        }
        if let Some(prepared) = self.prepared.take()
            && let Some(cause) = prepared.explicit_reset
        {
            self.pending_reset.get_or_insert(cause);
        }
        if let Some(entry) = self.pending_slots.get_mut(slot)
            && let Some(commit) = entry.take()
            && let Some(cause) = commit.in_flight.explicit_reset
        {
            self.pending_reset.get_or_insert(cause);
        }
        self.motion_bridge.note_frame_not_submitted(slot);
        if let Some(live) = self.live.as_mut() {
            live.denoiser.note_frame_not_submitted();
            if let Some(in_use) = live.slots_in_use.get_mut(slot) {
                *in_use = false;
            }
        }
    }

    /// Собирает статистику AWB и тайминги слота после fence, освобождая уходящие наборы.
    pub(super) fn collect_slot(
        &mut self,
        slot: usize,
        stats: &mut DenoiseStats,
    ) -> Result<Option<FrontPassSlotReport>, ViewfinderError> {
        let mut first_error: Option<ViewfinderError> = None;

        for set in &mut self.retiring {
            if set.slots_in_use.get(slot).copied().unwrap_or(false) {
                set.slots_in_use[slot] = false;
                if let Err(err) = set.denoiser.collect_raw_slot(slot)
                    && first_error.is_none()
                {
                    first_error = Some(map_quality_error(err));
                }
            }
        }
        self.retiring.retain(DenoiserSet::is_in_flight);

        let mut live_report = None;
        if let Some(live) = self.live.as_mut()
            && live.slots_in_use.get(slot).copied().unwrap_or(false)
        {
            live.slots_in_use[slot] = false;
            match live.denoiser.collect_raw_slot(slot) {
                Ok(report) => {
                    stats.note_gpu_time(&report.gpu_time);
                    live_report = Some(FrontPassSlotReport {
                        front_gpu_time: report.gpu_time,
                        awb_statistics: report.awb_statistics,
                    });
                }
                Err(err) => {
                    if first_error.is_none() {
                        first_error = Some(map_quality_error(err));
                    }
                }
            }
        }

        self.motion_bridge.collect_slot(slot, stats);
        stats.note_memory_bytes(self.denoise_memory_bytes(), self.alignment_memory_bytes());
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(live_report)
    }

    fn detect_explicit_reset(
        &mut self,
        camera: &CameraId,
        stream_gen: StreamGeneration,
        preview_key: Option<(PixelRect, vk::Extent2D)>,
    ) -> Option<MemoryResetCause> {
        let mut reset = self.pending_reset.take();

        if self.last_camera.as_ref().is_some_and(|prev| prev != camera) {
            reset = Some(MemoryResetCause::LensChanged);
        } else if self.last_stream_gen.is_some_and(|prev| prev != stream_gen) {
            reset.get_or_insert(MemoryResetCause::StreamRestarted);
        } else if self.last_camera.is_some() && self.last_preview_key != preview_key {
            reset.get_or_insert(MemoryResetCause::ModeChanged);
        }

        self.last_camera = Some(camera.clone());
        self.last_stream_gen = Some(stream_gen);
        self.last_preview_key = preview_key;
        reset
    }

    fn resolve_noise_thresholds(&self, passport: &RawFramePassport) -> NoiseThresholds {
        resolve_noise_thresholds_with_table(self.noise_table.as_ref(), passport)
    }

    fn ensure_live_for_extent(
        &mut self,
        needed_extent: vk::Extent2D,
        spatial_mode: FusedSpatialMode,
    ) -> Result<(), ViewfinderError> {
        if self.live.as_ref().is_some_and(|set| set.extent == needed_extent) {
            return Ok(());
        }
        self.retire_live();
        let preset = self.presets.preset(self.strength);
        let cfg = FusedDenoiserConfig {
            extent: needed_extent,
            frame_slots: self.frame_slots,
            hot_enabled: preset.hot_pixels_enabled,
            hot_params: preset.hot_pixels,
            static_defect_map: None,
            temporal_knobs: preset.temporal_knobs,
            temporal_params: preset.temporal_params,
            spatial_mode,
            spatial_params: preset.spatial_params,
            raw_support: Some(self.raw_config),
            pipeline_profile: FusedPipelineProfile::ViewfinderRaw,
        };
        match FusedDenoiser::new(&self.context, &cfg) {
            Ok(denoiser) => {
                self.live = Some(DenoiserSet {
                    denoiser,
                    extent: needed_extent,
                    slots_in_use: vec![false; self.frame_slots],
                });
                Ok(())
            }
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, "FusedDenoiser не создан для видоискателя");
                Err(map_create_error(error))
            }
        }
    }

    fn retire_live(&mut self) {
        if let Some(old) = self.live.take()
            && old.is_in_flight()
        {
            self.retiring.push(old);
        }
    }
}

/// Разрешает пороги модели шума по таблице устройства (приоритетно) или встроенному DNG-профилю кадра.
pub(in crate::vulkan_backend::camera) fn resolve_noise_thresholds_with_table(
    noise_table: Option<&Arc<DeviceNoiseTable>>,
    passport: &RawFramePassport,
) -> NoiseThresholds {
    let (iso, phone_profile) = match &passport.capture {
        FrameCaptureMeta::Paired(details) => {
            let Some(iso) = details.result.sensitivity_iso else {
                return NoiseThresholds::Unavailable(NoModelReason::ProfileAbsent);
            };
            (iso, details.color.noise_profile.as_ref())
        }
        FrameCaptureMeta::Missing { .. } => {
            return NoiseThresholds::Unavailable(NoModelReason::ProfileAbsent);
        }
    };
    let facts = FrameNoiseFacts {
        camera: &passport.stream.camera,
        iso,
        phone_profile,
    };
    let outcome = match noise_table {
        Some(table) => match NoiseModelSource::DeviceTable(Arc::clone(table)).resolve(&facts) {
            ready @ noise_model::NoiseModelOutcome::Ready { .. } => ready,
            noise_model::NoiseModelOutcome::Unavailable(NoModelReason::CameraNotInTable) => {
                NoiseModelSource::PhoneProfile(ProfilePlausibility::default()).resolve(&facts)
            }
            other => other,
        },
        None => NoiseModelSource::PhoneProfile(ProfilePlausibility::default()).resolve(&facts),
    };
    NoiseThresholds::from_outcome(outcome)
}

pub(in crate::vulkan_backend::camera) fn resolve_frame_exposure(passport: &RawFramePassport) -> FrameExposure {
    match &passport.capture {
        FrameCaptureMeta::Paired(details) => match (details.result.exposure_time, details.result.sensitivity_iso) {
            (Some(exposure_time), Some(sensitivity_iso)) => FrameExposure::from_result(exposure_time, sensitivity_iso),
            _ => FrameExposure::Unreported,
        },
        FrameCaptureMeta::Missing { .. } => FrameExposure::Unreported,
    }
}

fn map_quality_error(error: QualityError) -> ViewfinderError {
    match error {
        QualityError::Gpu(gpu) => ViewfinderError::Gpu(gpu),
        other => ViewfinderError::InvalidConfig {
            what: other.to_string(),
        },
    }
}

fn map_create_error(error: FusedCreateError) -> ViewfinderError {
    match error {
        FusedCreateError::Gpu(gpu) => ViewfinderError::Gpu(gpu),
        FusedCreateError::RawConfig(vf) => vf,
        FusedCreateError::Quality(q) => map_quality_error(q),
        other => ViewfinderError::InvalidConfig {
            what: other.to_string(),
        },
    }
}
