//! Детерминированный резолвер политик совместимости видеорежима.
//!
//! Единый источник правил: что происходит при выборе `H.264 × HDR/LOG`, переключении
//! на фронталку на `50/60 fps`, ограничении `Dual-Cam` до `4K30` и `1080p60` (как iPhone),
//! `Horizon` на `4K` против `1080p`, пресете `Соцсети` и потолках устройства.

use serde::{Deserialize, Serialize};

use crate::audio::{AudioFormat, AudioPipelineMode};
use crate::bitrate::{
    BitratePreset, VideoBitrateKbps, VideoDeviceLimits, high_target_kbps, social_1080p_sdr_kbps, standard_target_kbps,
    youtube_target_kbps,
};
use crate::dual_cam::DualCamToggle;
use crate::format::{SlowMoBehavior, VideoCodec, VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode};
use crate::stabilization::{HorizonBehavior, StabilizationMode};
use crate::storage::ContainerFormat;

/// Роль активной камеры (или пары камер) для расчёта совместимости видеопотока.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCameraRole {
    /// Основная задняя камера (`2`, IMX890) — умолчание.
    #[default]
    MainRear,
    /// Сверхширокоугольная камера (`3`, IMX581).
    UltraWideRear,
    /// Фронтальная камера (`1`, S5K3P9, потолок `30 fps`).
    Front,
    /// Одновременный режим `Dual-Cam`: задняя + фронтальная камера (`VD17`).
    DualCamRearPlusFront,
}

/// Обычная видеосъёмка или Slow-Mo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCaptureKind {
    /// Обычная запись видео — умолчание.
    #[default]
    Standard,
    /// Режим замедленной съёмки (`VD4`).
    SlowMo(SlowMoBehavior),
}

/// Запрос пользователя/настроек на расчёт эффективного видеопрофиля.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoProfileRequest {
    /// Активная камера или пара Dual-Cam.
    pub camera: VideoCameraRole,
    /// Обычный режим или Slow-Mo.
    pub capture_kind: VideoCaptureKind,
    /// Желаемое разрешение.
    pub resolution: VideoResolution,
    /// Желаемая частота кадров.
    pub fps: VideoFps,
    /// Желаемый кодек.
    pub codec: VideoCodec,
    /// Желаемый цветовой профиль.
    pub color: VideoColorProfile,
    /// Желаемый режим View Assist (значим только для `LogAcescct`).
    pub view_assist: ViewAssistMode,
    /// Выбранный пресет битрейта.
    pub bitrate_preset: BitratePreset,
    /// Выбранный режим стабилизации.
    pub stabilization: StabilizationMode,
    /// Выбранный формат аудиодорожки.
    pub audio_format: AudioFormat,
    /// Выбранная аудиосистема.
    pub audio_pipeline: AudioPipelineMode,
}

impl Default for VideoProfileRequest {
    fn default() -> Self {
        Self {
            camera: VideoCameraRole::MainRear,
            capture_kind: VideoCaptureKind::Standard,
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            view_assist: ViewAssistMode::FlatLog,
            bitrate_preset: BitratePreset::Standard,
            stabilization: StabilizationMode::Standard,
            audio_format: AudioFormat::default(),
            audio_pipeline: AudioPipelineMode::OwnDsp,
        }
    }
}

/// Причина, по которой запрошенный параметр был честно скорректирован под ограничения железа/стандарта.
///
/// Примечание: откат пресета `Соцсети` с любых режимов, кроме `1080p SDR8`, на `Standard`
/// намеренно НЕ считается предупреждением (`VD8`: «без назойливых предупреждений на других режимах»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileAdjustment {
    /// `HDR` и `ACEScct LOG` требуют 10-битный `HEVC Main 10` — кодек переключён с `H.264` на `HEVC`.
    CodecUpgradedToHevcFor10Bit,
    /// Частота кадров снижена до аппаратного потолка камеры (например, фронталка `50/60 → 30 fps`).
    FpsLimitedByCamera {
        /// Что просил пользователь.
        requested: VideoFps,
        /// Что фактически отдаёт камера.
        effective: VideoFps,
    },
    /// Аппаратный 120 fps RAW Slow-Mo доступен только на основной камере (`VD4`, решение `A3`).
    SlowMoUnavailableOnCamera,
    /// На `CPH2447` кодер `hevc.hdr` в 4K ограничен `60 fps`, поэтому `4K120 Slow-Mo` пишется в `SDR 8-bit`.
    SlowMoColorDowngradedToSdr8For120Fps,
    /// `View Assist` применяется только в режиме `ACEScct LOG`.
    ViewAssistIgnoredOutsideLog,
    /// Целевой битрейт зажат реальным потолком железа (`VideoDeviceLimits`).
    BitrateClampedToDeviceLimit {
        /// Запрошенный битрейт, кбит/с.
        requested_kbps: VideoBitrateKbps,
        /// Допустимый безопасный предел, кбит/с.
        clamped_kbps: VideoBitrateKbps,
    },
}

/// Итоговый согласованный профиль видеопотока, кодера и контейнера.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedVideoProfile {
    /// Разрешение кадра.
    pub resolution: VideoResolution,
    /// Частота кадров захвата с сенсора.
    pub capture_fps: VideoFps,
    /// Частота кадров итогового видеофайла (отличается от `capture_fps` при замедлении Slow-Mo).
    pub output_fps: VideoFps,
    /// Частота и размер фронтальной камеры в режиме `Dual-Cam` (`None` в одиночной съёмке).
    pub dual_cam: DualCamToggle,
    /// Частота кадров фронталки в `Dual-Cam` (`30 fps`, решение владельца: `Dual-Cam` до `4K30` и `1080p60`).
    pub front_pip_fps: Option<VideoFps>,
    /// Подтверждённый размер фронтальной камеры в `Dual-Cam` (`2304×1728` на `CPH2447`).
    pub front_pip_dimensions: Option<(u32, u32)>,
    /// Итоговый кодек.
    pub codec: VideoCodec,
    /// Итоговый цветовой профиль.
    pub color: VideoColorProfile,
    /// Итоговый режим `View Assist` (`FlatLog` вне LOG).
    pub view_assist: ViewAssistMode,
    /// Флаг честного обхода настроек вида (`Look`) и основы тона в ISP (`VD7`, инвариант 2).
    pub bypass_look_and_tone_base: bool,
    /// Фактически применённый пресет битрейта (для `Social` вне `1080p SDR8` — `Standard`).
    pub effective_bitrate_preset: BitratePreset,
    /// Итоговый целевой битрейт для `MediaCodec`, кбит/с.
    pub bitrate_kbps: VideoBitrateKbps,
    /// Итоговый режим стабилизации и поведение горизонта (`VD10`).
    pub stabilization: StabilizationMode,
    /// Поведение удержания горизонта.
    pub horizon_behavior: HorizonBehavior,
    /// Контейнер файла (`.mp4` для AAC, `.mov` для WAV/LPCM).
    pub container: ContainerFormat,
    /// Пишется ли звуковая дорожка (`false` при замедлении `4×`/`5×`).
    pub records_audio: bool,
    /// Аудиосистема (при активной записи звука).
    pub audio_pipeline: AudioPipelineMode,
    /// Все честные корректировки относительно запроса.
    pub adjustments: Vec<ProfileAdjustment>,
}

/// Определяет контейнер по формату звука (`VD11`: `WAV/LPCM` → `.mov`, `AAC` → `.mp4`).
pub const fn container_for_audio(audio_format: AudioFormat) -> ContainerFormat {
    match audio_format {
        AudioFormat::Aac { .. } => ContainerFormat::Mp4,
        AudioFormat::WavLpcm { .. } => ContainerFormat::Mov,
    }
}

/// Детерминированно вычисляет итоговый видеопрофиль и список честных корректировок.
pub fn resolve_video_profile(request: &VideoProfileRequest, limits: &VideoDeviceLimits) -> ResolvedVideoProfile {
    let mut adjustments = Vec::new();

    // 1. Захват и частота кадров с учётом Slow-Mo, потолка фронталки и Dual-Cam.
    let (capture_fps, output_fps, records_audio) = resolve_fps_and_slowmo(request, limits, &mut adjustments);

    // 2. Цвет: 4K 120 fps на CPH2447 не поддерживается аппаратным hevc.hdr (потолок 4K60).
    let mut color = request.color;
    if request.resolution == VideoResolution::Uhd4K
        && capture_fps > limits.hdr_encoder_max_4k_fps
        && color.requires_10_bit()
    {
        color = VideoColorProfile::Sdr8Rec709;
        adjustments.push(ProfileAdjustment::SlowMoColorDowngradedToSdr8For120Fps);
    }

    // 3. Кодек: 10-бит HDR и ACEScct LOG требуют HEVC Main 10.
    let codec = if color.requires_10_bit() && !request.codec.supports_10_bit() {
        adjustments.push(ProfileAdjustment::CodecUpgradedToHevcFor10Bit);
        VideoCodec::Hevc
    } else {
        request.codec
    };

    // 4. LOG и View Assist.
    let bypass_look_and_tone_base = color.bypasses_look_and_tone_base();
    let view_assist = if color == VideoColorProfile::LogAcescct {
        request.view_assist
    } else {
        if request.view_assist != ViewAssistMode::FlatLog {
            adjustments.push(ProfileAdjustment::ViewAssistIgnoredOutsideLog);
        }
        ViewAssistMode::FlatLog
    };

    // 5. Горизонт: в 4K — Leveling (±30–45°), в 1080p/720p — 360° Lock.
    let horizon_behavior = resolve_horizon_behavior(request.stabilization, request.resolution);

    // 6. Политика битрейта (Social только на 1080p SDR8) и зажим по реальным потолкам железа.
    let (effective_bitrate_preset, bitrate_kbps) = resolve_bitrate(
        request.bitrate_preset,
        request.resolution,
        output_fps,
        codec,
        color,
        limits,
        &mut adjustments,
    );

    // 7. Параметры фронтального окошка в Dual-Cam.
    let (dual_cam, front_pip_fps, front_pip_dimensions) = match request.camera {
        VideoCameraRole::DualCamRearPlusFront => (
            DualCamToggle::On,
            Some(limits.front_max_fps),
            Some((limits.front_dual_cam_width, limits.front_dual_cam_height)),
        ),
        VideoCameraRole::MainRear | VideoCameraRole::UltraWideRear | VideoCameraRole::Front => {
            (DualCamToggle::Off, None, None)
        }
    };

    ResolvedVideoProfile {
        resolution: request.resolution,
        capture_fps,
        output_fps,
        dual_cam,
        front_pip_fps,
        front_pip_dimensions,
        codec,
        color,
        view_assist,
        bypass_look_and_tone_base,
        effective_bitrate_preset,
        bitrate_kbps,
        stabilization: request.stabilization,
        horizon_behavior,
        container: container_for_audio(request.audio_format),
        records_audio,
        audio_pipeline: request.audio_pipeline,
        adjustments,
    }
}

fn resolve_fps_and_slowmo(
    request: &VideoProfileRequest,
    limits: &VideoDeviceLimits,
    adjustments: &mut Vec<ProfileAdjustment>,
) -> (VideoFps, VideoFps, bool) {
    match request.capture_kind {
        VideoCaptureKind::SlowMo(behavior) => {
            let camera_supports_120 = match request.camera {
                VideoCameraRole::MainRear => limits.main_supports_120fps_raw,
                VideoCameraRole::UltraWideRear => limits.ultrawide_supports_120fps_raw,
                VideoCameraRole::Front | VideoCameraRole::DualCamRearPlusFront => false,
            };
            if camera_supports_120 {
                return (
                    behavior.capture_fps(),
                    behavior.playback_fps(),
                    behavior.records_audio(),
                );
            }
            adjustments.push(ProfileAdjustment::SlowMoUnavailableOnCamera);
            let fallback_fps = clamp_camera_fps(request.camera, request.resolution, request.fps, limits, adjustments);
            (fallback_fps, fallback_fps, true)
        }
        VideoCaptureKind::Standard => {
            let effective_fps = clamp_camera_fps(request.camera, request.resolution, request.fps, limits, adjustments);
            (effective_fps, effective_fps, true)
        }
    }
}

fn clamp_camera_fps(
    camera: VideoCameraRole,
    resolution: VideoResolution,
    requested: VideoFps,
    limits: &VideoDeviceLimits,
    adjustments: &mut Vec<ProfileAdjustment>,
) -> VideoFps {
    match camera {
        VideoCameraRole::Front => {
            if requested > limits.front_max_fps {
                adjustments.push(ProfileAdjustment::FpsLimitedByCamera {
                    requested,
                    effective: limits.front_max_fps,
                });
                limits.front_max_fps
            } else {
                requested
            }
        }
        // В Dual-Cam по решению владельца (09.12.2026) сохраняем полный шумодав `FusedDenoiser`,
        // поэтому режим ограничен до `4K30` и `1080p60`/`720p60` (как на iPhone); фронталка обновляется на `30 fps`.
        VideoCameraRole::DualCamRearPlusFront => {
            let max_fps = match resolution {
                VideoResolution::Uhd4K => VideoFps::Fps30,
                VideoResolution::P1080 | VideoResolution::P720 => VideoFps::Fps60,
            };
            if requested > max_fps {
                adjustments.push(ProfileAdjustment::FpsLimitedByCamera {
                    requested,
                    effective: max_fps,
                });
                max_fps
            } else {
                requested
            }
        }
        VideoCameraRole::MainRear => {
            if requested == VideoFps::Fps120 && !limits.main_supports_120fps_raw {
                adjustments.push(ProfileAdjustment::FpsLimitedByCamera {
                    requested,
                    effective: VideoFps::Fps60,
                });
                VideoFps::Fps60
            } else {
                requested
            }
        }
        VideoCameraRole::UltraWideRear => {
            if requested == VideoFps::Fps120 && !limits.ultrawide_supports_120fps_raw {
                adjustments.push(ProfileAdjustment::FpsLimitedByCamera {
                    requested,
                    effective: VideoFps::Fps60,
                });
                VideoFps::Fps60
            } else {
                requested
            }
        }
    }
}

const fn resolve_horizon_behavior(stabilization: StabilizationMode, resolution: VideoResolution) -> HorizonBehavior {
    match stabilization {
        StabilizationMode::Horizon => match resolution {
            VideoResolution::Uhd4K => HorizonBehavior::Leveling,
            VideoResolution::P1080 | VideoResolution::P720 => HorizonBehavior::Full360Lock,
        },
        StabilizationMode::Off | StabilizationMode::Standard | StabilizationMode::Action => HorizonBehavior::Disabled,
    }
}

fn resolve_bitrate(
    requested_preset: BitratePreset,
    resolution: VideoResolution,
    output_fps: VideoFps,
    codec: VideoCodec,
    color: VideoColorProfile,
    limits: &VideoDeviceLimits,
    adjustments: &mut Vec<ProfileAdjustment>,
) -> (BitratePreset, VideoBitrateKbps) {
    // Пресет «Соцсети» действует строго на 1080p SDR8; на всех остальных режимах — тихий откат на Standard.
    let effective_preset = match requested_preset {
        BitratePreset::Social if resolution == VideoResolution::P1080 && color == VideoColorProfile::Sdr8Rec709 => {
            BitratePreset::Social
        }
        BitratePreset::Social => BitratePreset::Standard,
        other => other,
    };

    let device_cap = limits.safe_max_bitrate_kbps(resolution, output_fps, codec, color);
    let desired_kbps = match effective_preset {
        BitratePreset::Social => social_1080p_sdr_kbps(output_fps),
        BitratePreset::YouTube => youtube_target_kbps(resolution, output_fps, color),
        BitratePreset::Standard => standard_target_kbps(resolution, output_fps, color),
        BitratePreset::High => high_target_kbps(resolution, output_fps, color),
        BitratePreset::Maximum => device_cap,
        BitratePreset::ManualMbps(manual) => manual.to_kbps(),
    };

    if desired_kbps > device_cap {
        adjustments.push(ProfileAdjustment::BitrateClampedToDeviceLimit {
            requested_kbps: desired_kbps,
            clamped_kbps: device_cap,
        });
        (effective_preset, device_cap)
    } else {
        (effective_preset, desired_kbps)
    }
}
