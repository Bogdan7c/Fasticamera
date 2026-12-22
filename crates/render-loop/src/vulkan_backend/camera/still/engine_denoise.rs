//! Разбег по кольцу и запуск/опрос шумодава снимка внутри `StillEngine` (сессия 10 `denoise`, DN8/DN9).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use denoise_model::{ActiveDenoiseLayers, DenoiseStrength, FusedSpatialMode, LayerState, NoiseThresholds};
use denoise_vulkan::cleaned_dng_level_scale;
use isp_model::demosaic::DemosaicMethod;
use isp_model::image::DisplayGamut;
use raw_frame_stream::RawFrameLease;
use still_contract::denoise::{
    DngOutputMode, DngSampleState, StillDenoiseAlignment, StillDenoiseLayerToggle, StillDenoiseMode, StillDenoisePlan,
    StillDenoisePolicy, StillDenoiseStrength, StillRunupOutcome, StillRunupSkipReason,
};
use still_contract::develop::DevelopEvent;
use still_contract::frame_choice::{FrameChoice, NoFrameReason};

use super::choice::{TranslatedPick, translate_pick};
use super::engine::StillEngine;
use super::engine_steps::GpuReadiness;
use super::entry::{
    DenoiseRunState, DevelopInputs, PickPlan, Stage, StillCapturePayload, StillEntry, StillOutcome,
    UnsubmittedDenoiseLeases,
};
use super::gpu::{
    DenoiseResetPolicy, DenoiseStepInput, DenoiseStepKind, DenoiseStepPoll, FinalRawCaptureMode, StillGpu,
};
use super::params_history::ParamsLookup;
use crate::config::lens_shading_control_of;
use crate::vulkan_backend::camera::isp_params::{IspParamsCache, ParamsOutcome};
use crate::vulkan_backend::camera::pipelines::viewfinder_denoise::resolve_noise_thresholds_with_table;
use raw_frame_stream::RingPickWithPredecessors;

impl<G: StillGpu> StillEngine<G> {
    /// Берёт выбранный кадр + предшественников из кольца и запускает разбег шумодава.
    pub(super) fn start_capture_with_denoise(&mut self, entry: StillEntry<G>, plan: PickPlan) -> Option<StillEntry<G>> {
        let max_predecessors = if entry.burst_compressed {
            self.config.denoise.burst_runup_frames as usize
        } else if entry.plan.denoise.policy == StillDenoisePolicy::Manual && !entry.plan.denoise.temporal.is_on() {
            0
        } else {
            entry
                .plan
                .denoise
                .runup_frames
                .unwrap_or_else(|| u8::try_from(self.config.denoise.runup_frames).unwrap_or(u8::MAX))
                as usize
        };
        let RingPickWithPredecessors { chosen, predecessors } =
            self.ring.pick_with_predecessors(plan.request, max_predecessors);
        let pick = translate_pick(chosen, plan.shown_at);
        let (lease, choice, detail) = match pick {
            TranslatedPick::Frame { lease, choice, detail } => (lease, choice, detail),
            TranslatedPick::NoFrame { reason, detail } => {
                release_leases(predecessors);
                self.count_no_frame(reason, detail);
                self.finish(entry, StillOutcome::NotSecured(reason));
                return None;
            }
        };
        self.count_choice(&choice, detail);
        if let FrameChoice::ShownAtPress { shown_at, .. } = &choice {
            let after_shown_ms = (entry.plan.press.at.as_nanos() - shown_at.as_nanos()) as f64 / 1_000_000.0;
            self.counters.exact_press_after_shown.observe(after_shown_ms);
        }
        self.launch_denoise(entry, lease, predecessors, choice, Stage::AwaitingCapture(plan))
    }

    /// Запускает разбег + шумодав для выбранного кадра (или откатывается на сырой путь при `NoiseModelUnavailable`).
    pub(super) fn launch_denoise(
        &mut self,
        mut entry: StillEntry<G>,
        chosen: RawFrameLease,
        predecessors: Vec<RawFrameLease>,
        choice: FrameChoice,
        retry: Stage<G>,
    ) -> Option<StillEntry<G>> {
        let stream = Arc::clone(&chosen.passport().stream);
        match self.ensure_gpu(&stream) {
            GpuReadiness::Ready => {}
            GpuReadiness::Busy => {
                release_leases(predecessors);
                chosen.release_unused();
                entry.stage = retry;
                return Some(entry);
            }
            GpuReadiness::Unavailable(reason) => {
                release_leases(predecessors);
                chosen.release_unused();
                return self.refuse_capture_gpu(entry, &reason);
            }
        }

        let prepared = self.prepare_frame_with_feed(&entry, &chosen, choice);
        let (mut facts, params, frame_params) = match prepared {
            Ok(prepared) => prepared,
            Err(refusal) => {
                release_leases(predecessors);
                chosen.release_unused();
                self.finish(entry, StillOutcome::NotSecured(refusal));
                return None;
            }
        };

        let chosen_noise = resolve_noise_thresholds_with_table(self.denoise_noise_table.as_ref(), chosen.passport());
        if !matches!(chosen_noise, NoiseThresholds::Ready(_)) {
            release_leases(predecessors);
            facts.runup = StillRunupOutcome::Skipped {
                reason: StillRunupSkipReason::NoiseModelUnavailable,
            };
            facts.dng_samples = DngSampleState::Untouched;
            self.counters.denoise.runup_skipped_no_noise_model += 1;
            return self.launch_raw_capture_prepared(entry, chosen, facts, params);
        }

        let is_flash = matches!(choice, FrameChoice::FlashFrame { .. });
        let manual_temporal_off =
            entry.plan.denoise.policy == StillDenoisePolicy::Manual && !entry.plan.denoise.temporal.is_on();
        let requested_runup = if entry.burst_compressed {
            u8::try_from(self.config.denoise.burst_runup_frames).unwrap_or(u8::MAX)
        } else {
            entry
                .plan
                .denoise
                .runup_frames
                .unwrap_or_else(|| u8::try_from(self.config.denoise.runup_frames).unwrap_or(u8::MAX))
        };

        let compatible_predecessors = if is_flash || manual_temporal_off || requested_runup == 0 {
            release_leases(predecessors);
            VecDeque::new()
        } else {
            self.filter_compatible_predecessors(predecessors, chosen.passport())
        };

        if is_flash {
            facts.runup = StillRunupOutcome::Skipped {
                reason: StillRunupSkipReason::FlashFrame,
            };
            self.counters.denoise.runup_skipped_flash += 1;
        } else if manual_temporal_off {
            facts.runup = StillRunupOutcome::Skipped {
                reason: StillRunupSkipReason::TemporalLayerDisabled,
            };
            self.counters.denoise.runup_skipped_temporal_disabled += 1;
        } else if entry.burst_compressed && requested_runup == 0 {
            facts.runup = StillRunupOutcome::Skipped {
                reason: StillRunupSkipReason::BurstMode,
            };
            self.counters.denoise.runup_skipped_burst += 1;
        } else if requested_runup == 0 {
            facts.runup = StillRunupOutcome::Skipped {
                reason: StillRunupSkipReason::ConfiguredZero,
            };
            self.counters.denoise.runup_skipped_zero += 1;
        } else if compatible_predecessors.is_empty() {
            facts.runup = StillRunupOutcome::Skipped {
                reason: StillRunupSkipReason::RingHadNoPredecessors,
            };
            self.counters.denoise.runup_skipped_empty_ring += 1;
        } else {
            let frames_used = u8::try_from(compatible_predecessors.len()).unwrap_or(u8::MAX);
            if frames_used < requested_runup {
                facts.runup = StillRunupOutcome::Short {
                    frames_used,
                    requested: requested_runup,
                };
                self.counters.denoise.runup_short += 1;
            } else {
                facts.runup = StillRunupOutcome::Full { frames_used };
                self.counters.denoise.runup_full += 1;
            }
        }

        facts.dng_samples = if facts.outputs.needs_raw_samples() && facts.outputs.dng_mode == DngOutputMode::Cleaned {
            let white_level = facts
                .capture
                .color
                .dynamic_white_level
                .filter(|level| *level > 0)
                .unwrap_or(facts.stream.static_levels.white_level);
            DngSampleState::Cleaned {
                level_scale: cleaned_dng_level_scale(white_level),
            }
        } else {
            DngSampleState::Untouched
        };

        let layers = resolve_still_layers(&entry.plan.denoise, entry.burst_compressed, is_flash);
        let now = self.clock.hardware_now();
        let mut run_state = DenoiseRunState {
            leases: UnsubmittedDenoiseLeases {
                predecessors: compatible_predecessors,
                chosen: Some(chosen),
            },
            layers,
            facts,
            params,
            white: frame_params.white,
            gain: frame_params.gain,
            next_sequence: 1,
            step_deadline: now,
            started: now,
        };

        if let Err(error) =
            self.submit_next_denoise_step(&entry.plan, &mut run_state, DenoiseResetPolicy::ResetForNewShot)
        {
            tracing::warn!(target: super::LOG_TARGET, %error, "шаг шумодава снимка не запустился");
            run_state.leases.release_all();
            self.counters.refusals.capture_start_failed += 1;
            self.finish(entry, StillOutcome::NotSecured(NoFrameReason::CaptureFailed));
            return None;
        }

        entry.stage = Stage::Denoising(run_state);
        Some(entry)
    }

    /// Опрашивает активный шаг шумодава снимка и, если разбег не закончен, сразу запускает следующий кадр.
    pub(super) fn step_denoise_poll(&mut self, now: Instant) {
        let Some((index, mut entry)) = self.take_first_in_stage(|stage| matches!(stage, Stage::Denoising(_))) else {
            return;
        };
        let polled = match self.gpu.as_mut() {
            Some(gpu) => gpu.denoise_step_poll(),
            None => DenoiseStepPoll::Lost("GPU снимков потерян".to_owned()),
        };
        let deadline = match &entry.stage {
            Stage::Denoising(state) => state.step_deadline,
            _ => now,
        };

        let entry = match polled {
            DenoiseStepPoll::Pending if now < deadline => Some(entry),
            DenoiseStepPoll::Pending => {
                tracing::error!(target: super::LOG_TARGET, "шаг шумодава снимка не завершился в срок");
                self.counters.gpu_lost_by_deadline += 1;
                self.lose_gpu(entry, "шаг шумодава не завершился за отведённое время".to_owned());
                None
            }
            DenoiseStepPoll::RunupStepDone => {
                let Stage::Denoising(mut state) = entry.take_stage() else {
                    return self.put_back(index, Some(entry));
                };
                match self.submit_next_denoise_step(&entry.plan, &mut state, DenoiseResetPolicy::ContinueRun) {
                    Ok(()) => {
                        entry.stage = Stage::Denoising(state);
                        Some(entry)
                    }
                    Err(error) => {
                        tracing::warn!(target: super::LOG_TARGET, %error, "следующий шаг шумодава не запустился");
                        state.leases.release_all();
                        self.counters.refusals.capture_start_failed += 1;
                        self.finish(entry, StillOutcome::NotSecured(NoFrameReason::CaptureFailed));
                        None
                    }
                }
            }
            DenoiseStepPoll::FinalReady(completed) => self.finish_denoise_and_secure(entry, completed, now),
            DenoiseStepPoll::NothingInFlight => {
                tracing::error!(target: super::LOG_TARGET, "запись ждёт шаг шумодава, а GPU шага не ведёт");
                self.counters.refusals.capture_failed += 1;
                self.finish(entry, StillOutcome::NotSecured(NoFrameReason::CaptureFailed));
                None
            }
            DenoiseStepPoll::Failed(error) => {
                tracing::warn!(target: super::LOG_TARGET, %error, "шаг шумодава снимка сорвался");
                self.counters.refusals.capture_failed += 1;
                self.finish(entry, StillOutcome::NotSecured(NoFrameReason::CaptureFailed));
                None
            }
            DenoiseStepPoll::Lost(error) => {
                tracing::error!(target: super::LOG_TARGET, %error, "опрос шага шумодава не удался: исход на GPU неизвестен");
                self.counters.refusals.capture_failed += 1;
                self.lose_gpu(entry, error);
                None
            }
        };
        self.put_back(index, entry);
    }

    fn finish_denoise_and_secure(
        &mut self,
        mut entry: StillEntry<G>,
        completed: super::gpu::DenoiseCompleted<G::Raw, G::Denoised>,
        now: Instant,
    ) -> Option<StillEntry<G>> {
        let Stage::Denoising(state) = entry.take_stage() else {
            return Some(entry);
        };
        let wall_ms = now.saturating_duration_since(state.started).as_secs_f64() * 1_000.0;
        self.counters.denoise.denoise_wall.observe(wall_ms);
        self.counters.captures_completed += 1;

        let DenoiseRunState { facts, params, .. } = state;
        if matches!(facts.choice, FrameChoice::FlashFrame { .. })
            && let Some(raw_for_flash) = completed.raw.as_ref()
            && let Some(reason) = self.reject_unlit_flash_frame(raw_for_flash, &facts, &params)
        {
            self.finish(entry, StillOutcome::NotSecured(reason));
            return None;
        }

        let samples = if facts.outputs.needs_raw_samples() {
            match facts.dng_samples {
                DngSampleState::Cleaned { .. } => {
                    let Some(cleaned_samples) = completed.cleaned_samples else {
                        tracing::warn!(target: super::LOG_TARGET, "экспорт Cleaned DNG не вернул отсчёты");
                        self.counters.refusals.raw_samples_unreadable += 1;
                        self.finish(entry, StillOutcome::NotSecured(NoFrameReason::CaptureFailed));
                        return None;
                    };
                    self.counters.denoise.cleaned_dng_exported += 1;
                    Some(cleaned_samples)
                }
                DngSampleState::Untouched => {
                    let extracted = match (self.gpu.as_ref(), completed.raw.as_ref()) {
                        (Some(gpu), Some(raw)) => gpu.raw_samples(raw),
                        (None, _) => Err("GPU снимков потерян".to_owned()),
                        (_, None) => Err("сырая копия для Untouched DNG не захвачена".to_owned()),
                    };
                    match extracted {
                        Ok(samples) => Some(samples),
                        Err(error) => {
                            tracing::warn!(target: super::LOG_TARGET, %error, "сырые отсчёты снимка не прочитаны");
                            self.counters.refusals.raw_samples_unreadable += 1;
                            self.finish(entry, StillOutcome::NotSecured(NoFrameReason::CaptureFailed));
                            return None;
                        }
                    }
                }
            }
        } else {
            None
        };

        entry.deliver_secured(DevelopEvent::Secured {
            facts: facts.clone(),
            raw: samples,
        });
        let deadline = self.clock.hardware_now() + Duration::from_millis(u64::from(self.config.target_timeout_ms));
        entry.stage = Stage::AwaitingTarget {
            deadline,
            inputs: DevelopInputs {
                payload: StillCapturePayload::Denoised(completed.cleaned),
                facts,
                params,
            },
        };
        Some(entry)
    }

    fn submit_next_denoise_step(
        &mut self,
        plan: &still_contract::plan::StillPlan,
        state: &mut DenoiseRunState,
        reset: DenoiseResetPolicy,
    ) -> Result<(), String> {
        let step_sequence = state.next_sequence;
        state.next_sequence = state.next_sequence.saturating_add(1);
        state.step_deadline =
            self.clock.hardware_now() + Duration::from_millis(u64::from(self.config.denoise.denoise_step_timeout_ms));

        if let Some(pred) = state.leases.predecessors.pop_front() {
            let Ok(pred_cache) = self.resolve_predecessor_params(plan, pred.passport(), state.white, state.gain) else {
                pred.release_unused();
                return Err("параметры ISP предшественника разбега не посчитаны".to_owned());
            };
            let Some(isp_params) = pred_cache.current() else {
                pred.release_unused();
                return Err("текущие параметры ISP предшественника отсутствуют".to_owned());
            };
            let Some(gpu) = self.gpu.as_mut() else {
                pred.release_unused();
                return Err("GPU снимков потерян".to_owned());
            };
            gpu.denoise_step_start(DenoiseStepInput {
                lease: pred,
                params: isp_params,
                mode: plan.denoise.mode,
                alignment: plan.denoise.alignment,
                layers: state.layers,
                strength: denoise_strength_of(plan.denoise.strength),
                kind: DenoiseStepKind::Runup,
                reset,
                step_sequence,
            })?;
            return Ok(());
        }

        let Some(chosen) = state.leases.chosen.take() else {
            return Err("внутренняя ошибка: выбранный кадр шумодава уже передан".to_owned());
        };
        let Some(isp_params) = state.params.current() else {
            chosen.release_unused();
            return Err("параметры ISP выбранного кадра отсутствуют".to_owned());
        };
        let is_flash = matches!(state.facts.choice, FrameChoice::FlashFrame { .. });
        let raw_capture = if is_flash
            || (state.facts.outputs.needs_raw_samples() && state.facts.outputs.dng_mode == DngOutputMode::Untouched)
        {
            FinalRawCaptureMode::CaptureUntouched
        } else {
            FinalRawCaptureMode::NotNeeded
        };
        let cleaned_dng_level_scale = match state.facts.dng_samples {
            DngSampleState::Cleaned { level_scale } => Some(level_scale),
            DngSampleState::Untouched => None,
        };
        let Some(gpu) = self.gpu.as_mut() else {
            chosen.release_unused();
            return Err("GPU снимков потерян".to_owned());
        };
        gpu.denoise_step_start(DenoiseStepInput {
            lease: chosen,
            params: isp_params,
            mode: plan.denoise.mode,
            alignment: plan.denoise.alignment,
            layers: state.layers,
            strength: denoise_strength_of(plan.denoise.strength),
            kind: DenoiseStepKind::Final {
                raw_capture,
                cleaned_dng_level_scale,
            },
            reset,
            step_sequence,
        })
    }

    fn resolve_predecessor_params(
        &mut self,
        plan: &still_contract::plan::StillPlan,
        passport: &camera_contract::frame_passport::RawFramePassport,
        fallback_white: isp_model::color::chromaticity::Chromaticity,
        fallback_gain: isp_model::exposure::ExposureGain,
    ) -> Result<IspParamsCache, ()> {
        let (white, gain) = match self.params_history.lookup(passport.sensor_timestamp, &passport.stream) {
            ParamsLookup::Own(found) | ParamsLookup::NearestOfSameStream { params: found, .. } => {
                (found.white, found.gain)
            }
            ParamsLookup::Missing => (fallback_white, fallback_gain),
        };
        let mut cache = IspParamsCache::for_demosaic(DemosaicMethod::Preview)
            .with_tone(self.tone)
            .with_tone_base_model(plan.tone_base)
            .with_lens_shading(lens_shading_control_of(plan.lens_shading))
            .with_look_model(Arc::clone(&self.look_model))
            .with_look(Arc::new(plan.look.clone()));
        let decision = cache.prepare_with_exposure_gain(passport, white, gain, DisplayGamut::Srgb);
        match decision.outcome {
            ParamsOutcome::Resolved | ParamsOutcome::Unchanged => Ok(cache),
            ParamsOutcome::ReusedAfterFailure(_) | ParamsOutcome::Unavailable(_) => Err(()),
        }
    }

    /// Оставляет непрерывный хвост совместимых предшественников (`старейший -> новейший`) и возвращает
    /// отброшенные более старые лизинги сразу обратно в кольцо.
    fn filter_compatible_predecessors(
        &self,
        mut predecessors: Vec<RawFrameLease>,
        chosen: &camera_contract::frame_passport::RawFramePassport,
    ) -> VecDeque<RawFrameLease> {
        let mut kept = VecDeque::new();
        while let Some(candidate) = predecessors.pop() {
            let p = candidate.passport();
            let same_stream =
                p.stream.camera == chosen.stream.camera && p.stream.valid_area == chosen.stream.valid_area;
            let has_details = p.capture.details().is_some();
            let noise_ready = matches!(
                resolve_noise_thresholds_with_table(self.denoise_noise_table.as_ref(), p),
                NoiseThresholds::Ready(_)
            );
            if same_stream && has_details && noise_ready {
                kept.push_front(candidate);
            } else {
                candidate.release_unused();
                break;
            }
        }
        release_leases(predecessors);
        kept
    }
}

fn release_leases(leases: Vec<RawFrameLease>) {
    for lease in leases {
        lease.release_unused();
    }
}

fn layer_from_toggle(toggle: StillDenoiseLayerToggle) -> LayerState {
    if toggle.is_on() {
        LayerState::Enabled
    } else {
        LayerState::Disabled
    }
}

const fn denoise_strength_of(strength: StillDenoiseStrength) -> DenoiseStrength {
    match strength {
        StillDenoiseStrength::Light => DenoiseStrength::Light,
        StillDenoiseStrength::Standard => DenoiseStrength::Standard,
        StillDenoiseStrength::Strong => DenoiseStrength::Strong,
    }
}

fn spatial_mode_of(mode: StillDenoiseMode) -> FusedSpatialMode {
    match mode {
        StillDenoiseMode::Off => FusedSpatialMode::Off,
        StillDenoiseMode::Bilateral5x5 => FusedSpatialMode::Bilateral5x5,
        StillDenoiseMode::ChromaOnlyHalfRes => FusedSpatialMode::ChromaOnlyHalfRes,
        StillDenoiseMode::Bilateral3x3 => FusedSpatialMode::Bilateral3x3,
        StillDenoiseMode::ChromaOnlyHalfRes3x3 => FusedSpatialMode::ChromaOnlyHalfRes3x3,
    }
}

/// Разрешает конкретный набор слоёв шумодава снимка из политики (`Auto`/`Manual`), сжатия серии и вспышки.
pub(super) fn resolve_still_layers(
    plan: &StillDenoisePlan,
    burst_compressed: bool,
    is_flash: bool,
) -> ActiveDenoiseLayers {
    if !plan.mode.is_enabled() {
        return ActiveDenoiseLayers::ALL_OFF;
    }
    match plan.policy {
        StillDenoisePolicy::Auto => {
            let temporal = if burst_compressed || is_flash {
                LayerState::Disabled
            } else {
                LayerState::Enabled
            };
            let alignment = if temporal == LayerState::Enabled && plan.alignment == StillDenoiseAlignment::GyroAndImage
            {
                LayerState::Enabled
            } else {
                LayerState::Disabled
            };
            ActiveDenoiseLayers {
                hot_pixels: LayerState::Enabled,
                temporal,
                alignment,
                spatial: spatial_mode_of(plan.mode),
            }
        }
        StillDenoisePolicy::Manual => {
            let temporal = if is_flash {
                LayerState::Disabled
            } else {
                layer_from_toggle(plan.temporal)
            };
            let alignment = if temporal == LayerState::Enabled && plan.alignment == StillDenoiseAlignment::GyroAndImage
            {
                LayerState::Enabled
            } else {
                LayerState::Disabled
            };
            let spatial = if plan.spatial.is_on() {
                spatial_mode_of(plan.mode)
            } else {
                FusedSpatialMode::Off
            };
            ActiveDenoiseLayers {
                hot_pixels: layer_from_toggle(plan.hot_pixels),
                temporal,
                alignment,
                spatial,
            }
        }
    }
}
