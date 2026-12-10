//! Интеграционные тесты опоры горизонта и покадрового отчёта о крене:
//! горизонт без датчика гравитации, позднее появление вертикали, честный признак «на пределе».

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "интеграционные тесты"
)]

#[path = "common/mod.rs"]
mod common;

use camera_contract::geometry::PixelSize;
use camera_motion::OpticalStabilization;
use video_contract::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings,
};
use video_stabilization::{
    AutoZoomPolicy, HorizonLevelingCropPolicy, HorizonReference, LevelingStatus, StabilizationLatencyBudgets,
    StabilizedFrame, StabilizerConfig, StabilizerConfigSpec, StabilizerOutput, VideoStabilizer, look_ahead_frames,
};

use common::{
    HandheldShot, assert_zero_black_pixels, frame_rotation_in_buffer_rad, main_camera_geometry, synthesize_gyro,
};

/// «Вверх» в осях устройства для телефона в альбомной ориентации, заваленного на `tilt_deg` вокруг оси объектива.
fn landscape_up_tilted(tilt_deg: f64) -> [f64; 3] {
    let tilt = tilt_deg.to_radians();
    [tilt.cos(), tilt.sin(), 0.0]
}

fn horizon_config(behavior: HorizonBehavior) -> StabilizerConfig {
    StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Horizon,
            sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
            pan_response: PanResponseCurve::AdaptiveRelease,
        },
        horizon_behavior: behavior,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: look_ahead_frames(
            StabilizationMode::Horizon,
            video_contract::VideoFps::Fps60,
            StabilizationLatencyBudgets::DEFAULT,
        ),
        ..StabilizerConfigSpec::default()
    })
    .expect("horizon cfg")
}

/// Какие кадры получают показание гравитации.
#[derive(Clone, Copy)]
enum GravityFeed {
    Never,
    FromFrame(u64),
}

fn record(
    shot: &HandheldShot<'_>,
    config: StabilizerConfig,
    frames: u64,
    gravity: GravityFeed,
) -> Vec<StabilizedFrame> {
    let mut stabilizer = VideoStabilizer::new(config);
    stabilizer.ingest_gyro_samples(shot.gyro);
    let mut ready = Vec::new();
    let mut collect = |output: StabilizerOutput| match output {
        StabilizerOutput::Ready(frame) => ready.push(frame),
        StabilizerOutput::Buffering { .. } => {}
        other => panic!("неожиданный результат стабилизатора: {other:?}"),
    };
    for frame_id in 0..frames {
        let sample = match gravity {
            GravityFeed::Never => None,
            GravityFeed::FromFrame(first) => (frame_id >= first).then(|| shot.gravity(frame_id)),
        };
        collect(stabilizer.push_frame(shot.input(frame_id), sample));
    }
    stabilizer.flush().into_iter().for_each(&mut collect);
    assert_eq!(ready.len() as u64, frames, "каждый поданный кадр обязан выйти");
    ready
}

fn peak_to_peak(values: impl Iterator<Item = f64>) -> f64 {
    let (low, high) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
        (low.min(value), high.max(value))
    });
    high - low
}

#[test]
fn horizon_without_gravity_smooths_roll_and_reports_missing_reference() {
    // Телефон дрожит по крену ±2° с частотой 3 Гц; датчик гравитации не дал ни одного показания.
    // Раньше в режиме Horizon крен при этом выбрасывался из сглаживания и вся дрожь шла в файл.
    let shake_rate = std::f64::consts::TAU * 3.0;
    let gyro = synthesize_gyro(3_000_000_000, |t_s| {
        [0.0, 0.0, 2.0_f64.to_radians() * shake_rate * (shake_rate * t_s).cos()]
    });
    let shot = HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(1920, 1080),
        initial_up_in_device: landscape_up_tilted(0.0),
    };
    let frames = record(
        &shot,
        horizon_config(HorizonBehavior::Full360Lock),
        150,
        GravityFeed::Never,
    );

    // Середина ролика: окно фильтра заполнено с обеих сторон.
    let steady = &frames[30..120];
    let picture_shake = peak_to_peak(steady.iter().map(|frame| shot.file_horizon_tilt_deg(frame)));
    assert!(
        picture_shake < 0.55 * 4.0,
        "дрожь крена 4° размаха обязана сглаживаться как в Action, в картинке осталось {picture_shake:.2}°"
    );
    for frame in &frames {
        assert_zero_black_pixels(&frame.warp_grid, "Horizon без вертикали");
        assert_eq!(frame.horizon.reference(), HorizonReference::Unavailable);
        assert!(
            frame.horizon.is_missing_reference(),
            "экран обязан узнать, что горизонт держать нечем"
        );
        assert_eq!(frame.horizon.camera_roll_rad(), None);
        assert_eq!(frame.horizon.leveling(), LevelingStatus::Level);
        // Выравнивания нет — превью показывает кадр файла как есть, стабилизация дрожи в нём остаётся.
        assert_eq!(frame.horizon.preview_counter_rotation_rad(), 0.0);
    }
    let applied_roll_swing = peak_to_peak(steady.iter().map(|frame| frame.horizon.applied_roll_rad().to_degrees()));
    assert!(
        applied_roll_swing > 1.5,
        "стабилизатор обязан крутить кадр против дрожи: {applied_roll_swing:.2}°"
    );
}

#[test]
fn gravity_arriving_within_the_look_ahead_window_levels_the_very_first_frame() {
    // Так бывает при каждом старте: датчик гравитации запускается вместе со стабилизатором и первое
    // показание приходит на 2–3 кадра позже первого кадра. Кадры выдаются с задержкой очереди look-ahead,
    // поэтому к выдаче первого кадра вертикаль уже известна — ролик обязан быть ровным с первого кадра.
    let gyro = synthesize_gyro(2_000_000_000, |t_s| {
        // Телефон при этом ещё и покачивается по крену: перенос вертикали назад обязан это учесть.
        [0.0, 0.0, 0.3 * (std::f64::consts::TAU * 1.5 * t_s).cos()]
    });
    let shot = HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(1920, 1080),
        initial_up_in_device: landscape_up_tilted(12.0),
    };
    let frames = record(
        &shot,
        horizon_config(HorizonBehavior::Full360Lock),
        60,
        GravityFeed::FromFrame(3),
    );

    for frame in &frames {
        let tilt = shot.file_horizon_tilt_deg(frame);
        assert!(
            tilt.abs() < 0.5,
            "кадр {}: горизонт завален на {tilt:.2}°",
            frame.frame_id
        );
        assert_eq!(
            frame.horizon.reference(),
            HorizonReference::Gravity,
            "кадр {}",
            frame.frame_id
        );
        assert!(!frame.horizon.is_missing_reference());
    }
}

#[test]
fn late_gravity_engages_levelling_without_a_jump() {
    // Телефон неподвижен и завален на 12°. Первые 40 кадров вертикали нет, затем датчик гравитации заработал.
    let gyro = synthesize_gyro(3_000_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(1920, 1080),
        initial_up_in_device: landscape_up_tilted(12.0),
    };
    let frames = record(
        &shot,
        horizon_config(HorizonBehavior::Full360Lock),
        150,
        GravityFeed::FromFrame(40),
    );

    let tilt: Vec<f64> = frames.iter().map(|frame| shot.file_horizon_tilt_deg(frame)).collect();
    assert!(
        (tilt[20].abs() - 12.0).abs() < 0.2,
        "без вертикали кадр не выравнивается: {:.2}°",
        tilt[20]
    );
    assert!(frames[20].horizon.is_missing_reference());
    assert_eq!(frames[20].horizon.preview_counter_rotation_rad(), 0.0);
    // Угол для превью нарастает вместе с включением удержания и приходит к полному повороту кадра.
    let preview: Vec<f64> = frames
        .iter()
        .map(|frame| frame.horizon.preview_counter_rotation_rad().to_degrees())
        .collect();
    let largest_preview_step = preview
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs())
        .fold(0.0, f64::max);
    assert!(
        largest_preview_step < 1.5,
        "угол превью прыгнул на {largest_preview_step:.2}°"
    );
    assert!(
        (preview[140] - frame_rotation_in_buffer_rad(&frames[140].warp_grid).to_degrees()).abs() < 0.2,
        "угол превью {:.2}° обязан совпасть с поворотом кадра в буфере",
        preview[140]
    );
    assert!((preview[140].abs() - 12.0).abs() < 0.5);
    assert!(tilt[140].abs() < 0.5, "с вертикалью горизонт ровный: {:.2}°", tilt[140]);
    assert_eq!(frames[140].horizon.reference(), HorizonReference::Gravity);

    // Включение удержания — плавный поворот, а не скачок на все 12° за один кадр.
    let largest_step = tilt
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs())
        .fold(0.0, f64::max);
    assert!(
        largest_step < 1.5,
        "горизонт включился скачком: {largest_step:.2}° за кадр"
    );
    // Пока удержание включается, это не «предел выравнивания».
    assert!(frames.iter().all(|frame| !frame.horizon.is_leveling_at_limit()));
}

#[test]
fn report_matches_frame_geometry_and_flags_the_leveling_limit_in_4k() {
    let gyro = synthesize_gyro(2_000_000_000, |_| [0.0, 0.0, 0.0]);
    let shot_at = |tilt_deg: f64| HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device: landscape_up_tilted(tilt_deg),
    };

    // 10° — внутри предела 4K Leveling: горизонт ровный, упора нет.
    let within = shot_at(10.0);
    let frame = &record(
        &within,
        horizon_config(HorizonBehavior::Leveling),
        60,
        GravityFeed::FromFrame(0),
    )[40];
    assert!(within.file_horizon_tilt_deg(frame).abs() < 0.3);
    assert_eq!(frame.horizon.leveling(), LevelingStatus::Level);
    let report_tilt = frame
        .horizon
        .file_horizon_tilt_rad()
        .expect("вертикаль есть")
        .to_degrees();
    assert!(report_tilt.abs() < 0.3, "отчёт: {report_tilt:.2}°");
    // Угол встречного поворота превью — это ровно поворот кадра файла в буфере сенсора (знак и величина).
    let in_buffer = frame_rotation_in_buffer_rad(&frame.warp_grid);
    assert!(
        (frame.horizon.preview_counter_rotation_rad() - in_buffer).abs() < 0.2_f64.to_radians(),
        "отчёт {:.2}°, геометрия {:.2}°",
        frame.horizon.preview_counter_rotation_rad().to_degrees(),
        in_buffer.to_degrees()
    );
    assert!((in_buffer.abs().to_degrees() - 10.0).abs() < 0.3);
    let camera_roll = frame.horizon.camera_roll_rad().expect("вертикаль есть");
    assert!((camera_roll + frame.horizon.applied_roll_rad()).abs() < 0.3_f64.to_radians());

    // 45° — за пределом ±30°: отчёт честно говорит «на пределе» и на сколько завален горизонт в файле.
    let beyond = shot_at(45.0);
    let frame = &record(
        &beyond,
        horizon_config(HorizonBehavior::Leveling),
        60,
        GravityFeed::FromFrame(0),
    )[40];
    assert_zero_black_pixels(&frame.warp_grid, "4K Leveling за пределом");
    let geometric_tilt = beyond.file_horizon_tilt_deg(frame);
    assert!(
        (12.0..=20.0).contains(&geometric_tilt.abs()),
        "остаточный завал {geometric_tilt:.2}°"
    );
    match frame.horizon.leveling() {
        LevelingStatus::AtLimit { residual_roll_rad } => assert!(
            (residual_roll_rad.abs().to_degrees() - geometric_tilt.abs()).abs() < 0.3,
            "отчёт {:.2}° против геометрии {geometric_tilt:.2}°",
            residual_roll_rad.to_degrees()
        ),
        LevelingStatus::Level => panic!("кадр за пределом обязан сообщить об упоре"),
    }
    let in_buffer = frame_rotation_in_buffer_rad(&frame.warp_grid);
    assert!((frame.horizon.preview_counter_rotation_rad() - in_buffer).abs() < 0.2_f64.to_radians());
}

#[test]
fn report_follows_the_final_correction_when_the_sensor_edge_cuts_the_roll() {
    // Телефон завален на 80°: выравнивание просит предельный крен, при котором запаса сенсора нет совсем.
    // Оптический центр камеры смещён от середины сенсора, страховочный авто-зум выключен — границе сенсора
    // приходится урезать и сам крен. Отчёт обязан сообщать крен, который реально вошёл в кадр, а не тот,
    // который хотелось применить: по нему превью поворачивает картинку.
    let gyro = synthesize_gyro(2_000_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device: landscape_up_tilted(80.0),
    };
    let config = StabilizerConfig::new(StabilizerConfigSpec {
        auto_zoom: AutoZoomPolicy::Disabled,
        ..horizon_config(HorizonBehavior::Leveling).spec()
    })
    .expect("leveling without auto zoom");
    let frame = &record(&shot, config, 60, GravityFeed::FromFrame(0))[40];

    assert_zero_black_pixels(&frame.warp_grid, "предельный крен без авто-зума");
    let in_buffer = frame_rotation_in_buffer_rad(&frame.warp_grid);
    assert!(
        (frame.horizon.preview_counter_rotation_rad() - in_buffer).abs() < 0.1_f64.to_radians(),
        "отчёт {:.2}°, в кадре {:.2}°",
        frame.horizon.preview_counter_rotation_rad().to_degrees(),
        in_buffer.to_degrees()
    );
    // Сценарий обязан действительно упереть крен в границу сенсора: в кадр вошло заметно меньше
    // предельного геометрического угла (≈30.2° при кропе 1.32).
    assert!(
        in_buffer.abs().to_degrees() < 29.5,
        "крен в кадре {:.2}°",
        in_buffer.to_degrees()
    );
    assert!(frame.horizon.is_leveling_at_limit());
    let residual = frame
        .horizon
        .file_horizon_tilt_rad()
        .expect("вертикаль есть")
        .to_degrees();
    assert!(
        (residual.abs() - shot.file_horizon_tilt_deg(frame).abs()).abs() < 0.3,
        "остаточный завал в отчёте {residual:.2}° против геометрии {:.2}°",
        shot.file_horizon_tilt_deg(frame)
    );
}
