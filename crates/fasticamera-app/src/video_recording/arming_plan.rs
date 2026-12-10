//! Чистый план взвода превью видео (D1, пакет P2): из видеопрофиля и настроек — спецификация рендера и то,
//! в каком состоянии должна быть камера. Без ввода-вывода: применяет план [`super::arming::VideoArming`].

use camera_contract::control::OpticalStabilizationControl;
use camera_contract::ids::LensFacing;
use camera_contract::stream::{ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::ThreeAProfile;
use render_loop::viewfinder::{
    DualCamArm, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeTargetExtent,
};
use video_contract::{
    ResolvedVideoProfile, StabilizationSettings, StabilizationUnavailable, VideoColorProfile, VideoFps,
    VideoResolution, stabilization_availability,
};
use video_stabilization::{FramingPolicy, OisCompensationMode, StabilizationLatencyBudgets, VideoOrientationHint};

use super::encoder_port::DEFAULT_HDR_PEAK_NITS;
use super::stabilization::VideoStabilizationPlan;

/// Сколько живёт взвод.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmLifetime {
    /// Превью режима `VIDEO`: взвод живёт до явного снятия (выход из режима, уход в фон). Стоп записи его не снимает.
    UntilDisarm,
    /// Разовая запись (QuickTake из `PHOTO`, сценарии): взвод снимается вместе со стопом записи.
    UntilRecordingStops,
}

/// Как обращаться с камерой при взводе.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraSetup {
    /// Видеорежим: считывание `4:3` под стабилизацию, частота файла, OIS по стратегии, 3A-профиль `Video`.
    VideoMode,
    /// Ровно текущий поток (QuickTake из `PHOTO`, решение владельца Q4): ни перенастройки камеры, ни OIS — запись берёт кадрирование превью фото как есть. Единственное, что меняется, — профиль 3A:
    /// на время записи он `Video` (выдержка не длиннее периода кадра), после стопа возвращается `Photo`
    /// (решение владельца F1: «экспозиция как у видео, кадрирование прежнее»).
    KeepCurrentStream,
}

/// Запрос второй камеры в момент взвода.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DualCamRequest {
    /// Одна камера.
    Off,
    /// Задняя + фронтальная; конфигурация композиции уходит в спецификацию рендера.
    RearPlusFront(render_loop::viewfinder::DualCamRenderConfig),
}

/// Всё, из чего собирается взвод.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoArmRequest {
    /// Видеопрофиль, под который взводится путь (размер, частота, цвет, стабилизация).
    pub profile: ResolvedVideoProfile,
    /// Чувствительность и кривая панорамы стабилизатора.
    pub stabilization: StabilizationSettings,
    /// Ориентация будущего ролика (направление удержания горизонта).
    pub orientation: VideoOrientationHint,
    /// Сторона камеры: у фронтальной нет OIS, стабилизация — только по гироскопу.
    pub facing: LensFacing,
    /// Вторая камера.
    pub dual_cam: DualCamRequest,
    /// Режим видеоцепочки рендера.
    pub chain_mode: VideoProbeChainMode,
    /// Какой кадр камеры выдаёт цепочка: кадр файла (`VIDEO`) или кадр превью фото с окном `16:9` (QuickTake).
    pub source_frame: video_contract::VideoSourceFrame,
    /// Как обращаться с камерой.
    pub setup: CameraSetup,
    /// Сколько живёт взвод.
    pub lifetime: ArmLifetime,
}

/// Состояние камеры, которого требует взвод (потребность пула кадров сюда не входит: она — единственная величина
/// `VideoArmSpec::pool_demand()`, одна и для рендера, и для потока кадров). `None` у полей потока и 3A — «как было до взвода» (база).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraTargets {
    /// Кадрирование считывания; `None` — базовое (до режима `VIDEO`).
    pub readout: Option<ReadoutAspect>,
    /// Частота сенсора; `None` — базовая.
    pub frame_rate: Option<TargetFrameRate>,
    /// Оптическая стабилизация объектива.
    pub optical_stabilization: OpticalStabilizationControl,
    /// Профиль 3A; `None` — базовый.
    pub three_a: Option<ThreeAProfile>,
    /// Нужна ли вторая (фронтальная) камера.
    pub dual_cam: DualCamCamera,
}

/// Вторая камера на движке.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DualCamCamera {
    /// Закрыта.
    #[default]
    Off,
    /// Открыта вместе с основной. Частота фронтальной камеры — частота файла из спецификации взвода (точный
    /// диапазон AE `[fps, fps]`, а не зашитый потолок): смена частоты при перевзводе переоткрывает вторую камеру.
    RearPlusFront {
        /// Частота кадров фронтальной камеры (равна частоте файла `Dual-Cam`: 24 или 30).
        fps: VideoFps,
    },
}

/// Согласованный план: что получит рендер и в каком состоянии должна быть камера.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArmPlan {
    pub spec: VideoArmSpec,
    pub camera: CameraTargets,
}

/// Защита на границе взвода: режим стабилизации профиля должен допускаться форматом записи (решение владельца
/// 10.12.2026: `Horizon` в `4K` — только до `30 к/с`). Судит по тому, что реально будет записано: разрешение и
/// частота сенсора из РАЗРЕШЁННОГО профиля. QuickTake (`KeepCurrentStream`) стабилизацию отключает целиком, поэтому
/// режим профиля его не касается.
///
/// Экран и владелец настроек не пускают такое сочетание в профиль; эта проверка ловит то, что прошло мимо них
/// (сценарии, старый путь, ошибка в коде), до единого изменения на камере и рендере.
pub fn check_stabilization_fits_format(request: &VideoArmRequest) -> Result<(), StabilizationUnavailable> {
    match request.setup {
        CameraSetup::KeepCurrentStream => Ok(()),
        CameraSetup::VideoMode => {
            let profile = &request.profile;
            match stabilization_availability(profile.stabilization, profile.resolution, profile.capture_fps)
                .unavailable_reason()
            {
                Some(reason) => Err(reason),
                None => Ok(()),
            }
        }
    }
}

/// Строит план взвода. `rear_ois_mode` — стратегия OIS для задней камеры; у фронтальной OIS нет, поэтому для
/// неё всегда `PureGyro` (D1 §2: «переворот в покое — перевзвод, фронт — PureGyro»). `latency_budgets` — бюджеты
/// задержки стабилизатора из конфигурации запуска: по ним считается глубина look-ahead и пула, и рендера.
pub fn plan_arm(
    request: &VideoArmRequest,
    rear_ois_mode: OisCompensationMode,
    latency_budgets: StabilizationLatencyBudgets,
) -> ArmPlan {
    let ois_mode = match request.facing {
        LensFacing::Front => OisCompensationMode::PureGyro,
        LensFacing::Back | LensFacing::External => rear_ois_mode,
    };
    let stab_plan = match request.setup {
        // QuickTake — ровно превью фото: стабилизации (и её кропа) нет вовсе.
        CameraSetup::KeepCurrentStream => VideoStabilizationPlan::from_profile_and_settings(
            &ResolvedVideoProfile {
                stabilization: video_contract::StabilizationMode::Off,
                ..request.profile.clone()
            },
            request.stabilization,
            ois_mode,
            request.orientation,
            latency_budgets,
        ),
        CameraSetup::VideoMode => VideoStabilizationPlan::from_profile_and_settings(
            &request.profile,
            StabilizationSettings {
                mode: request.profile.stabilization,
                ..request.stabilization
            },
            ois_mode,
            request.orientation,
            latency_budgets,
        ),
    };
    let (width, height) = request.profile.resolution.dimensions();
    let spec = VideoArmSpec {
        target_extent: VideoProbeTargetExtent { width, height },
        source_frame: request.source_frame,
        fps: request.profile.capture_fps,
        color_mode: color_mode_of(request.profile.color),
        chain_mode: request.chain_mode,
        // Поле обработки выводится из режима стабилизации в потоке рендера; запас сверх него продукту не нужен.
        stab_margin_cells: StabilizationMarginCells::NONE,
        stabilization: stab_plan
            .attach
            .map_or(StabilizationRequest::Off, StabilizationRequest::Active),
        dual_cam: match request.dual_cam {
            DualCamRequest::Off => DualCamArm::Off,
            DualCamRequest::RearPlusFront(config) => DualCamArm::RearPlusFront(config),
        },
        framing: framing_policy_of(request),
    };
    ArmPlan {
        spec,
        camera: camera_targets(request, &stab_plan),
    }
}

/// Кадрировка окна по формату записи (решение владельца 10.12.2026): `4K` на `50/60 к/с` — «точка в точку»
/// (окно ровно `3840×2160` пикселей сенсора, без ресэмплинга; угол обзора уже на `6.25%`), остальное — полный угол
/// обзора. QuickTake берёт кадр превью фото как есть, его кадрировку формат записи не меняет.
///
/// Формулу окна ведёт `video-stabilization` ([`FramingPolicy`]); здесь только выбор политики.
fn framing_policy_of(request: &VideoArmRequest) -> FramingPolicy {
    let pixel_exact_format =
        request.profile.resolution == VideoResolution::Uhd4K && request.profile.capture_fps.is_high_frame_rate();
    match request.setup {
        CameraSetup::VideoMode if pixel_exact_format => FramingPolicy::SensorPixelExact,
        CameraSetup::VideoMode | CameraSetup::KeepCurrentStream => FramingPolicy::FullFieldOfView,
    }
}

fn camera_targets(request: &VideoArmRequest, stab_plan: &VideoStabilizationPlan) -> CameraTargets {
    let dual_cam = match request.dual_cam {
        DualCamRequest::Off => DualCamCamera::Off,
        DualCamRequest::RearPlusFront(_) => DualCamCamera::RearPlusFront {
            fps: request.profile.capture_fps,
        },
    };
    match request.setup {
        CameraSetup::KeepCurrentStream => CameraTargets {
            readout: None,
            frame_rate: None,
            optical_stabilization: OpticalStabilizationControl::VendorDefault,
            // Поток не трогаем, а экспозицию — да: фото-профиль допускает выдержку длиннее кадра, и ролик
            // получил бы пропуски и мазок. Профиль меняет только 3A-планировщик движка, без `configure`.
            three_a: Some(ThreeAProfile::Video),
            dual_cam,
        },
        CameraSetup::VideoMode => CameraTargets {
            // Без стабилизации кадрирование остаётся базовым (`None`), а не «каким его оставил прошлый взвод».
            readout: stab_plan.preferred_readout,
            frame_rate: TargetFrameRate::new(request.profile.capture_fps.as_u32()).ok(),
            optical_stabilization: if stab_plan.is_active() {
                stab_plan.optical_stabilization
            } else {
                OpticalStabilizationControl::VendorDefault
            },
            // Видео-профиль 3A ограничивает выдержку длительностью кадра (`1/60 с` @ 60 fps) и не даёт
            // автоэкспозиции ронять частоту и мазать кадры.
            three_a: Some(ThreeAProfile::Video),
            dual_cam,
        },
    }
}

/// Цветовой режим рендера для цветового профиля файла.
pub fn color_mode_of(color: VideoColorProfile) -> VideoProbeColorMode {
    match color {
        VideoColorProfile::Sdr8Rec709 => VideoProbeColorMode::Sdr8,
        VideoColorProfile::Hdr10Hlg => VideoProbeColorMode::Hlg10,
        VideoColorProfile::Hdr10Pq => VideoProbeColorMode::Pq10 {
            nominal_peak_nits: DEFAULT_HDR_PEAK_NITS,
        },
        VideoColorProfile::LogAcescct => VideoProbeColorMode::LogAcescct10,
    }
}

/// Частота файла для частоты сенсора (QuickTake пишет с частотой потока фото). `None` — такой частоты файла нет.
pub fn video_fps_of_stream(frame_rate: TargetFrameRate) -> Option<VideoFps> {
    [
        VideoFps::Fps24,
        VideoFps::Fps30,
        VideoFps::Fps50,
        VideoFps::Fps60,
        VideoFps::Fps120,
    ]
    .into_iter()
    .find(|fps| fps.as_u32() == frame_rate.frames_per_second())
}

#[cfg(test)]
#[path = "arming_plan_tests.rs"]
mod tests;
