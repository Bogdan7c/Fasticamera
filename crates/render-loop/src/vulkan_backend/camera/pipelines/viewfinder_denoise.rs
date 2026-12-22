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

use ash::vk;
use camera_contract::{
    frame_passport::{FrameSequence, RawFramePassport},
    geometry::PixelRect,
    ids::CameraId,
};
use camera_motion::{DeviceMotionProfile, NoMotionReason, StreamEpoch, StreamKey};
use denoise_model::{
    AlignmentReference, DenoisePresetBank, DenoiseStrength, FrameAlignment, FusedSpatialMode, MemoryResetCause,
    NoiseThresholds, ViewfinderPolicyDecision, ViewfinderPolicyState, VramRetention,
};
use denoise_vulkan::{
    FusedDenoiser, FusedDenoiserConfig, FusedPipelineProfile, FusedRawConfig, FusedRawFrame, GridChangePolicy,
    RawFrameSummaries, TemporalFrameFacts,
};
use gpu_vulkan::context::GpuContext;
use isp_model::{exposure::LuminanceWeights, statistics::AwbStatistics};
use isp_vulkan::{
    normalized_plane::CleanedMosaic,
    quality::StreamGeneration,
    viewfinder::{FrontPassAwbMode, IspStage, PreviewGridPlan, ViewfinderError, ViewfinderFrontPassConfig},
};
use noise_model::DeviceNoiseTable;
use shell_contract::motion::MotionSource;

use super::denoise_summaries::DenoiseJournalHook;
use super::front_levels::{FrontLevelsRoute, LevelsHook};
use super::{
    NewIspFrame,
    motion_bridge::{InlineAlignPlan, MotionBridge, PreparedMotion},
    viewfinder_denoise_policy::ViewfinderDenoisePolicyController,
};
use crate::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode, ViewfinderDenoisePolicy};
use crate::vulkan_backend::camera::denoise_runtime::ViewfinderDenoiseRuntime;
use shell_contract::time_source::SharedTimeSource;

mod errors;
mod journal_facts;
mod levels;
mod noise;
mod reset_priority;
mod slots;
mod submit;
mod summaries;

use self::errors::{map_create_error, map_quality_error};
use self::journal_facts::PassJournalFacts;
pub(in crate::vulkan_backend::camera) use self::journal_facts::{
    BypassedDenoiseFrame, DenoiseFactsWish, DenoiserRecreation, PreparedFrameFacts, RecordedFrameFacts,
    SubmittedDenoise, SubmittedDenoiseFrame,
};
use self::noise::{provenance_of, resolve_noise_outcome_with_table};
pub(in crate::vulkan_backend::camera) use self::noise::{resolve_frame_exposure, resolve_noise_thresholds_with_table};
use self::reset_priority::{DetectedChange, resolve_reset_cause};
pub(super) use self::slots::PreparedDenoiseFrame;
use self::slots::{DenoiserSet, InFlightRecord, PendingSlotCommit};

const LOG_TARGET: &str = "fasticamera::render::denoise";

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
    /// Факты для журнала, живущие между кадрами (E10: решений не касаются).
    journal: PassJournalFacts,
}

impl ViewfinderDenoisePass {
    pub(super) fn new(
        context: &GpuContext,
        front_config: &ViewfinderFrontPassConfig,
        runtime: ViewfinderDenoiseRuntime,
        initial_reset: Option<MemoryResetCause>,
        time: SharedTimeSource,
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
        let policy =
            ViewfinderDenoisePolicyController::new(runtime.policy_config, ViewfinderDenoisePolicy::default(), time);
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
            journal: PassJournalFacts::default(),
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

    /// Начало RAW-сцены (E99): история и бухгалтерия шумодава, опора совмещения и расписание опорного кадра начинаются
    /// заново перед ближайшим кадром (причина `SceneStart`), а решение политики — как на новом потоке: гистерезис,
    /// доля теней и ISO прежних кадров забываются. Видеокарту и пайплайны не трогает: сброс исполняется при подготовке
    /// кадра, как любой другой запрошенный.
    pub(super) fn note_scene_start(&mut self) {
        self.note_lifecycle_reset(MemoryResetCause::SceneStart);
        self.policy.reset_on_stream_change();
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
    pub(super) fn notify_burst(&mut self) {
        self.policy.notify_burst();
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
        let decision = self.policy.evaluate(policy, mode, alignment, None);
        self.apply_policy_decision(&decision);
    }

    fn apply_policy_decision(&mut self, decision: &ViewfinderPolicyDecision) {
        if !decision.layers.is_any_active() {
            self.prepared = None;
            if decision.vram == VramRetention::Release {
                if self.live.is_some() {
                    self.journal.note_vram_released();
                }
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
        let decision = self.policy.evaluate(policy, mode, alignment_policy, Some(passport));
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

        let noise_outcome = resolve_noise_outcome_with_table(self.noise_table.as_ref(), passport);
        let noise = NoiseThresholds::from_outcome(noise_outcome);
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
        let noise_ready = matches!(noise, NoiseThresholds::Ready(_));
        let motion = if decision.layers.uses_temporal() && noise_ready {
            self.motion_bridge
                .prepare_alignment(passport, stream_gen, preview_plan, eff_alignment, tolerance_px)
        } else {
            if decision.layers.uses_temporal() {
                // Модель шума не готова. Журнал: опору не строили именно поэтому (причина липкая до новой опоры, и
                // она же — причина отсутствия опоры у кадра, который готовится сейчас).
                self.motion_bridge.invalidate_anchor();
                self.motion_bridge.note_anchor_gap_noise_not_ready();
            } else {
                // Временной слой выключен: опоры нет по другой причине, прежняя журнальная причина её не объясняет.
                self.motion_bridge.invalidate_anchor_for_bypass();
            }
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
            journal: PreparedFrameFacts {
                noise_provenance: provenance_of(&noise_outcome),
                iso: passport
                    .capture
                    .details()
                    .and_then(|details| details.result.sensitivity_iso),
                exposure_ns: passport
                    .capture
                    .details()
                    .and_then(|details| details.result.exposure_time)
                    .and_then(|exposure| i64::try_from(exposure.as_nanos()).ok()),
                anchor_missing: self.motion_bridge.take_anchor_missing_fact(),
                gyro_delivery: self.motion_bridge.take_gyro_delivery_fact(),
            },
        });
    }

    /// Записывает проход `FusedDenoiser` (`RAW -> CellImageDn + AWB`) в `command_buffer` вместо `ViewfinderFrontPass`.
    pub(super) fn record_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        input: &NewIspFrame<'_>,
        mut levels: LevelsHook<'_>,
        mut journal_hook: DenoiseJournalHook<'_>,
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
        // Журнал: этот кадр рождает пересозданный шумодав (если так) — причина едет в заявку слота.
        let recreation = self.journal.take_created();
        let Some(live) = self.live.as_mut() else {
            return Err(ViewfinderError::InvalidConfig {
                what: "внутренняя ошибка: живой FusedDenoiser отсутствует".to_owned(),
            });
        };

        let levels_summary = levels::resolve_levels(&mut levels, &mut live.denoiser, input.preview_plan.as_ref());
        live.denoiser.set_grid_change_policy(self.grid_change_policy);
        live.denoiser.set_active_layers(prepared.layers);
        live.denoiser.apply_preset_params(self.presets.preset(self.strength));
        // Сводки стадий решаются ПОСЛЕ слоёв и пресета кадра: от них зависит покрытие близнецов выборкой истории.
        let denoise_summaries =
            summaries::resolve_summaries(&mut journal_hook, &mut live.denoiser, input.preview_plan.as_ref());
        let frame_summaries = RawFrameSummaries {
            levels: levels_summary,
            denoise: denoise_summaries,
        };
        // Копия плиток совмещения для журнала: просьба действует на запись совмещения этого кадра (E10: не решение).
        self.motion_bridge.set_tile_copy_request(journal_hook.request.tiles);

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
            Some(plan) => live.denoiser.record_preview_raw_with_summaries(
                command_buffer,
                &raw_frame,
                plan,
                Some(&mut inline_hook),
                frame_summaries,
            ),
            None => live.denoiser.record_from_raw_with_summaries(
                command_buffer,
                &raw_frame,
                Some(&mut inline_hook),
                frame_summaries,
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
                let journal = RecordedFrameFacts {
                    prepared: prepared.journal,
                    layers: prepared.layers,
                    noise: prepared.noise,
                    averaging_factor: input.preview_plan.as_ref().map(|plan| plan.noise_averaging_factor),
                    policy_state: self.policy.last_decision().state,
                    context: self.policy.context(),
                    strength: self.strength,
                    recreation,
                    soft_rebase: live.denoiser.last_was_soft_rebase(),
                    carried_frames: live
                        .denoiser
                        .last_grid_carry_frames()
                        .map(denoise_vulkan::CarriedFrames::frames),
                };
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
                        journal,
                    });
                }
                Ok(live.denoiser.current_cleaned_mosaic())
            }
            Err(error) => {
                // Кадр не записан: причина пересоздания достанется следующему.
                self.journal.rearm_created(recreation);
                Err(map_quality_error(error))
            }
        }
    }

    fn detect_explicit_reset(
        &mut self,
        camera: &CameraId,
        stream_gen: StreamGeneration,
        preview_key: Option<(PixelRect, vk::Extent2D)>,
    ) -> Option<MemoryResetCause> {
        let requested = self.pending_reset.take();
        let detected = if self.last_camera.as_ref().is_some_and(|prev| prev != camera) {
            DetectedChange::LensChanged
        } else if self.last_stream_gen.is_some_and(|prev| prev != stream_gen) {
            DetectedChange::StreamRestarted
        } else if self.last_camera.is_some() && self.last_preview_key != preview_key {
            DetectedChange::ModeChanged
        } else {
            DetectedChange::Nothing
        };
        // Запрос жизненного цикла (сцена, фон, поверхность) сильнее смены камеры, она сильнее смены потока и режима.
        let reset = resolve_reset_cause(requested, detected);

        self.last_camera = Some(camera.clone());
        self.last_stream_gen = Some(stream_gen);
        self.last_preview_key = preview_key;
        reset
    }

    fn ensure_live_for_extent(
        &mut self,
        needed_extent: vk::Extent2D,
        spatial_mode: FusedSpatialMode,
    ) -> Result<(), ViewfinderError> {
        if self.live.as_ref().is_some_and(|set| set.extent == needed_extent) {
            return Ok(());
        }
        // Журнал: прежний шумодав другого размера заменяется новым (причина пустой памяти нового кадра).
        let replaced_live = self.live.is_some();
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
                self.journal.note_denoiser_created(replaced_live);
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
