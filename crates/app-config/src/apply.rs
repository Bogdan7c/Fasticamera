//! Применение одного изменения к значениям настроек (чистая функция, без ввода-вывода).

use settings_contract::{
    AppSettings, RejectionReason, SettingChange, SettingRejected, StabilizationUnavailable, TimerSlots,
    VideoQuickChoice,
};

/// Изменилось ли что-то после применения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyEffect {
    /// Значение стало другим.
    Changed,
    /// Значение уже было таким.
    Unchanged,
}

/// Записывает значение в поле и говорит, изменилось ли оно.
fn assign<T: PartialEq>(slot: &mut T, value: T) -> ApplyEffect {
    if *slot == value {
        ApplyEffect::Unchanged
    } else {
        *slot = value;
        ApplyEffect::Changed
    }
}

/// Меняет настройки правилом владельца (`AppSettings::choose_*`) и говорит, изменилось ли что-то.
///
/// Правила видео трогают несколько полей сразу (умолчание + живое значение, стандарт HDR в двух местах,
/// качество звука), поэтому сравниваем всю группу до и после.
fn change_with(settings: &mut AppSettings, rule: impl FnOnce(&mut AppSettings)) -> ApplyEffect {
    let before = settings.clone();
    rule(settings);
    if *settings == before {
        ApplyEffect::Unchanged
    } else {
        ApplyEffect::Changed
    }
}

/// Отказ владельца, если выбор недоступен на формате записи (`Horizon` в `4K` выше `30 к/с`): значение не
/// трогается, причина идёт экрану типом. Недоступность считает владелец значений (`AppSettings`), не этот модуль.
fn refuse_if_unavailable(
    change: SettingChange,
    unavailability: Option<StabilizationUnavailable>,
) -> Result<(), SettingRejected> {
    match unavailability {
        Some(reason) => Err(SettingRejected {
            item: change.item(),
            reason: RejectionReason::StabilizationUnavailable(reason),
        }),
        None => Ok(()),
    }
}

/// Применяет изменение. Отвергнутое изменение настройки не трогает.
pub(crate) fn apply_change(settings: &mut AppSettings, change: SettingChange) -> Result<ApplyEffect, SettingRejected> {
    Ok(match change {
        SettingChange::PhotoFormat(value) => assign(&mut settings.photo.format, value),
        SettingChange::DngMode(value) => assign(&mut settings.photo.dng_mode, value),
        SettingChange::HeifQuality(value) => assign(&mut settings.photo.heif_quality, value),
        SettingChange::MirrorFront(value) => assign(&mut settings.photo.mirror_front, value),
        SettingChange::Flicker(value) => assign(&mut settings.exposure.flicker, value),
        SettingChange::EvStep(value) => assign(&mut settings.exposure.ev_step, value),
        SettingChange::EvRange(value) => assign(&mut settings.exposure.ev_range, value),
        SettingChange::LowLightPriority(value) => assign(&mut settings.exposure.low_light_priority, value),
        SettingChange::LowLightIsoThreshold(value) => assign(&mut settings.exposure.low_light_iso_threshold, value),
        SettingChange::LowLightMaxShutter(value) => assign(&mut settings.exposure.low_light_max_shutter, value),
        SettingChange::WhiteOnReturn(value) => assign(&mut settings.white.on_return, value),
        SettingChange::WhiteFollowSpeed(value) => assign(&mut settings.white.follow_speed, value),
        SettingChange::WhiteButtonSide(value) => assign(&mut settings.white.button_side, value),
        SettingChange::StartupPreset(value) => assign(&mut settings.look.startup, value),
        SettingChange::TimerSlots(draft) => {
            let slots = TimerSlots::try_from(draft).map_err(|_| SettingRejected {
                item: change.item(),
                reason: RejectionReason::TimerSlotsNotIncreasing,
            })?;
            assign(&mut settings.timer, slots)
        }
        SettingChange::PreserveAspect(value) => assign(&mut settings.preserve.aspect, value),
        SettingChange::PreserveRaw(value) => assign(&mut settings.preserve.raw, value),
        SettingChange::PreserveExposure(value) => assign(&mut settings.preserve.exposure, value),
        SettingChange::PreserveVideoFormat(value) => assign(&mut settings.preserve.video_format, value),
        SettingChange::PreserveVideoColor(value) => assign(&mut settings.preserve.video_color, value),
        SettingChange::PreserveVideoStabilization(value) => assign(&mut settings.preserve.video_stabilization, value),
        SettingChange::Grid(value) => assign(&mut settings.aids.grid, value),
        SettingChange::Level(value) => assign(&mut settings.aids.level, value),
        SettingChange::Haptics(value) => assign(&mut settings.feedback.haptics, value),
        SettingChange::JpegQuality(value) => assign(&mut settings.advanced.jpeg_quality, value),
        SettingChange::LensShading(value) => assign(&mut settings.advanced.lens_shading, value),
        SettingChange::Metering(value) => assign(&mut settings.advanced.metering, value),
        SettingChange::MeteringPeriod(value) => assign(&mut settings.advanced.metering_period, value),
        SettingChange::MediaFolder(value) => assign(&mut settings.advanced.media_folder, value),
        SettingChange::DenoisePolicy(value) => assign(&mut settings.denoise.policy, value),
        SettingChange::DenoiseAutoPreset(value) => assign(&mut settings.denoise.auto_preset, value),
        SettingChange::DenoisePreviewMode(value) => assign(&mut settings.denoise.preview_mode, value),
        SettingChange::DenoisePhotoMode(value) => assign(&mut settings.denoise.photo_mode, value),
        SettingChange::DenoiseStrength(value) => assign(&mut settings.denoise.strength, value),
        SettingChange::DenoiseImageAlignment(value) => assign(&mut settings.denoise.image_alignment, value),
        SettingChange::DenoiseHotPixels(value) => assign(&mut settings.denoise.hot_pixels, value),
        SettingChange::DenoiseTemporal(value) => assign(&mut settings.denoise.temporal, value),
        SettingChange::DenoiseSpatial(value) => assign(&mut settings.denoise.spatial, value),
        SettingChange::VideoQuick(choice) => {
            refuse_if_unavailable(change, settings.video_live_choice_unavailability(choice))?;
            change_with(settings, |all| all.choose_video_live(choice))
        }
        SettingChange::VideoDefault(choice) => {
            refuse_if_unavailable(change, settings.video_default_choice_unavailability(choice))?;
            change_with(settings, |all| all.choose_video_default(choice))
        }
        SettingChange::VideoHdrStandard(standard) => change_with(settings, |all| all.choose_hdr_standard(standard)),
        SettingChange::VideoAudioFormatKind(kind) => {
            change_with(settings, |all| all.video.choose_audio_format_kind(kind))
        }
        SettingChange::VideoAacBitrate(bitrate) => change_with(settings, |all| all.video.choose_aac_bitrate(bitrate)),
        SettingChange::VideoWavBitDepth(bits) => change_with(settings, |all| all.video.choose_wav_depth(bits)),
        SettingChange::VideoCodec(value) => assign(&mut settings.video.codec, value),
        SettingChange::VideoColorProfile(profile) => {
            change_with(settings, |all| all.choose_video_live_color_profile(profile))
        }
        SettingChange::VideoViewAssist(value) => change_with(settings, |all| {
            all.choose_video_live(VideoQuickChoice::ViewAssist(value))
        }),
        SettingChange::VideoBitratePreset(value) => assign(&mut settings.video.bitrate_preset, value),
        SettingChange::VideoStabilizationMode(value) => {
            let choice = VideoQuickChoice::Stabilization(value);
            refuse_if_unavailable(change, settings.video_live_choice_unavailability(choice))?;
            change_with(settings, |all| all.choose_video_live(choice))
        }
        SettingChange::VideoStabilizationSensitivity(value) => {
            assign(&mut settings.video.stabilization.sensitivity, value)
        }
        SettingChange::VideoMotionShutterCap(value) => assign(&mut settings.video.motion_shutter_cap, value),
        SettingChange::VideoStabilizationPanResponse(value) => {
            assign(&mut settings.video.stabilization.pan_response, value)
        }
        SettingChange::VideoAudioPipeline(value) => assign(&mut settings.video.audio.pipeline, value),
        SettingChange::VideoAudioFormat(format) => change_with(settings, |all| all.video.choose_audio_format(format)),
        SettingChange::VideoAudioSource(value) => assign(&mut settings.video.audio.source, value),
        SettingChange::VideoAudioGainDb(value) => assign(&mut settings.video.audio.dsp.gain_db, value),
        SettingChange::VideoAudioLimiter(value) => assign(&mut settings.video.audio.dsp.limiter, value),
        SettingChange::VideoAudioWindHpf(value) => assign(&mut settings.video.audio.dsp.wind_hpf, value),
        SettingChange::VideoAudioChannels(value) => assign(&mut settings.video.audio.dsp.channels, value),
        SettingChange::VideoStorageDestination(value) => assign(&mut settings.video.storage, value),
        SettingChange::VideoMp4Muxer(value) => assign(&mut settings.video.mp4_muxer, value),
        SettingChange::VideoLowSpaceWarning(value) => assign(&mut settings.video.low_space_warning, value),
        SettingChange::VideoDualCamEnabled(value) => assign(&mut settings.video.dual_cam.enabled, value),
        SettingChange::VideoDualCamPipAspect(value) => assign(&mut settings.video.dual_cam.pip.aspect, value),
        SettingChange::VideoDualCamPip(value) => assign(&mut settings.video.dual_cam.pip, value),
        SettingChange::VideoSlowMoBehavior(value) => assign(&mut settings.video.slow_mo, value),
        SettingChange::VideoLockCamera(value) => assign(&mut settings.video.lock_camera, value),
        SettingChange::VideoAutoLowLightFps(value) => assign(&mut settings.video.auto_low_light_fps, value),
        SettingChange::VideoTorch(value) => assign(&mut settings.video.torch, value),
        SettingChange::VideoRecordSound(value) => assign(&mut settings.video.record_sound, value),
        SettingChange::FlightRecorder(value) => assign(&mut settings.debug.flight_recorder, value),
        SettingChange::DebugAllLayers(switch) => {
            let next = settings.debug.layers.with_all_layers(switch);
            assign(&mut settings.debug.layers, next)
        }
        SettingChange::DebugLayer { layer, switch } => {
            let next = settings.debug.layers.with_layer(layer, switch);
            assign(&mut settings.debug.layers, next)
        }
        SettingChange::DebugSummaryGrid(grid) => assign(&mut settings.debug.summary_grid, grid),
        SettingChange::DebugWarpGrid(detail) => assign(&mut settings.debug.warp_grid, detail),
        SettingChange::DebugRawScene(switch) => assign(&mut settings.debug.raw_scene, switch),
        SettingChange::DebugReferenceFrames(switch) => assign(&mut settings.debug.reference_frames, switch),
        SettingChange::DebugPausePreview(switch) => assign(&mut settings.debug.pause_preview, switch),
    })
}
