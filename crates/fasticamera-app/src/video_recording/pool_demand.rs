//! Потребность пула кадров: что просит взвод превью `VIDEO`, что нужно прямо сейчас и какая база у потока `PHOTO`.
//!
//! Пул `RawFrameStream` фиксируется на начале потока камеры и после этого не растёт. Поэтому потребность считается не
//! «под текущий режим», а с запасом под то, что можно включить БЕЗ перенастройки камеры (решение владельца 09.12.2026:
//! «сразу под максимум при входе в VIDEO»):
//! * [`ArmedPoolDemand::reserved`] — что взвод ставит потоку: глубина look-ahead самого глубокого режима стабилизации
//!   (`Standard`/`Action`/`Horizon` при частоте файла и бюджетах запуска) плюс шаги в полёте. Переключение режима
//!   стабилизации при той же камере и частоте пул не исчерпывает. Сам стабилизатор держит глубину ТЕКУЩЕГО режима
//!   (`VideoArmSpec::stabilization`): задержка от запаса пула не растёт;
//! * [`ArmedPoolDemand::needed`] — что нужно записи по текущей спецификации (`VideoArmSpec::pool_demand`): с ним
//!   сверяется, начался ли поток с достаточным пулом ([`super::arming_pool`]);
//! * [`photo_stream_baseline_demand`] — база потока `PHOTO`: QuickTake пишет на ходу, не перенастраивая камеру
//!   (решение Q4), поэтому шаги в полёте обязаны быть в пуле с самого начала потока фото, а не «взводиться» поздно.
//!   Туда же (решение владельца 09.12.2026) заложен запас look-ahead под самый глубокий режим стабилизации при
//!   частоте самого потока `PHOTO`: вход в `VIDEO` на том же режиме потока (`KeptAsIs`, камеру не перенастраивают)
//!   не оставляет запись без запаса;
//! * [`VideoPoolPlan`] — бюджеты запуска и база потока `PHOTO` одним значением: поток фото при создании и взвод
//!   берут базу из ОДНОГО места, поэтому «с чем начат поток» и «что считает взвод» не расходятся.
//!
//! Стендовым сценариям (`video-stab`, `video-lens-flip`) режим записи заранее неизвестен, а поток камеры стартует
//! раньше взвода: им нужна та же потребность «под самый глубокий режим» ([`stabilization_pool_reserve_demand`]). Число
//! кадров шагов в полёте принадлежит рендеру (там же его запас), поэтому берётся из `pool_demand()` эталонной
//! спецификации, а не дублируется здесь.

use camera_contract::stream::TargetFrameRate;
use raw_frame_stream::{RawFrameStreamConfig, VideoPoolDemand, VideoQueueDemand};
use render_loop::viewfinder::{
    DualCamArm, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeTargetExtent,
};
use video_contract::{VideoFps, VideoSourceFrame};
use video_stabilization::StabilizationLatencyBudgets;

use super::arming_plan::{CameraSetup, video_fps_of_stream};
use super::stabilization::stabilization_pool_reserve_frames;

/// Потребность пула, как её видит взвод: что ставить потоку и что реально нужно записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArmedPoolDemand {
    /// Что взвод ставит потоку кадров: запас под самый глубокий режим (см. модуль).
    pub reserved: VideoPoolDemand,
    /// Что нужно записи по текущей спецификации: глубина look-ahead ТЕКУЩЕГО режима и шаги в полёте.
    pub needed: VideoPoolDemand,
}

/// Частота потока `PHOTO` в терминах частот файла: от неё зависит, какой режим можно взвести без перезапуска потока.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhotoStreamRate {
    /// Частота потока равна частоте файла: именно этот режим `VIDEO` взводится на потоке фото как есть (`KeptAsIs`).
    MatchesFileRate(VideoFps),
    /// Частота потока не равна ни одной частоте файла: любой режим `VIDEO` перенастраивает камеру.
    MatchesNoFileRate,
}

impl PhotoStreamRate {
    /// Частота потока `PHOTO` `frame_rate` (к/с) в частотах файла.
    #[must_use]
    pub fn of_stream(frame_rate: TargetFrameRate) -> Self {
        video_fps_of_stream(frame_rate).map_or(Self::MatchesNoFileRate, Self::MatchesFileRate)
    }
}

/// Бюджеты запуска и база пула потока `PHOTO` одним значением.
///
/// Считается ОДИН раз из конфигурации запуска ([`VideoPoolPlan::new`]) и раздаётся всем, кому нужно знать пул:
/// создание потока кадров ([`provision_photo_stream_baseline`]), взвод превью ([`super::VideoArming`]) и сценарии.
/// Так взвод не пересчитывает базу из своей копии бюджетов и не может разойтись с тем, с чем реально начат поток.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoPoolPlan {
    budgets: StabilizationLatencyBudgets,
    photo_baseline: VideoPoolDemand,
}

impl VideoPoolPlan {
    /// План для потока `PHOTO` с частотой `photo_stream`.
    #[must_use]
    pub fn new(budgets: StabilizationLatencyBudgets, photo_stream: PhotoStreamRate) -> Self {
        Self {
            budgets,
            photo_baseline: photo_stream_baseline_demand(photo_stream, budgets),
        }
    }

    /// Бюджеты задержки стабилизатора из конфигурации запуска.
    #[must_use]
    pub fn budgets(&self) -> StabilizationLatencyBudgets {
        self.budgets
    }

    /// База пула потока `PHOTO`: то, с чем создан поток до любого взвода и к чему возвращает снятие взвода.
    #[must_use]
    pub fn photo_baseline(&self) -> VideoPoolDemand {
        self.photo_baseline
    }
}

impl Default for VideoPoolPlan {
    /// Бюджеты по умолчанию и поток `PHOTO` с частотой автозапуска по умолчанию ([`DEFAULT_PHOTO_STREAM_RATE`]).
    fn default() -> Self {
        Self::new(StabilizationLatencyBudgets::DEFAULT, DEFAULT_PHOTO_STREAM_RATE)
    }
}

/// Частота потока `PHOTO` по умолчанию, к/с: `4:3 @ 60` — режим автозапуска видоискателя
/// (`camera.viewfinder_autostart.mode.frame_rate`, [`crate::viewfinder_autostart::ViewfinderModeConfig`]).
pub const DEFAULT_PHOTO_STREAM_RATE: PhotoStreamRate = PhotoStreamRate::MatchesFileRate(VideoFps::Fps60);

/// Потребность пула для взвода `spec` в способе обращения с камерой `setup`.
///
/// * `VideoMode` — запас под самый глубокий режим стабилизации при частоте файла (в том числе при `Off`: режим можно
///   включить без перенастройки камеры, поэтому и пул нужен сразу).
/// * `KeepCurrentStream` (QuickTake из `PHOTO`) — база потока фото: стабилизации у QuickTake нет, а шаги в полёте уже
///   лежат в пуле потока фото ([`VideoPoolPlan::photo_baseline`]).
#[must_use]
pub fn armed_pool_demand(spec: &VideoArmSpec, setup: CameraSetup, plan: &VideoPoolPlan) -> ArmedPoolDemand {
    let needed = spec.pool_demand();
    let provision = match setup {
        CameraSetup::VideoMode => stabilization_pool_reserve_demand(spec.fps, plan.budgets()),
        CameraSetup::KeepCurrentStream => plan.photo_baseline(),
    };
    ArmedPoolDemand {
        reserved: componentwise_max(needed, provision),
        needed,
    }
}

/// База пула потока `PHOTO` (пул, с которым начат поток до любого взвода): шаги в полёте под QuickTake плюс запас
/// look-ahead под самый глубокий режим стабилизации при частоте потока фото.
///
/// Зачем look-ahead уже здесь (решение владельца 09.12.2026). Взвод считает режим потока «нужным» только при том же
/// кадрировании И той же частоте ([`super::arming_support::same_readout_and_rate`]), а частота потока для файла
/// частоты `fps` равна `fps` (`camera_targets`: `TargetFrameRate::new(capture_fps)`). Значит без перезапуска потока из
/// `PHOTO` взводится ровно ОДНА частота файла — собственная частота потока фото (`photo_stream`; на `4:3 @ 30`
/// это `4K30`, на автозапуске `4:3 @ 60` это `4K60`); любая другая частота перенастраивает камеру, и пул берётся из
/// запаса, поставленного до перенастройки. Пул фиксируется на начале потока и после не растёт, а в `camera-core` нет
/// команды «перезапусти поток»: без запаса в базе такой взвод (`KeptAsIs`) остался бы без look-ahead на всё время
/// записи. [`PhotoStreamRate::MatchesNoFileRate`] — частота потока не равна ни одной частоте файла: перезапуск нужен любому режиму, запас не нужен.
///
/// Цена в памяти: `look_ahead_frames + in_flight_frames` лишних кадров RAW (`≈ 15 МиБ` каждый) в режиме `PHOTO`
/// постоянно: при бюджетах по умолчанию и `60 к/с` это `8 + in_flight`, при 200 мс — `12 + in_flight` (числа считает
/// тест `the_photo_baseline_reserves_the_deepest_look_ahead_at_the_photo_stream_rate_and_the_in_flight_steps`).
/// QuickTake: он стартует на уже идущем потоке фото, «подкинуть» кадры позже нечем, и запись голодала бы по пулу.
#[must_use]
pub fn photo_stream_baseline_demand(
    photo_stream: PhotoStreamRate,
    budgets: StabilizationLatencyBudgets,
) -> VideoPoolDemand {
    let look_ahead_frames = match photo_stream {
        PhotoStreamRate::MatchesFileRate(fps) => stabilization_pool_reserve_frames(fps, budgets),
        PhotoStreamRate::MatchesNoFileRate => 0,
    };
    VideoPoolDemand {
        look_ahead_frames,
        // Шаги в полёте от частоты не зависят (константа взведённого пути): эталонная частота нужна лишь для вызова.
        in_flight_frames: reference_spec(VideoFps::Fps30).pool_demand().in_flight_frames,
        // QuickTake пишет на потоке фото: глубокая очередь видеопути нужна ему с первого кадра потока (пул потом не растёт).
        queue: VideoQueueDemand::VideoDepth,
    }
}

/// Конфигурация потока кадров с базой пула потока `PHOTO` (`baseline` — из [`VideoPoolPlan::photo_baseline`]).
///
/// Видеозапас потока принадлежит владельцу взвода: он ставит его при взводе и возвращает к базе при снятии, а
/// «возврат» должен быть к тому, с чем поток создан. Поэтому оба видеозапаса конфигурации перезаписываются базой; чужое
/// значение в `camera.raw_stream.video_*_frames` — громкое предупреждение, а не молчаливая подмена.
#[must_use]
pub fn provision_photo_stream_baseline(
    mut config: RawFrameStreamConfig,
    baseline: VideoPoolDemand,
) -> RawFrameStreamConfig {
    let configured = VideoPoolDemand {
        look_ahead_frames: config.video_look_ahead_frames,
        in_flight_frames: config.video_in_flight_frames,
        queue: config.video_queue_demand,
    };
    if configured != VideoPoolDemand::default() && configured != baseline {
        tracing::warn!(
            target: "fasticamera::video_arming",
            ?configured,
            ?baseline,
            "видеозапас пула в конфиге игнорируется: базу потока фото задаёт приложение (шаги в полёте под QuickTake и look-ahead)"
        );
    }
    config.video_look_ahead_frames = baseline.look_ahead_frames;
    config.video_in_flight_frames = baseline.in_flight_frames;
    config.video_queue_demand = baseline.queue;
    config
}

/// Покомпонентный максимум двух потребностей.
fn componentwise_max(first: VideoPoolDemand, second: VideoPoolDemand) -> VideoPoolDemand {
    VideoPoolDemand {
        look_ahead_frames: first.look_ahead_frames.max(second.look_ahead_frames),
        in_flight_frames: first.in_flight_frames.max(second.in_flight_frames),
        queue: first.queue.max(second.queue),
    }
}

/// Потребность пула под самый глубокий режим стабилизации при частоте `fps` и бюджетах запуска: глубина
/// look-ahead (не потолок, см. [`stabilization_pool_reserve_frames`]) плюс шаги в полёте взведённого пути.
#[must_use]
pub fn stabilization_pool_reserve_demand(fps: VideoFps, budgets: StabilizationLatencyBudgets) -> VideoPoolDemand {
    VideoPoolDemand {
        look_ahead_frames: stabilization_pool_reserve_frames(fps, budgets),
        in_flight_frames: reference_spec(fps).pool_demand().in_flight_frames,
        queue: VideoQueueDemand::VideoDepth,
    }
}

/// Эталонная спецификация без стабилизации: шаги в полёте от режима не зависят, нужна лишь для вызова
/// `pool_demand()`.
fn reference_spec(fps: VideoFps) -> VideoArmSpec {
    VideoArmSpec {
        target_extent: VideoProbeTargetExtent {
            width: 3840,
            height: 2160,
        },
        source_frame: VideoSourceFrame::MatchesFile,
        fps,
        color_mode: VideoProbeColorMode::Sdr8,
        chain_mode: VideoProbeChainMode::default(),
        stab_margin_cells: StabilizationMarginCells::default(),
        stabilization: StabilizationRequest::Off,
        dual_cam: DualCamArm::Off,
        framing: video_stabilization::FramingPolicy::FullFieldOfView,
    }
}

#[cfg(test)]
mod tests {
    use video_contract::{StabilizationMode, VideoDeviceLimits, VideoProfileRequest};
    use video_stabilization::OisCompensationMode;

    use super::*;
    use crate::video_recording::arming_plan::{ArmLifetime, CameraSetup, DualCamRequest, VideoArmRequest, plan_arm};

    fn real_plan_demand(mode: StabilizationMode) -> VideoPoolDemand {
        let profile = video_contract::resolve_video_profile(
            &VideoProfileRequest {
                stabilization: mode,
                ..VideoProfileRequest::default()
            },
            &VideoDeviceLimits::oneplus_cph2447(),
        );
        let request = VideoArmRequest {
            profile,
            stabilization: video_contract::StabilizationSettings::default(),
            orientation: video_stabilization::VideoOrientationHint::Landscape0,
            facing: camera_contract::ids::LensFacing::Back,
            dual_cam: DualCamRequest::Off,
            chain_mode: VideoProbeChainMode::default(),
            source_frame: VideoSourceFrame::MatchesFile,
            setup: CameraSetup::VideoMode,
            lifetime: ArmLifetime::UntilDisarm,
        };
        plan_arm(
            &request,
            OisCompensationMode::HybridWithOis,
            StabilizationLatencyBudgets::DEFAULT,
        )
        .spec
        .pool_demand()
    }

    #[test]
    fn scenario_reserve_covers_the_deepest_real_plan_and_matches_its_in_flight_frames() {
        let reserve = stabilization_pool_reserve_demand(VideoFps::Fps60, StabilizationLatencyBudgets::DEFAULT);
        for mode in [
            StabilizationMode::Off,
            StabilizationMode::Standard,
            StabilizationMode::Action,
            StabilizationMode::Horizon,
        ] {
            let real = real_plan_demand(mode);
            assert_eq!(
                reserve.in_flight_frames, real.in_flight_frames,
                "шаги в полёте стенда и боевого взвода — одна величина ({mode:?})"
            );
            assert!(
                reserve.look_ahead_frames >= real.look_ahead_frames,
                "стендовый пул не мельче боевой потребности {mode:?}: {reserve:?} против {real:?}"
            );
        }
        assert_eq!(
            reserve.look_ahead_frames, 8,
            "Action/Horizon при 60 к/с и бюджетах по умолчанию"
        );
        assert!(reserve.in_flight_frames > 0, "иначе EveryFrame голодает");
    }

    /// Бюджеты по 200 мс для `Standard` и `Action`/`Horizon`: самый тяжёлый вариант из решения владельца.
    fn budgets_200_ms() -> StabilizationLatencyBudgets {
        StabilizationLatencyBudgets::new(video_stabilization::StabilizationLatencyBudgetsSpec {
            standard: std::time::Duration::from_millis(200),
            action_and_horizon: std::time::Duration::from_millis(200),
        })
        .expect("бюджеты в пределах")
    }

    #[test]
    fn the_photo_baseline_reserves_the_deepest_look_ahead_at_the_photo_stream_rate_and_the_in_flight_steps() {
        let in_flight = reference_spec(VideoFps::Fps60).pool_demand().in_flight_frames;
        assert!(
            in_flight > 0,
            "шаги в полёте QuickTake — та же величина, что у взведённого пути"
        );

        // Бюджеты по умолчанию: Action/Horizon 133 мс — 8 кадров при 60 к/с и 4 при 30.
        let default_at_60 = photo_stream_baseline_demand(
            PhotoStreamRate::MatchesFileRate(VideoFps::Fps60),
            StabilizationLatencyBudgets::DEFAULT,
        );
        assert_eq!(
            default_at_60,
            VideoPoolDemand {
                look_ahead_frames: 8,
                in_flight_frames: in_flight,
                queue: VideoQueueDemand::VideoDepth,
            }
        );
        let default_at_30 = photo_stream_baseline_demand(
            PhotoStreamRate::MatchesFileRate(VideoFps::Fps30),
            StabilizationLatencyBudgets::DEFAULT,
        );
        assert_eq!(
            default_at_30,
            VideoPoolDemand {
                look_ahead_frames: 4,
                in_flight_frames: in_flight,
                queue: VideoQueueDemand::VideoDepth,
            }
        );
        // 200 мс: 12 кадров при 60 к/с.
        let heavy_at_60 =
            photo_stream_baseline_demand(PhotoStreamRate::MatchesFileRate(VideoFps::Fps60), budgets_200_ms());
        assert_eq!(
            heavy_at_60,
            VideoPoolDemand {
                look_ahead_frames: 12,
                in_flight_frames: in_flight,
                queue: VideoQueueDemand::VideoDepth,
            }
        );
        // Частота потока не совпадает ни с одной частотой файла: запас look-ahead не нужен, шаги в полёте остаются.
        let no_rate =
            photo_stream_baseline_demand(PhotoStreamRate::MatchesNoFileRate, StabilizationLatencyBudgets::DEFAULT);
        assert_eq!(
            no_rate,
            VideoPoolDemand {
                look_ahead_frames: 0,
                in_flight_frames: in_flight,
                queue: VideoQueueDemand::VideoDepth,
            }
        );
    }

    #[test]
    fn the_photo_stream_rate_follows_the_stream_frame_rate_and_the_default_plan_is_60_fps() {
        let rate = |fps: u32| PhotoStreamRate::of_stream(TargetFrameRate::new(fps).expect("допустимая частота"));
        assert_eq!(rate(60), PhotoStreamRate::MatchesFileRate(VideoFps::Fps60));
        assert_eq!(rate(30), PhotoStreamRate::MatchesFileRate(VideoFps::Fps30));
        assert_eq!(
            rate(45),
            PhotoStreamRate::MatchesNoFileRate,
            "45 к/с — не частота файла"
        );

        let plan = VideoPoolPlan::default();
        assert_eq!(plan.budgets(), StabilizationLatencyBudgets::DEFAULT);
        assert_eq!(plan.photo_baseline().look_ahead_frames, 8);
    }

    #[test]
    fn provisioning_creates_the_photo_stream_with_the_baseline_and_keeps_other_fields() {
        let baseline = VideoPoolPlan::default().photo_baseline();
        let provisioned = provision_photo_stream_baseline(RawFrameStreamConfig::default(), baseline);
        assert_eq!(
            (provisioned.video_look_ahead_frames, provisioned.video_in_flight_frames),
            (baseline.look_ahead_frames, baseline.in_flight_frames),
            "поток создаётся с базой, а не с нулевым видеозапасом"
        );
        assert_eq!(
            provisioned.video_queue_demand,
            raw_frame_stream::VideoQueueDemand::VideoDepth,
            "QuickTake пишет на фото-потоке: база заказывает глубокую очередь видеопути"
        );
        // Остальные поля конфигурации не тронуты.
        assert_eq!(
            RawFrameStreamConfig {
                video_look_ahead_frames: 0,
                video_in_flight_frames: 0,
                video_queue_demand: raw_frame_stream::VideoQueueDemand::PhotoDepth,
                ..provisioned
            },
            RawFrameStreamConfig {
                video_look_ahead_frames: 0,
                video_in_flight_frames: 0,
                ..RawFrameStreamConfig::default()
            }
        );
        // Чужой видеозапас в конфиге не побеждает базу приложения.
        let foreign = RawFrameStreamConfig {
            video_look_ahead_frames: 3,
            video_in_flight_frames: 1,
            ..RawFrameStreamConfig::default()
        };
        let overridden = provision_photo_stream_baseline(foreign, baseline);
        assert_eq!(overridden.video_look_ahead_frames, baseline.look_ahead_frames);
        assert_eq!(overridden.video_in_flight_frames, baseline.in_flight_frames);
    }

    #[test]
    fn video_mode_reserves_the_deepest_mode_while_quick_take_keeps_the_photo_baseline() {
        let plan = |setup: CameraSetup, mode: StabilizationMode| {
            let profile = video_contract::resolve_video_profile(
                &VideoProfileRequest {
                    stabilization: mode,
                    ..VideoProfileRequest::default()
                },
                &VideoDeviceLimits::oneplus_cph2447(),
            );
            plan_arm(
                &VideoArmRequest {
                    profile,
                    stabilization: video_contract::StabilizationSettings::default(),
                    orientation: video_stabilization::VideoOrientationHint::Landscape0,
                    facing: camera_contract::ids::LensFacing::Back,
                    dual_cam: DualCamRequest::Off,
                    chain_mode: VideoProbeChainMode::default(),
                    source_frame: VideoSourceFrame::MatchesFile,
                    setup,
                    lifetime: ArmLifetime::UntilDisarm,
                },
                OisCompensationMode::HybridWithOis,
                StabilizationLatencyBudgets::DEFAULT,
            )
            .spec
        };
        let plan_of_launch = VideoPoolPlan::default();
        let budgets = plan_of_launch.budgets();

        let standard = plan(CameraSetup::VideoMode, StabilizationMode::Standard);
        let armed = armed_pool_demand(&standard, CameraSetup::VideoMode, &plan_of_launch);
        assert_eq!(armed.needed, standard.pool_demand(), "нужда — по текущему режиму");
        assert_eq!(
            armed.reserved,
            stabilization_pool_reserve_demand(standard.fps, budgets),
            "запас — под самый глубокий режим"
        );
        assert!(armed.reserved.look_ahead_frames > armed.needed.look_ahead_frames);

        let off = plan(CameraSetup::VideoMode, StabilizationMode::Off);
        assert_eq!(
            armed_pool_demand(&off, CameraSetup::VideoMode, &plan_of_launch).reserved,
            armed.reserved,
            "запас от выбранного режима, включая Off, не зависит"
        );

        let quick_take = plan(CameraSetup::KeepCurrentStream, StabilizationMode::Off);
        let kept = armed_pool_demand(&quick_take, CameraSetup::KeepCurrentStream, &plan_of_launch);
        assert_eq!(
            kept.reserved,
            plan_of_launch.photo_baseline(),
            "QuickTake остаётся на базе потока фото"
        );
    }
}
