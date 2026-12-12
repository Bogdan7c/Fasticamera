//! Старт записи [`ProductVideoRecorder`] поверх взведённого видеопути (D1, пакет P2).
//!
//! Три входа, один путь подключения кодера ([`ProductVideoRecorder::attach_recording`]):
//! * [`ProductVideoRecorder::start_on_armed_preview`] — продукт, режим `VIDEO`: превью уже взведено, старт только
//!   подключает кодер. НОЛЬ команд перенастройки камеры; не взведено или формат не совпал — типизированный отказ.
//! * [`ProductVideoRecorder::start_one_shot`] — разовая запись (QuickTake из `PHOTO`): взвод и подключение одним
//!   шагом, взвод снимается вместе со стопом.
//! * [`ProductVideoRecorder::start`] / [`ProductVideoRecorder::start_with_mp4_muxer`] /
//!   [`ProductVideoRecorder::try_start_with_mp4_muxer`] — сценарии и стенды: разовая запись в видеорежиме камеры.

use camera_contract::flash::VideoRecordingActivity;
use camera_contract::ids::LensFacing;
use frame_journal::record::{ActionRecord, EventRecord};
use render_loop::viewfinder::{
    DualCamRenderConfig, EncoderAttachRequest, EncoderFormat, RecordBoundary, VideoProbeChainMode, VideoProbeCommand,
    VideoProbeCommandKind, VideoProbeCommandOutcome, VideoProbeTargetExtent,
};
use settings_contract::VideoRecordSoundSetting;
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, Mp4MuxerBackend, ResolvedVideoProfile, StorageDestination,
    VideoStopReason,
};
use video_stabilization::VideoOrientationHint;

use super::arming::ArmedFormatCheck;
use super::arming_plan::{ArmLifetime, CameraSetup, DualCamRequest, VideoArmRequest, color_mode_of};
use super::render_confirm::{
    RenderCommandConfirmation, UnattributedVerdict, await_command, judge_unattributed, mark_command_log,
    observed_video_path_phase as source_phase,
};
use super::service::{ProductVideoRecorder, log_camera_send};
use super::start_failure::VideoStartFailure;
use crate::gpu_services::RenderObservation;
use crate::viewfinder_control::ControlDelivery;

const LOG_TARGET: &str = "fasticamera::video_recording";
/// Сколько ждать итога `AttachEncoder` от рендера. Цель кодера (swapchain 4K) строится на служебном потоке рендера:
/// на телефоне это 0,1-0,9 с. Итог приходит собственной записью журнала (`attach_completions`), чужие ответы за это
/// время его не подменяют. Опоздавшее подключение после срока откатывается приложением (кодер закрыт).
const ATTACH_CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Сколько ждать финализации кодера, открытого зря (рендер не принял поверхность).
const ROLLBACK_FINALIZE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Параметры файла для старта (носитель, звук, муксер, ориентация).
#[derive(Debug, Clone)]
pub struct RecordingStartParams {
    pub destination: StorageDestination,
    pub warning_threshold: LowSpaceWarningThreshold,
    /// Угол контейнера MP4/MOV (`0 | 90 | 180 | 270`).
    pub orientation_hint_degrees: u16,
    pub audio_config: AudioRecordingConfig,
    pub mp4_muxer: Mp4MuxerBackend,
    /// Явный путь файла (сценарии); `None` — по носителю.
    pub target_override: Option<VideoOutputTarget>,
}

/// Формат кодера, который откроется под этот профиль.
pub fn encoder_format_of(profile: &ResolvedVideoProfile) -> EncoderFormat {
    let (width, height) = profile.resolution.dimensions();
    EncoderFormat {
        extent: VideoProbeTargetExtent { width, height },
        color_mode: color_mode_of(profile.color),
        fps: profile.capture_fps,
    }
}

impl ProductVideoRecorder {
    /// Продуктовый старт в режиме `VIDEO`: только подключение кодера к уже взведённому превью.
    pub fn start_on_armed_preview(
        &mut self,
        profile: &ResolvedVideoProfile,
        params: RecordingStartParams,
    ) -> Result<(), VideoStartFailure> {
        if self.is_recording_active() {
            return Err(VideoStartFailure::NotIdle);
        }
        // Журнал записи открывается ДО проверки носителя и кодера: сбой старта тоже должен остаться в нём (FR3).
        let params = self.open_recording_journal(profile, params);
        let started = self.start_on_armed_preview_checked(profile, params);
        self.close_journal_after_failed_start(&started);
        started
    }

    fn start_on_armed_preview_checked(
        &mut self,
        profile: &ResolvedVideoProfile,
        params: RecordingStartParams,
    ) -> Result<(), VideoStartFailure> {
        // Сначала взвод: перенастраивать камеру на нажатии нельзя, поэтому несоответствие — честный отказ ДО
        // носителя, звука и кодера.
        let lifetime = self.armed_lifetime_for(profile)?;
        let budget = self.preflight_storage(profile, &params)?;
        self.attach_preflighted(profile, params, budget, lifetime)
    }

    /// Разовая запись: взвод по `arm` и подключение кодера одним шагом; взвод снимется вместе со стопом.
    pub fn start_one_shot(
        &mut self,
        arm: &VideoArmRequest,
        params: RecordingStartParams,
    ) -> Result<(), VideoStartFailure> {
        if self.is_recording_active() {
            return Err(VideoStartFailure::NotIdle);
        }
        // Журнал записи открывается ДО взвода и проверки носителя: отказ взвода тоже должен остаться в нём (FR3).
        let params = self.open_recording_journal(&arm.profile, params);
        let started = self.start_one_shot_checked(arm, params);
        self.close_journal_after_failed_start(&started);
        started
    }

    fn start_one_shot_checked(
        &mut self,
        arm: &VideoArmRequest,
        params: RecordingStartParams,
    ) -> Result<(), VideoStartFailure> {
        let request = VideoArmRequest {
            lifetime: ArmLifetime::UntilRecordingStops,
            ..arm.clone()
        };
        // Носитель — до взвода: отказ по USB/месту не должен даже на миг переключать превью на видеоцепочку.
        let budget = self.preflight_storage(&request.profile, &params)?;
        self.arm_path(&request)
            .map_err(|failure| VideoStartFailure::PreviewArmFailed {
                detail: failure.to_string(),
            })?;
        let started = self
            .armed_lifetime_for(&request.profile)
            .and_then(|lifetime| self.attach_preflighted(&request.profile, params, budget, lifetime));
        if started.is_err() {
            // Запись не пошла — разовый взвод не нужен: возвращаем превью фото.
            self.disarm_path().log_if_incomplete("отказ старта разовой записи");
        }
        started
    }

    /// Сценарии и стенды: разовая запись в видеорежиме камеры (взвод под профиль + кодер).
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        orientation_hint_degrees: u16,
        audio_config: AudioRecordingConfig,
        chain_mode: VideoProbeChainMode,
        target_override: Option<VideoOutputTarget>,
    ) -> Result<(), String> {
        self.start_with_mp4_muxer(
            profile,
            destination,
            warning_threshold,
            orientation_hint_degrees,
            audio_config,
            chain_mode,
            Mp4MuxerBackend::SystemMediaMuxer,
            target_override,
        )
    }

    /// Сценарии: разовая запись с явным муксером `.mp4` (`VD22`); причина отказа — строкой.
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_mp4_muxer(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        orientation_hint_degrees: u16,
        audio_config: AudioRecordingConfig,
        chain_mode: VideoProbeChainMode,
        mp4_muxer: Mp4MuxerBackend,
        target_override: Option<VideoOutputTarget>,
    ) -> Result<(), String> {
        self.try_start_with_mp4_muxer(
            profile,
            destination,
            warning_threshold,
            orientation_hint_degrees,
            audio_config,
            chain_mode,
            mp4_muxer,
            target_override,
        )
        .map_err(|failure| failure.to_string())
    }

    /// Сценарии: разовая запись в видеорежиме камеры с типизированной причиной отказа.
    #[allow(clippy::too_many_arguments)]
    pub fn try_start_with_mp4_muxer(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        orientation_hint_degrees: u16,
        audio_config: AudioRecordingConfig,
        chain_mode: VideoProbeChainMode,
        mp4_muxer: Mp4MuxerBackend,
        target_override: Option<VideoOutputTarget>,
    ) -> Result<(), VideoStartFailure> {
        let arm = self.scenario_arm_request(profile, orientation_hint_degrees, chain_mode);
        self.start_one_shot(
            &arm,
            RecordingStartParams {
                destination,
                warning_threshold,
                orientation_hint_degrees,
                audio_config,
                mp4_muxer,
                target_override,
            },
        )
    }

    /// Взвод разовой записи сценария: видеорежим камеры, `Dual-Cam` — по профилю.
    fn scenario_arm_request(
        &self,
        profile: &ResolvedVideoProfile,
        orientation_hint_degrees: u16,
        chain_mode: VideoProbeChainMode,
    ) -> VideoArmRequest {
        VideoArmRequest {
            profile: profile.clone(),
            stabilization: self.stabilization_settings,
            orientation: VideoOrientationHint::from_degrees_cw(orientation_hint_degrees),
            facing: LensFacing::Back,
            dual_cam: if profile.dual_cam.is_enabled() {
                // Начальная геометрия карточки — та, что сценарий задал заранее (`enable_dual_cam`); иначе умолчание.
                let geometry = self.scenario_dual_cam;
                DualCamRequest::RearPlusFront(DualCamRenderConfig {
                    enabled: true,
                    pip: geometry.map(|geometry| geometry.pip).unwrap_or_default(),
                    mirror_front_in_output: geometry.is_some_and(|geometry| geometry.mirror_front_in_output),
                })
            } else {
                DualCamRequest::Off
            },
            chain_mode,
            source_frame: video_contract::VideoSourceFrame::MatchesFile,
            setup: CameraSetup::VideoMode,
            lifetime: ArmLifetime::UntilRecordingStops,
        }
    }

    /// Совпадает ли взведённый путь с кодером этого профиля (и сколько живёт взвод).
    fn armed_lifetime_for(&self, profile: &ResolvedVideoProfile) -> Result<ArmLifetime, VideoStartFailure> {
        let expected = encoder_format_of(profile);
        match self.arming.check_encoder_format(expected) {
            ArmedFormatCheck::Matches(lifetime) => Ok(lifetime),
            ArmedFormatCheck::NotArmed => Err(VideoStartFailure::PreviewNotArmed),
            ArmedFormatCheck::Mismatch { armed } => Err(VideoStartFailure::PreviewSpecMismatch {
                detail: format!("взведено {armed:?}, кодер ждёт {expected:?}"),
            }),
        }
    }

    /// Проверка носителя и резерва места (тот же вердикт, что у фоновой проверки) — до звука и кодера.
    fn preflight_storage(
        &mut self,
        profile: &ResolvedVideoProfile,
        params: &RecordingStartParams,
    ) -> Result<video_output::RecordingSpaceBudget, VideoStartFailure> {
        self.interrupt_signal.clear();
        self.coordinator
            .preflight_start(
                profile,
                &params.destination,
                params.warning_threshold,
                &params.audio_config,
            )
            .map_err(VideoStartFailure::from_preflight)
    }

    /// Звук старта → кодер → `AttachEncoder` к взведённому пути (носитель уже проверен).
    fn attach_preflighted(
        &mut self,
        profile: &ResolvedVideoProfile,
        params: RecordingStartParams,
        budget: video_output::RecordingSpaceBudget,
        lifetime: ArmLifetime,
    ) -> Result<(), VideoStartFailure> {
        let expected = encoder_format_of(profile);
        self.encoder_port.set_next_target_override(params.target_override);
        if self.record_sound == VideoRecordSoundSetting::On {
            let _ = self.shutter_sound.play_video_start_sound();
        }
        // Одно значение на два адресата: контейнер файла получает градусы, «верх» стабилизатора рендера замораживается
        // тем же значением (`file_orientation`), поэтому картинка файла и его метатег не могут разойтись.
        let container_orientation_degrees = params.orientation_hint_degrees;
        let file_orientation = VideoOrientationHint::from_degrees_cw(container_orientation_degrees);
        let surface = match self.coordinator.start_preflighted(
            profile,
            params.destination,
            container_orientation_degrees,
            params.audio_config,
            params.mp4_muxer,
            budget,
        ) {
            Ok(surface) => surface,
            Err(err) => {
                self.encoder_port.set_next_target_override(None);
                return Err(VideoStartFailure::from_encoder_start(err));
            }
        };
        // Активность записи держит только защёлку `Torch Auto` и `Lock Camera` (D1 §2); картинку не трогает.
        if let Some(camera) = self.camera() {
            log_camera_send(
                "set_video_recording_activity",
                camera.set_video_recording_activity(VideoRecordingActivity::Active),
            );
            log_camera_send(
                "set_video_lens_lock",
                camera.set_video_lens_lock(self.lock_camera_policy()),
            );
        }
        let starts_at = RecordBoundary::at(self.clock.now_boottime());
        if let Err(failure) = self.send_attach(EncoderAttachRequest {
            surface,
            expected,
            starts_at,
            file_orientation,
        }) {
            self.roll_back_encoder(&failure);
            return Err(failure);
        }
        self.journal.action(ActionRecord::RecordStart {
            boundary_ns: Some(starts_at.as_nanos()),
        });
        // Рендер заморозил «верх» ориентацией файла: именно она теперь у него, а поворот в записи он отложит до стопа.
        self.note_orientation_frozen_by_encoder(file_orientation);
        self.begin_encoder_loss_watch();
        self.active_extent = Some((expected.extent.width, expected.extent.height));
        self.active_orientation_degrees = u32::from(container_orientation_degrees);
        self.recording_arm_lifetime = Some(lifetime);
        Ok(())
    }

    /// Включает надзор за потерей кодера: отсчёт от текущего счётчика потерь рендера (статуса нет — с нуля).
    fn begin_encoder_loss_watch(&mut self) {
        let observation = self.render_status.as_deref().map(|source| source.observe());
        let probe = match &observation {
            Some(RenderObservation::Live { status, .. }) => status
                .backend
                .viewfinder
                .as_ref()
                .map(|viewfinder| &viewfinder.video_probe),
            Some(RenderObservation::Unavailable { .. }) | None => None,
        };
        self.loss_watch.begin(probe);
    }

    /// Отдаёт поверхность кодера рендеру и ждёт его итога (если есть статус).
    fn send_attach(&self, request: EncoderAttachRequest) -> Result<(), VideoStartFailure> {
        let mark = self.render_status.as_deref().and_then(mark_command_log);
        let delivery = self.render.video_probe(VideoProbeCommand::AttachEncoder(request));
        if !matches!(delivery, ControlDelivery::Delivered) {
            return Err(VideoStartFailure::PreviewChainRejected {
                detail: format!("{delivery:?}"),
            });
        }
        let Some(source) = self.render_status.as_deref() else {
            return Ok(());
        };
        match await_command(
            source,
            mark,
            VideoProbeCommandKind::AttachEncoder,
            ATTACH_CONFIRM_TIMEOUT,
        ) {
            RenderCommandConfirmation::Handled(VideoProbeCommandOutcome::Applied) => Ok(()),
            RenderCommandConfirmation::Handled(VideoProbeCommandOutcome::SpecMismatch(mismatch)) => {
                Err(VideoStartFailure::PreviewSpecMismatch {
                    detail: format!("{mismatch:?}"),
                })
            }
            RenderCommandConfirmation::Handled(other) => Err(VideoStartFailure::PreviewChainRejected {
                detail: format!("{other:?}"),
            }),
            RenderCommandConfirmation::TimedOut => {
                self.journal.event(EventRecord::AttachTimeout);
                self.cancel_late_attach();
                Err(VideoStartFailure::PreviewChainRejected {
                    detail: "рендер не подключил кодер за срок".to_owned(),
                })
            }
            RenderCommandConfirmation::Unattributed => {
                // Итог команды в журнале вытеснила другая: судим по наблюдаемой фазе пути, а не принимаем на веру.
                let phase = source_phase(source);
                match judge_unattributed(VideoProbeCommandKind::AttachEncoder, phase) {
                    UnattributedVerdict::EffectVisible => Ok(()),
                    UnattributedVerdict::EffectMissing => Err(VideoStartFailure::PreviewChainRejected {
                        detail: format!("итог подключения кодера вытеснен другой командой, путь не пишет ({phase:?})"),
                    }),
                    UnattributedVerdict::CannotTell => {
                        tracing::warn!(target: LOG_TARGET, "кодер доставлен рендеру, итог не подтверждён (фазы пути нет)");
                        Ok(())
                    }
                }
            }
            RenderCommandConfirmation::StatusUnavailable => {
                tracing::warn!(target: LOG_TARGET, "кодер доставлен рендеру, статуса рендера нет");
                Ok(())
            }
        }
    }

    /// Рендер не ответил на подключение за срок, а его цель кодера может ещё строиться на служебном потоке (горячий
    /// телефон, медленный драйвер). Откат закрывает кодер, поэтому подключение нужно отменить: иначе рендер достроит
    /// цель, привяжет её к закрытой `Surface` и останется в `Recording`, а следующий старт получит `AlreadyAttached`.
    /// `DetachEncoder` отменяет подключение в полёте (или штатно закрывает уже установленное). Граница — «сейчас».
    fn cancel_late_attach(&self) {
        let ends_at = RecordBoundary::at(self.clock.now_boottime());
        let delivery = self.render.video_probe(VideoProbeCommand::DetachEncoder { ends_at });
        if !matches!(delivery, ControlDelivery::Delivered) {
            tracing::error!(target: LOG_TARGET, ?delivery, "опоздавшее подключение кодера не отменено: рендер не принял команду");
        }
    }

    /// Кодер открыт, а рендер его не принял: файл закрывается, камера возвращается в «не пишем».
    fn roll_back_encoder(&mut self, failure: &VideoStartFailure) {
        if let Err(error) = self.coordinator.finalize_after_render_detach(
            VideoStopReason::CameraStreamError {
                detail: format!("рендер не принял поверхность кодера: {failure}"),
            },
            ROLLBACK_FINALIZE_TIMEOUT,
        ) {
            tracing::error!(target: LOG_TARGET, %error, "откат кодера после отказа рендера не удался");
        }
        if let Some(camera) = self.camera() {
            log_camera_send(
                "set_video_lens_lock",
                camera.set_video_lens_lock(camera_contract::zoom::VideoLensLockPolicy::Unlocked),
            );
            log_camera_send(
                "set_video_recording_activity",
                camera.set_video_recording_activity(VideoRecordingActivity::Inactive),
            );
        }
    }
}
