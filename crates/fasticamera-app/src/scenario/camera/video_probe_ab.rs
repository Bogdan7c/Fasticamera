//! Парный A/B-замер тока батареи и времени GPU для пробы видео 06a (`mode = "ab_power"`).
//!
//! Сравнивает базовый видоискатель 16:9@60 (`OFF`) с тем же потоком + записью HEVC+AAC в MP4
//! (`ON`, схема ABBA через [`AbPowerExperiment`]). При каждом переходе `ON -> OFF` и в конце
//! строго соблюдается порядок: сначала `Detach` поверхности у рендера (с подтверждением), затем
//! `VideoProbeSession::finish`, чтобы Vulkan swapchain не освобождал буферы поверх закрытой `Surface`.

use std::time::{Duration, Instant};

use crate::viewfinder_control::SCENARIO_VIDEO_COMMANDS_PER_TRANSITION;
use shell_contract::power::{BatterySample, PowerSampling};
use shell_contract::video_probe::{VideoProbeRecorderService, VideoProbeRuntimeState, VideoProbeSession};

use super::video_probe_report::{
    VideoProbeAbReport, cleanup_probe_file, cmd_total, probe_drops_total, scenario_video_fps,
};
use super::viewfinder_metrics::millis;
use crate::camera_presentation::CameraPresentation;
use crate::clock_offset::system_monotonic_now;
use crate::power_measurement::config::AbSettings;
use crate::power_measurement::{AbPowerExperiment, AbStep, Contribution, PowerSettings, StageSetting};
use crate::scenario::observing::{ScenarioContext, stage_fields};
use crate::video_probe_config::VideoProbeConfig;

/// Ограничение ожидания подтверждения `Attach`/`Detach` потоком рендера.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

/// Превращает сырые показания батареи в средний ток за одно окно (мА) только внутри `AbPowerExperiment`.
pub(super) struct VideoProbeAbRunner {
    probe_cfg: VideoProbeConfig,
    sampling: PowerSampling,
    experiment: AbPowerExperiment,
    samples: Vec<BatterySample>,
    attachment: EncoderAttachment,
    window_index: usize,
    active_stage: StageSetting,
    window_gpu: WindowGpuAccum,
    off_gpu_p50_ms: Vec<f64>,
    on_gpu_p50_ms: Vec<f64>,
    off_isp_p50_ms: Vec<f64>,
    on_isp_p50_ms: Vec<f64>,
    on_frames_composed: u64,
    on_drops_total: u64,
    baseline_composed: u64,
    baseline_drops: u64,
    run_counter: usize,
    run_error: Option<String>,
    pending_finish: bool,
}

#[derive(Default)]
struct WindowGpuAccum {
    last_frame_p50_ms: Option<f64>,
    last_isp_p50_ms: Option<f64>,
}

enum EncoderAttachment {
    Detached,
    Attaching {
        session: Box<dyn VideoProbeSession>,
        output_path: String,
        cmd_before: u64,
        started_at: Instant,
    },
    Attached {
        session: Box<dyn VideoProbeSession>,
        output_path: String,
    },
    Detaching {
        session: Box<dyn VideoProbeSession>,
        output_path: String,
        cmd_before: u64,
        started_at: Instant,
    },
}

pub(super) enum AbTickResult {
    Continue,
    Finished(Box<VideoProbeAbReport>),
}

impl VideoProbeAbRunner {
    /// Запускает опрос батареи и расписание ABBA на живом видоискателе.
    pub(super) fn start(
        context: &ScenarioContext<'_>,
        probe_cfg: &VideoProbeConfig,
        mut power_settings: PowerSettings,
    ) -> Result<Self, String> {
        let window = Duration::from_millis(probe_cfg.ab_window_ms);
        let scaled_warmup = power_settings.ab.warmup.min(window / 4);
        let scaled_grace = power_settings.ab.close_grace.min(window / 12);
        power_settings.ab = AbSettings {
            window,
            warmup: scaled_warmup,
            pairs: u32::try_from(probe_cfg.ab_pairs).unwrap_or(2),
            close_grace: scaled_grace,
        };
        let started_at = system_monotonic_now().map_err(|e| format!("CLOCK_MONOTONIC: {e}"))?;
        let sampling = context
            .services
            .power
            .start_sampling(power_settings.sampling)
            .map_err(|e| format!("опрос батареи не запущен: {e}"))?;
        Ok(Self {
            probe_cfg: probe_cfg.clone(),
            sampling,
            experiment: AbPowerExperiment::new(&power_settings, started_at),
            samples: Vec::new(),
            attachment: EncoderAttachment::Detached,
            window_index: usize::MAX,
            active_stage: StageSetting::Off,
            window_gpu: WindowGpuAccum::default(),
            off_gpu_p50_ms: Vec::new(),
            on_gpu_p50_ms: Vec::new(),
            off_isp_p50_ms: Vec::new(),
            on_isp_p50_ms: Vec::new(),
            on_frames_composed: 0,
            on_drops_total: 0,
            baseline_composed: 0,
            baseline_drops: 0,
            run_counter: 0,
            run_error: None,
            pending_finish: false,
        })
    }

    /// Один тик замера A/B: продвигает вложение кодера, собирает показания батареи и GPU.
    pub(super) fn tick(
        &mut self,
        context: &mut ScenarioContext<'_>,
        service: &dyn VideoProbeRecorderService,
        presentation: &CameraPresentation,
    ) -> AbTickResult {
        if let Some(error) = self.advance_attachment(context, presentation) {
            self.run_error = Some(error);
            self.pending_finish = true;
        }
        if self.pending_finish {
            return self.try_finish(context, presentation);
        }

        self.samples.clear();
        self.sampling.drain_samples(&mut self.samples);
        let now_mono = match system_monotonic_now() {
            Ok(now) => now,
            Err(error) => {
                self.run_error = Some(format!("CLOCK_MONOTONIC: {error}"));
                self.pending_finish = true;
                return self.try_finish(context, presentation);
            }
        };

        match self.experiment.on_tick(now_mono, &self.samples) {
            AbStep::Measure { stage, window } => {
                if self.window_index != window.index {
                    if self.window_index != usize::MAX {
                        self.close_window_gpu(presentation);
                    }
                    self.window_index = window.index;
                    self.active_stage = stage;
                    self.window_gpu = WindowGpuAccum::default();
                    if let Some(vf) = &presentation.viewfinder {
                        self.baseline_composed = vf.video_probe.frames_composed;
                        self.baseline_drops = probe_drops_total(&vf.video_probe);
                    }
                    context.emit_stage(
                        "ab_window",
                        stage_fields([
                            ("index", window.index.into()),
                            ("pair", window.pair.into()),
                            ("stage", if stage == StageSetting::On { "on" } else { "off" }.into()),
                        ]),
                    );
                }
                if !window.warming_up
                    && let Some(vf) = &presentation.viewfinder
                {
                    self.window_gpu.last_frame_p50_ms = vf.gpu_time.frame_total.as_ref().map(|g| millis(g.p50));
                    self.window_gpu.last_isp_p50_ms = vf.gpu_time.isp_dispatch.as_ref().map(|g| millis(g.p50));
                }
                self.sync_stage_to_desired(context, service, presentation, stage);
                AbTickResult::Continue
            }
            AbStep::Finished => {
                if self.window_index != usize::MAX {
                    self.close_window_gpu(presentation);
                }
                self.pending_finish = true;
                self.try_finish(context, presentation)
            }
        }
    }

    fn close_window_gpu(&mut self, presentation: &CameraPresentation) {
        if let Some(ms) = self.window_gpu.last_frame_p50_ms {
            match self.active_stage {
                StageSetting::Off => self.off_gpu_p50_ms.push(ms),
                StageSetting::On => self.on_gpu_p50_ms.push(ms),
            }
        }
        if let Some(ms) = self.window_gpu.last_isp_p50_ms {
            match self.active_stage {
                StageSetting::Off => self.off_isp_p50_ms.push(ms),
                StageSetting::On => self.on_isp_p50_ms.push(ms),
            }
        }
        if self.active_stage == StageSetting::On
            && let Some(vf) = &presentation.viewfinder
        {
            self.on_frames_composed += vf.video_probe.frames_composed.saturating_sub(self.baseline_composed);
            self.on_drops_total += probe_drops_total(&vf.video_probe).saturating_sub(self.baseline_drops);
        }
    }

    fn sync_stage_to_desired(
        &mut self,
        context: &ScenarioContext<'_>,
        service: &dyn VideoProbeRecorderService,
        presentation: &CameraPresentation,
        desired: StageSetting,
    ) {
        match (desired, &self.attachment) {
            (StageSetting::On, EncoderAttachment::Detached) => {
                self.run_counter += 1;
                let tag = format!("ab_on_{}", self.run_counter);
                let spec = match self.probe_cfg.build_spec(&tag) {
                    Ok(spec) => spec,
                    Err(err) => {
                        self.run_error = Some(err);
                        self.pending_finish = true;
                        return;
                    }
                };
                match service.open(&spec) {
                    Ok(mut session) => {
                        let Some(surface) = session.take_input_surface() else {
                            session.abort();
                            self.run_error = Some("сессия видеопробы не выдала входную Surface".to_owned());
                            self.pending_finish = true;
                            return;
                        };
                        let cmd_before = cmd_total(&presentation.video_probe_commands);
                        let Some(spec_fps) = scenario_video_fps(self.probe_cfg.fps) else {
                            session.abort();
                            self.run_error = Some(format!(
                                "частота {} к/с не поддерживается видеопутём",
                                self.probe_cfg.fps
                            ));
                            self.pending_finish = true;
                            return;
                        };
                        let arm_spec = render_loop::viewfinder::VideoArmSpec {
                            target_extent: self.probe_cfg.target_extent(),
                            source_frame: video_contract::VideoSourceFrame::MatchesFile,
                            fps: spec_fps,
                            color_mode: self.probe_cfg.format.render_color_mode(),
                            chain_mode: self.probe_cfg.chain_mode,
                            stab_margin_cells: render_loop::viewfinder::StabilizationMarginCells {
                                width: self.probe_cfg.stab_margin_cells[0],
                                height: self.probe_cfg.stab_margin_cells[1],
                            },
                            stabilization: render_loop::viewfinder::StabilizationRequest::Off,
                            dual_cam: render_loop::viewfinder::DualCamArm::Off,
                            framing: video_stabilization::FramingPolicy::FullFieldOfView,
                        };
                        let delivery = context.gpu.attach_video_probe_for_scenario(arm_spec, surface);
                        if !delivery.is_delivered() {
                            session.abort();
                            self.run_error = Some(format!("Attach не доставлен рендеру: {delivery:?}"));
                            self.pending_finish = true;
                            return;
                        }
                        self.attachment = EncoderAttachment::Attaching {
                            session,
                            output_path: spec.output_path,
                            // Переход — две команды (`Arm` + `AttachEncoder`): ждём вторую.
                            cmd_before: cmd_before + SCENARIO_VIDEO_COMMANDS_PER_TRANSITION - 1,
                            started_at: context.now,
                        };
                    }
                    Err(failure) => {
                        self.run_error = Some(format!("open() в A/B окне ON отказал: {failure:?}"));
                        self.pending_finish = true;
                    }
                }
            }
            (StageSetting::Off, EncoderAttachment::Attached { .. }) => {
                self.begin_detach(context, presentation);
            }
            _ => {}
        }
    }

    fn begin_detach(&mut self, context: &ScenarioContext<'_>, presentation: &CameraPresentation) {
        let prev = std::mem::replace(&mut self.attachment, EncoderAttachment::Detached);
        match prev {
            EncoderAttachment::Attached { session, output_path }
            | EncoderAttachment::Attaching {
                session, output_path, ..
            } => {
                // Переход — две команды (`DetachEncoder` + `Disarm`): ждём вторую.
                let cmd_before =
                    cmd_total(&presentation.video_probe_commands) + SCENARIO_VIDEO_COMMANDS_PER_TRANSITION - 1;
                let _ = context.gpu.detach_video_probe_for_scenario();
                self.attachment = EncoderAttachment::Detaching {
                    session,
                    output_path,
                    cmd_before,
                    started_at: context.now,
                };
            }
            other => self.attachment = other,
        }
    }

    fn advance_attachment(
        &mut self,
        context: &ScenarioContext<'_>,
        presentation: &CameraPresentation,
    ) -> Option<String> {
        let prev = std::mem::replace(&mut self.attachment, EncoderAttachment::Detached);
        match prev {
            EncoderAttachment::Detached => None,
            EncoderAttachment::Attaching {
                session,
                output_path,
                cmd_before,
                started_at,
            } => {
                if cmd_total(&presentation.video_probe_commands) > cmd_before {
                    match &presentation.video_probe_commands.last {
                        Some(rec) if rec.outcome == render_loop::viewfinder::VideoProbeCommandOutcome::Applied => {
                            self.attachment = EncoderAttachment::Attached { session, output_path };
                            None
                        }
                        other => {
                            session.abort();
                            cleanup_probe_file(Some(&output_path), self.probe_cfg.keep_file);
                            Some(format!("Attach отклонён рендером: {other:?}"))
                        }
                    }
                } else if context.now.saturating_duration_since(started_at) > COMMAND_TIMEOUT {
                    let _ = context.gpu.detach_video_probe_for_scenario();
                    session.abort();
                    cleanup_probe_file(Some(&output_path), self.probe_cfg.keep_file);
                    Some("таймаут подтверждения Attach потоком рендера".to_owned())
                } else {
                    self.attachment = EncoderAttachment::Attaching {
                        session,
                        output_path,
                        cmd_before,
                        started_at,
                    };
                    None
                }
            }
            EncoderAttachment::Attached { session, output_path } => {
                if let VideoProbeRuntimeState::Failed(failure) = session.poll_state() {
                    self.attachment = EncoderAttachment::Attached { session, output_path };
                    self.begin_detach(context, presentation);
                    return Some(format!("сбой кодера в A/B окне ON: {failure:?}"));
                }
                self.attachment = EncoderAttachment::Attached { session, output_path };
                None
            }
            EncoderAttachment::Detaching {
                session,
                output_path,
                cmd_before,
                started_at,
            } => {
                if cmd_total(&presentation.video_probe_commands) > cmd_before
                    || context.now.saturating_duration_since(started_at) > COMMAND_TIMEOUT
                {
                    let res = session.finish(Duration::from_secs(10));
                    cleanup_probe_file(Some(&output_path), self.probe_cfg.keep_file);
                    res.err().map(|e| format!("ошибка finish() в A/B окне: {e:?}"))
                } else {
                    self.attachment = EncoderAttachment::Detaching {
                        session,
                        output_path,
                        cmd_before,
                        started_at,
                    };
                    None
                }
            }
        }
    }

    fn try_finish(&mut self, context: &ScenarioContext<'_>, presentation: &CameraPresentation) -> AbTickResult {
        if !matches!(self.attachment, EncoderAttachment::Detached) {
            if !matches!(self.attachment, EncoderAttachment::Detaching { .. }) {
                self.begin_detach(context, presentation);
            }
            return AbTickResult::Continue;
        }
        let Some(report) = self.experiment.report() else {
            return AbTickResult::Finished(Box::new(VideoProbeAbReport {
                pairs_completed: 0,
                verdict: "incomplete",
                contribution_ma: None,
                spread_ma: None,
                off_mean_ma: None,
                on_mean_ma: None,
                off_gpu_frame_p50_ms: mean_slice(&self.off_gpu_p50_ms),
                on_gpu_frame_p50_ms: mean_slice(&self.on_gpu_p50_ms),
                off_isp_p50_ms: mean_slice(&self.off_isp_p50_ms),
                on_isp_p50_ms: mean_slice(&self.on_isp_p50_ms),
                on_frames_composed: self.on_frames_composed,
                on_drops_total: self.on_drops_total,
                rejection: None,
                run_error: self
                    .run_error
                    .clone()
                    .or_else(|| Some("A/B эксперимент завершился без отчёта".to_owned())),
            }));
        };
        let off_mean_ma = mean_stage_ma(&report.windows, StageSetting::Off);
        let on_mean_ma = mean_stage_ma(&report.windows, StageSetting::On);
        let (verdict, contribution_ma, spread_ma, rejection) = match report.contribution {
            Contribution::Measured {
                mean_delta_ma,
                spread_ma,
            } => ("measured", Some(mean_delta_ma), Some(spread_ma), None),
            Contribution::Indistinguishable { spread_ma } => ("indistinguishable", None, Some(spread_ma), None),
            Contribution::Rejected { reason } => ("rejected", None, None, Some(reason)),
        };
        AbTickResult::Finished(Box::new(VideoProbeAbReport {
            pairs_completed: report.pairs.len(),
            verdict,
            contribution_ma,
            spread_ma,
            off_mean_ma,
            on_mean_ma,
            off_gpu_frame_p50_ms: mean_slice(&self.off_gpu_p50_ms),
            on_gpu_frame_p50_ms: mean_slice(&self.on_gpu_p50_ms),
            off_isp_p50_ms: mean_slice(&self.off_isp_p50_ms),
            on_isp_p50_ms: mean_slice(&self.on_isp_p50_ms),
            on_frames_composed: self.on_frames_composed,
            on_drops_total: self.on_drops_total,
            rejection,
            run_error: self.run_error.clone(),
        }))
    }

    /// Аварийный сброс активной сессии при досрочном завершении/вытеснении сценария.
    pub(super) fn force_abort(self) {
        match self.attachment {
            EncoderAttachment::Attached { session, output_path }
            | EncoderAttachment::Attaching {
                session, output_path, ..
            }
            | EncoderAttachment::Detaching {
                session, output_path, ..
            } => {
                session.abort();
                cleanup_probe_file(Some(&output_path), false);
            }
            EncoderAttachment::Detached => {}
        }
    }
}

fn mean_stage_ma(
    windows: &[crate::power_measurement::ab_experiment::WindowReport],
    stage: StageSetting,
) -> Option<f64> {
    let vals: Vec<f64> = windows
        .iter()
        .filter(|w| w.stage == stage)
        .map(|w| w.measurement.mean_discharge_ma)
        .collect();
    mean_slice(&vals)
}

fn mean_slice(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    Some(values.iter().sum::<f64>() / (values.len() as f64))
}
