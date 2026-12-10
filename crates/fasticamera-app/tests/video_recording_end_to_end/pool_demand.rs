//! Потребность пула кадров при взводе (пакет C, FixB2): один источник правды, правильный порядок и явный разрыв.
//!
//! Проверяется НАБЛЮДАЕМОЕ: какую потребность застал каждый начатый поток камеры (пул-фейк защёлкивает её на
//! перенастройке, как настоящий `begin_stream`), а не то, что взвод «вызвал метод пула».

use camera_core::CameraState;
use fasticamera::video_recording::PoolShortfallCause;
use fasticamera::video_recording::{
    ArmOutcome, ArmingTiming, CameraSetup, DisarmOutcome, PhotoStreamRate, PoolDemandEffect, VideoPoolPlan,
    stabilization_pool_reserve_demand,
};
use render_loop::viewfinder::StabilizationRequest;
use video_contract::{StabilizationMode, VideoFps};
use video_stabilization::{StabilizationLatencyBudgets, StabilizationLatencyBudgetsSpec, VideoOrientationHint};

use super::arm_rig::{ArmRig, video_arm_request, video_arm_request_at};

const PORTRAIT: VideoOrientationHint = VideoOrientationHint::Portrait90;

fn budgets_200_ms() -> StabilizationLatencyBudgets {
    StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
        standard: std::time::Duration::from_millis(200),
        action_and_horizon: std::time::Duration::from_millis(200),
    })
    .expect("бюджеты в пределах")
}

/// Бюджет `Standard` по умолчанию, а `Action`/`Horizon` — 200 мс (самый тяжёлый вариант из решения владельца).
fn budgets_default_standard_200_ms_horizon() -> StabilizationLatencyBudgets {
    StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
        action_and_horizon: std::time::Duration::from_millis(200),
        ..StabilizationLatencyBudgetsSpec::default()
    })
    .expect("бюджеты в пределах")
}

#[test]
fn arming_reserves_the_deepest_mode_while_the_stabilizer_keeps_the_current_depth_and_disarm_returns_the_photo_baseline()
{
    let mut rig = ArmRig::start();
    let outcome = rig
        .recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Standard,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("взвод");
    assert_eq!(outcome, ArmOutcome::Armed);

    let spec = rig.recorder.armed_spec().expect("путь взведён");
    // Пул — под самый глубокий режим при частоте файла (Action/Horizon: 8 кадров при 60 к/с), а не под Standard (4).
    let reserve = stabilization_pool_reserve_demand(VideoFps::Fps60, StabilizationLatencyBudgets::DEFAULT);
    assert_eq!(rig.pool.pending(), reserve);
    assert_eq!(reserve.look_ahead_frames, 8);
    // Стабилизатор при этом держит глубину ТЕКУЩЕГО режима: запас пула задержку картинки не растит.
    let StabilizationRequest::Active(config) = spec.stabilization else {
        panic!("Standard обязан дать живую стабилизацию");
    };
    assert_eq!(config.look_ahead_frames, 4, "глубина Standard при 60 к/с");
    assert_eq!(spec.pool_demand().look_ahead_frames as usize, config.look_ahead_frames);
    assert!(rig.pool.pending().look_ahead_frames > spec.pool_demand().look_ahead_frames);
    assert!(
        rig.pool.pending().in_flight_frames > 0,
        "шаги в полёте нужны взведённому пути"
    );

    assert_eq!(rig.recorder.disarm_preview().expect("снятие"), DisarmOutcome::Disarmed);
    assert_eq!(
        rig.pool.pending(),
        rig.plan.photo_baseline(),
        "после снятия — база потока PHOTO (шаги в полёте под QuickTake остаются)"
    );
}

#[test]
fn even_with_stabilization_off_the_pool_is_sized_for_the_deepest_mode() {
    // Владелец: «сразу под максимум при входе в VIDEO» — и при Off: включить стабилизацию можно без перенастройки камеры.
    let mut rig = ArmRig::start();
    rig.recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Off,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("взвод");
    let spec = rig.recorder.armed_spec().expect("взведено");
    assert_eq!(
        spec.pool_demand().look_ahead_frames,
        0,
        "самой записи look-ahead не нужен"
    );
    assert_eq!(
        rig.pool.latched_by_current_stream(),
        stabilization_pool_reserve_demand(VideoFps::Fps60, StabilizationLatencyBudgets::DEFAULT),
        "поток, начатый взводом, застал запас под самый глубокий режим"
    );
    assert_eq!(rig.recorder.preview_pool_demand_effect(), PoolDemandEffect::InEffect);
}

#[test]
fn switching_standard_to_action_at_60_fps_with_the_heaviest_budgets_neither_starves_nor_restarts_the_stream() {
    // Standard — бюджет по умолчанию, Action/Horizon — 200 мс (12 кадров при 60 к/с): пул обязан быть готов к самому
    // глубокому режиму уже на взводе Standard. При 4K60 это `Action`: `Horizon` в 4K выше 30 к/с недоступен
    // (решение владельца 10.12.2026), а бюджет у них общий.
    let mut rig = ArmRig::start_with(budgets_default_standard_200_ms_horizon(), ArmingTiming::default());
    rig.recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Standard,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("взвод Standard");
    let configures_before = rig.configures();
    let latched_before = rig.pool.latched_by_current_stream();
    assert_eq!(
        latched_before.look_ahead_frames, 12,
        "запас под Action при 200 мс и 60 к/с"
    );

    let outcome = rig
        .recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Action,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("перевзвод на Action");

    assert_eq!(outcome, ArmOutcome::Rearmed);
    assert_eq!(rig.configures(), configures_before, "камеру не перезапускали");
    let needed = rig.recorder.armed_spec().expect("взведено").pool_demand();
    assert_eq!(needed.look_ahead_frames, 12, "Action реально просит 12 кадров");
    assert!(
        latched_before.look_ahead_frames >= needed.look_ahead_frames
            && latched_before.in_flight_frames >= needed.in_flight_frames,
        "действующий пул {latched_before:?} покрывает нужду Action {needed:?}"
    );
    assert_eq!(rig.pool.latched_by_current_stream(), latched_before);
    assert_eq!(rig.recorder.preview_pool_demand_effect(), PoolDemandEffect::InEffect);
    assert_eq!(rig.recorder.preview_pool_demand_shortfalls(), 0, "нехватки пула нет");
}

#[test]
fn pool_demand_is_set_before_the_stream_restarts_so_the_new_stream_is_sized_for_the_recording() {
    // 200 мс при 60 к/с — 12 кадров look-ahead; шаги в полёте — сверху.
    let mut rig = ArmRig::start_with(budgets_200_ms(), ArmingTiming::default());
    let configures_before = rig.configures();
    rig.recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Standard,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("взвод");
    assert_eq!(
        rig.configures(),
        configures_before + 1,
        "взвод обязан начать новый поток камеры (4:3 @ 60)"
    );

    let in_flight = rig
        .recorder
        .armed_spec()
        .expect("взведено")
        .pool_demand()
        .in_flight_frames;
    let latched = rig.pool.latched_by_current_stream();
    assert!(
        latched.look_ahead_frames == 12 && latched.in_flight_frames == in_flight,
        "поток, начатый взводом, обязан застать потребность 12 + {in_flight}, а застал {latched:?}"
    );
    assert_eq!(rig.recorder.preview_pool_demand_effect(), PoolDemandEffect::InEffect);
    assert_eq!(rig.recorder.preview_pool_demand_shortfalls(), 0);
}

#[test]
fn restoring_the_baseline_returns_the_pool_before_the_stream_restarts_back() {
    let mut rig = ArmRig::start();
    rig.recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Action,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("взвод");
    let configures_armed = rig.configures();
    rig.recorder.disarm_preview().expect("снятие");

    assert_eq!(
        rig.configures(),
        configures_armed + 1,
        "снятие возвращает поток к базовому режиму"
    );
    assert_eq!(
        rig.pool.latched_by_current_stream(),
        rig.plan.photo_baseline(),
        "базовый поток обязан начаться с базовым пулом потока фото, а не с пулом записи"
    );
}

/// Взводит `4K30` с режимом `mode` на потоке фото `4:3 @ 30` и проверяет: камеру не перенастраивали, пул потока фото
/// покрывает запись, нехватки нет.
fn assert_4k30_from_photo_needs_no_restart_and_the_pool_is_enough(rig: &mut ArmRig, mode: StabilizationMode) {
    let configures_before = rig.configures();
    let latched_before = rig.pool.latched_by_current_stream();
    assert_eq!(
        latched_before,
        rig.plan.photo_baseline(),
        "поток начат с базой потока PHOTO"
    );

    let outcome = rig
        .recorder
        .arm_preview(&video_arm_request_at(
            VideoFps::Fps30,
            mode,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("взвод");

    assert_eq!(outcome, ArmOutcome::Armed);
    assert_eq!(
        rig.configures(),
        configures_before,
        "тот же режим потока (4:3 @ 30): камеру не перенастраивали ({mode:?})"
    );
    let needed = rig.recorder.armed_spec().expect("взведено").pool_demand();
    assert!(
        needed.look_ahead_frames > 0 || mode == StabilizationMode::Off,
        "активная стабилизация просит look-ahead ({mode:?})"
    );
    assert!(
        latched_before.look_ahead_frames >= needed.look_ahead_frames
            && latched_before.in_flight_frames >= needed.in_flight_frames,
        "пул потока фото {latched_before:?} покрывает запись {needed:?} ({mode:?})"
    );
    assert_eq!(
        rig.pool.latched_by_current_stream(),
        latched_before,
        "поток не перезапускался: действующий пул тот же"
    );
    assert_eq!(rig.recorder.preview_pool_demand_effect(), PoolDemandEffect::InEffect);
    assert_eq!(
        rig.recorder.preview_pool_demand_shortfalls(),
        0,
        "нехватки пула нет ({mode:?})"
    );
    assert!(matches!(rig.handle.status().state, CameraState::Streaming { .. }));
}

#[test]
fn entering_4k30_stabilized_from_photo_on_the_same_stream_mode_finds_the_look_ahead_room_already_in_the_pool() {
    // Решение владельца 09.12: запас look-ahead лежит в базе потока PHOTO с самого начала. 4K30 делит с PHOTO режим
    // сенсора 4:3 @ 30, камеру не перенастраивают — раньше Standard@30 из-за этого оставался без запаса look-ahead.
    for mode in [StabilizationMode::Standard, StabilizationMode::Horizon] {
        let mut rig = ArmRig::start();
        assert_4k30_from_photo_needs_no_restart_and_the_pool_is_enough(&mut rig, mode);
    }
}

#[test]
fn the_photo_baseline_covers_horizon_at_4k30_even_with_the_heaviest_budgets() {
    for mode in [StabilizationMode::Standard, StabilizationMode::Horizon] {
        let mut rig = ArmRig::start_with(budgets_200_ms(), ArmingTiming::default());
        assert_eq!(
            rig.plan.photo_baseline().look_ahead_frames,
            6,
            "200 мс при 30 к/с — 6 кадров look-ahead в базе потока фото"
        );
        assert_4k30_from_photo_needs_no_restart_and_the_pool_is_enough(&mut rig, mode);
    }
}

#[test]
fn entering_4k60_from_a_photo_stream_at_60_fps_needs_no_restart_either() {
    // Продуктовый поток фото — 4:3 @ 60 (автозапуск видоискателя): режим 4K60 на нём взводится как есть, и без запаса
    // в базе стабилизированная запись шла бы без look-ahead.
    let plan = VideoPoolPlan::new(
        StabilizationLatencyBudgets::DEFAULT,
        PhotoStreamRate::MatchesFileRate(VideoFps::Fps60),
    );
    let mut rig = ArmRig::start_on_photo_stream(VideoFps::Fps60, plan, ArmingTiming::default());
    let configures_before = rig.configures();
    let baseline = rig.plan.photo_baseline();
    assert_eq!(
        baseline.look_ahead_frames, 8,
        "Action/Horizon при 60 к/с по умолчанию (в 4K60 доступен Action: Horizon выше 30 к/с в 4K недоступен)"
    );

    let outcome = rig
        .recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Action,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("взвод");

    assert_eq!(outcome, ArmOutcome::Armed);
    assert_eq!(
        rig.configures(),
        configures_before,
        "тот же режим потока: перезапуска нет"
    );
    let needed = rig.recorder.armed_spec().expect("взведено").pool_demand();
    assert_eq!(needed.look_ahead_frames, 8);
    assert_eq!(rig.pool.latched_by_current_stream(), baseline);
    assert_eq!(rig.recorder.preview_pool_demand_effect(), PoolDemandEffect::InEffect);
    assert_eq!(rig.recorder.preview_pool_demand_shortfalls(), 0);
}

#[test]
fn a_photo_stream_created_without_look_ahead_room_is_reported_but_the_arm_still_happens() {
    // Поток фото создан без запаса look-ahead (план говорит «частота потока не частота файла»), а режим 4K30 на нём
    // всё же совпал по режиму сенсора: камера не перенастраивается, а в `camera-core` нет команды «перезапусти
    // поток». Нехватка пула НЕ запрещает взвод: она считается, предупреждает и видна в итоге.
    let plan = VideoPoolPlan::new(StabilizationLatencyBudgets::DEFAULT, PhotoStreamRate::MatchesNoFileRate);
    let mut rig = ArmRig::start_on_photo_stream(VideoFps::Fps30, plan, ArmingTiming::default());
    let configures_before = rig.configures();
    let latched_before = rig.pool.latched_by_current_stream();
    assert_eq!(latched_before.look_ahead_frames, 0);

    let outcome = rig
        .recorder
        .arm_preview(&video_arm_request_at(
            VideoFps::Fps30,
            StabilizationMode::Standard,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("взвод не должен упираться в нехватку пула");

    assert_eq!(outcome, ArmOutcome::Armed);
    assert!(
        rig.recorder.is_preview_armed(),
        "превью взведено несмотря на нехватку пула"
    );
    assert_eq!(
        rig.configures(),
        configures_before,
        "тот же режим потока: перезапуска нет"
    );
    let wanted = rig.recorder.armed_spec().expect("взведено").pool_demand();
    assert!(wanted.look_ahead_frames > latched_before.look_ahead_frames);
    assert_eq!(
        rig.pool.latched_by_current_stream(),
        latched_before,
        "действующий поток остался с прежним пулом — это и есть разрыв"
    );
    assert_eq!(
        rig.recorder.preview_pool_demand_effect(),
        PoolDemandEffect::NotInEffectYet {
            wanted,
            in_effect: latched_before,
            cause: PoolShortfallCause::SameStreamMode,
        }
    );
    assert_eq!(rig.recorder.preview_pool_demand_shortfalls(), 1);
}

#[test]
fn shrinking_or_equal_demand_without_a_restart_is_not_a_shortfall() {
    let mut rig = ArmRig::start();
    rig.recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Action,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("взвод на глубокий режим");
    rig.recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Standard,
            CameraSetup::VideoMode,
            PORTRAIT,
        ))
        .expect("перевзвод на мелкий режим");
    assert_eq!(rig.recorder.preview_pool_demand_effect(), PoolDemandEffect::InEffect);
    assert_eq!(rig.recorder.preview_pool_demand_shortfalls(), 0);
}

#[test]
fn quick_take_keeps_the_stream_by_decision_q4_and_its_in_flight_frames_are_already_in_the_pool() {
    let mut rig = ArmRig::start();
    let configures_before = rig.configures();
    let latched_before = rig.pool.latched_by_current_stream();
    rig.recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Off,
            CameraSetup::KeepCurrentStream,
            PORTRAIT,
        ))
        .expect("взвод QuickTake");

    assert_eq!(
        rig.configures(),
        configures_before,
        "QuickTake камеру не перенастраивает (решение Q4)"
    );
    // Шаги в полёте QuickTake лежат в пуле потока фото с первого кадра, поэтому нехватки нет и перезапуск не нужен.
    let wanted = rig.recorder.armed_spec().expect("взведено").pool_demand();
    assert!(wanted.in_flight_frames > 0);
    assert!(latched_before.in_flight_frames >= wanted.in_flight_frames);
    assert_eq!(rig.pool.latched_by_current_stream(), latched_before);
    assert_eq!(rig.recorder.preview_pool_demand_effect(), PoolDemandEffect::InEffect);
    assert_eq!(rig.recorder.preview_pool_demand_shortfalls(), 0);
    // Камера исправна и идёт потоком.
    assert!(matches!(rig.handle.status().state, CameraState::Streaming { .. }));
}
