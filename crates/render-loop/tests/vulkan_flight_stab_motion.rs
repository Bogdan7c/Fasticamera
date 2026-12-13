//! Стабилизация с НАСТОЯЩИМ движением на настоящем `VulkanDisplayBackend` (RADV): известный поворот телефона
//! (сценарий гироскопа 400 Гц на настоящем `MotionRing`) идёт через настоящий стабилизатор и настоящую GPU-цепочку в
//! настоящий журнал, а тест сверяет записанное с независимым расчётом по сценарию.
//!
//! Что доказывается (проверяется то, что легло в файл журнала и в картинку, а не вызовы):
//! * T1: синусоидальная тряска даёт в `stab_frame.correction` поправку противоположного знака и того же размера
//!   (с поправкой на сглаживание окна), а `stab_input.push.step_rotation` равен повороту сценария за кадр;
//! * T2: «рывок» за запас даёт упор (`clamped` и `grid_boundary_flag`) на кадрах рывка и только около них, запас до края
//!   на них ≈ безопасному отступу, сводка шейдера `video_warp` видит край со стороны рывка, а картинка остаётся целой;
//! * T4: смена режима до записи видна двумя `stab_config{created}`, записи кадров несут свой режим;
//! * «проводка» (медленный плавный поворот) в стенде задаётся слагаемым `Flick` с большой длительностью;
//! * T6: каждый отсчёт источника лежит в `gyro_samples` ровно один раз, подложенная дыра — ровно одна.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod motion_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use live_orientation_rig::SpecOptions;
use motion_rig::picture::{damaged_edges, with_black_bottom_edge, with_stretched_left_edge};
use motion_rig::presets::{FLICK_DURATION_S, FLICK_START_S, SAFETY_MARGIN_PX, action_options, flick_scenario};
use motion_rig::scenario::{CAMERA_FROM_DEVICE, DeviceAxis, GyroScenario, MotionTerm};
use motion_rig::stab_journal::{StabRecords, integer, number, triple};
use motion_rig::{RunPlan, run};
use serde_json::Value;
use video_contract::StabilizationMode;

/// Остаточный коэффициент параболического окна Уэлча (форма окна `Action` при чувствительности `50`) на частоте
/// `omega` при полуширине `half_width_s`: какая доля гармоники тряски проходит в сглаженную траекторию (со знаком).
/// `K(x) = 3·(sin x − x·cos x) / x³`, `x = ω·H`. Поправка гасит тряску не полностью: `поправка = −(1 − K)·поза`.
fn welch_residual_gain(omega_rad_s: f64, half_width_s: f64) -> f64 {
    let x = omega_rad_s * half_width_s;
    3.0 * (x.sin() - x * x.cos()) / x.powi(3)
}

/// Выходные ключи `(seq, sensor_ns)` записей вида `kind` (для связи записей разных видов одного кадра).
fn key_of(record: &Value) -> (u64, i64) {
    (
        record["seq"].as_u64().expect("seq"),
        record["sensor_ns"].as_i64().expect("sensor_ns"),
    )
}

// ---- сценарий ----

#[test]
fn the_scenario_rate_is_the_derivative_of_its_angle_for_every_term() {
    let scenario = GyroScenario::still()
        .with_motion(
            DeviceAxis::X,
            MotionTerm::Shake {
                amplitude_rad: 0.02,
                frequency_hz: 7.0,
                starts_at_s: 0.1,
            },
        )
        .with_motion(
            DeviceAxis::Y,
            MotionTerm::Flick {
                total_rad: 0.5,
                starts_at_s: 0.4,
                duration_s: 0.2,
            },
        );
    let step = 1e-6;
    for t_s in [0.05, 0.13, 0.31, 0.45, 0.55, 0.9] {
        let before = scenario.device_angle_rad(t_s - step);
        let after = scenario.device_angle_rad(t_s + step);
        let analytic = scenario.device_rate_rad_per_s(t_s);
        for axis in 0..3 {
            let numeric = (after[axis] - before[axis]) / (2.0 * step);
            assert!(
                (numeric - analytic[axis]).abs() < 1e-3,
                "t={t_s} ось {axis}: численно {numeric}, аналитически {}",
                analytic[axis]
            );
        }
    }
}

// ---- T1: известный поворот ----

#[test]
fn a_sine_shake_gives_the_opposite_correction_of_the_scenarios_own_size_and_the_measured_step_rotation() {
    let amplitude_rad = 1.0_f64.to_radians();
    let frequency_hz = 6.0;
    // Тряска вокруг оси устройства `x`: это ось камеры `y` (панорама вправо-влево), по которой и ждём поправку.
    let scenario = GyroScenario::still().with_motion(
        DeviceAxis::X,
        MotionTerm::Shake {
            amplitude_rad,
            frequency_hz,
            starts_at_s: 0.0,
        },
    );
    let mut plan = RunPlan::new("stab-motion-shake", scenario, action_options());
    plan.recorded_frames = 150;
    let Some(outcome) = run(plan) else {
        return;
    };
    let stab = StabRecords::of(&outcome.file);
    let instance = stab.recording_instance();
    let inputs = stab.inputs(instance);
    let frames = stab.frames(instance);

    // Кадры стенда несут выдержку 10 мс и перекос затвора 5 мс (`offer_with_noise`), а не запасные 8 мс и ноль: тайминг
    // «момента кадра» берётся из паспорта.
    for input in &inputs {
        let timing = &input["timing"];
        assert_eq!(timing["fallback"], "none", "{input}");
        assert_eq!(
            (integer(timing, "exposure_ns"), integer(timing, "readout_skew_ns")),
            (10_000_000, 5_000_000),
            "{input}"
        );
    }

    // Геометрия: оси гироскопа журнала совпадают с независимо выведенной матрицей; фокус — из профиля движения стенда
    // (1000 px, запасное `0,85·ширина` = 435 px НЕ использовано).
    let geometry = &inputs[0]["geometry"];
    let axes: Vec<f64> = geometry["gyro_axes"]
        .as_array()
        .expect("оси")
        .iter()
        .map(|value| value.as_f64().expect("число"))
        .collect();
    let expected_axes: Vec<f64> = CAMERA_FROM_DEVICE.iter().flatten().copied().collect();
    assert_eq!(axes, expected_axes, "матрица осей стабилизатора = выведенная вручную");
    assert_eq!(number(geometry, "focal_px"), 1000.0, "фокус из профиля, не запасной");

    // Сглаживание окна: полуширина из записи кадра, остаточный коэффициент — формула окна по независимому выводу.
    let omega = std::f64::consts::TAU * frequency_hz;
    let half_width_s = number(&frames[60]["look_ahead"], "half_width_ns") / 1e9;
    let residual = welch_residual_gain(omega, half_width_s);
    assert!(
        residual.abs() < 0.15,
        "частота тряски выше полосы окна: остаток {residual}"
    );

    // Установившиеся кадры: 100 выходных кадров = ровно 10 периодов тряски (60 к/с, 6 Гц), мимо разгона окна.
    let steady: Vec<&Value> = frames
        .iter()
        .copied()
        .filter(|frame| (45..145).contains(&integer(frame, "frame_id")))
        .collect();
    assert_eq!(steady.len(), 100);
    let mut worst_rad = 0.0_f64;
    let mut opposite_checked = 0;
    let mut correction_swing = 0.0_f64;
    for frame in &steady {
        let input = stab.input_of(instance, frame["frame_id"].as_u64().expect("frame_id"));
        let pose = StabRecords::scenario_pose_at(&outcome.scenario, input);
        let correction = triple(frame, "correction");
        // Поправка = −(1 − K)·поза по оси камеры y; по остальным осям движения нет.
        let expected_y = -(1.0 - residual) * pose[1];
        worst_rad = worst_rad.max((correction[1] - expected_y).abs());
        assert!(
            correction[0].abs() < 1e-6 && correction[2].abs() < 1e-6,
            "{correction:?}"
        );
        correction_swing = correction_swing.max(correction[1].abs());
        if pose[1].abs() > 0.5 * amplitude_rad {
            opposite_checked += 1;
            assert!(
                correction[1] * pose[1] < 0.0,
                "поправка обязана быть противоположного знака: поправка {} поза {}",
                correction[1],
                pose[1]
            );
        }
    }
    // Допуск: 2 % амплитуды на дискретность кадров и взвешивание окна по кадрам (на стенде расхождение ≈ 0,2 %).
    let tolerance_rad = 0.02 * amplitude_rad;
    eprintln!(
        "T1: амплитуда {amplitude_rad:.5} рад, остаток окна K={residual:.4}, размах поправки {correction_swing:.5} рад, \
         наибольшее расхождение поправки {worst_rad:.2e} рад (допуск {tolerance_rad:.2e})"
    );
    assert!(
        worst_rad <= tolerance_rad,
        "поправка расходится с независимым расчётом на {worst_rad} рад при допуске {tolerance_rad} рад"
    );
    assert!(opposite_checked > 40, "кадров с заметной позой: {opposite_checked}");
    assert!(
        (0.9 * amplitude_rad..1.2 * amplitude_rad).contains(&correction_swing),
        "размах поправки того же порядка, что амплитуда: {correction_swing} при амплитуде {amplitude_rad}"
    );

    // Измеренный поворот за кадр: разность позы сценария в моменты соседних кадров (оси камеры).
    let mut worst_step_rad = 0.0_f64;
    let mut stepped = 0;
    for pair in inputs.windows(2) {
        let (previous, current) = (pair[0], pair[1]);
        if current["frame_id"].as_u64() != previous["frame_id"].as_u64().map(|id| id + 1)
            || current["push"]["coverage"] != "ok"
            || integer(&current["push"], "step_dt_ns") == 0
        {
            continue;
        }
        let pose_now = StabRecords::scenario_pose_at(&outcome.scenario, current);
        let pose_before = StabRecords::scenario_pose_at(&outcome.scenario, previous);
        let step = triple(&current["push"], "step_rotation");
        for axis in 0..3 {
            worst_step_rad = worst_step_rad.max((step[axis] - (pose_now[axis] - pose_before[axis])).abs());
        }
        stepped += 1;
    }
    eprintln!("T1: шагов сверено {stepped}, наибольшее расхождение step_rotation {worst_step_rad:.2e} рад");
    assert!(stepped > 100, "сверено шагов: {stepped}");
    // Допуск шага: 1 % амплитуды (шаг за кадр порядка 0,6 амплитуды; расхождение — дискретность гироскопа 400 Гц).
    assert!(
        worst_step_rad <= 0.01 * amplitude_rad,
        "step_rotation расходится с поворотом сценария за кадр на {worst_step_rad} рад"
    );
    assert_eq!(outcome.file.records_lost, 0);
}

// ---- T2: рывок за запас ----

/// Четверти пикселя сенсора: единица `edge_margin_q4_min` сводки `video_warp`.
fn q4_of_px(pixels: f64) -> i64 {
    (pixels * 4.0).round() as i64
}

fn zone_values(summary: &Value, field: &str) -> Vec<i64> {
    summary["zones"][field]
        .as_array()
        .unwrap_or_else(|| panic!("нет поля {field}: {summary}"))
        .iter()
        .map(|value| value.as_i64().expect("число зоны"))
        .collect()
}

#[test]
fn a_flick_beyond_the_reserve_clamps_at_the_flick_frames_only_and_the_picture_keeps_its_edges() {
    let mut plan = RunPlan::new("stab-motion-flick", flick_scenario(), action_options());
    plan.recorded_frames = 150;
    plan.capture_pictures = true;
    plan.extra_layers = frame_journal::LayerSet::empty();
    let Some(outcome) = run(plan) else {
        return;
    };
    let stab = StabRecords::of(&outcome.file);
    let instance = stab.recording_instance();
    let frames = stab.frames(instance);
    let summaries: Vec<&Value> = outcome
        .file
        .of_kind("shader_summary")
        .into_iter()
        .filter(|record| record["stage"] == "video_warp")
        .collect();
    let steps = outcome.file.of_kind("video_step");
    assert_eq!(summaries.len(), steps.len(), "сводка video_warp на каждый шаг видео");
    // Картинка после кадра записи связана с шагом по номеру: k-й кадр видео-ISP — k-й `video_step` файла. Счётчик
    // диагностики читается после стопа, а запись шага — на ходу хвоста, поэтому допускается один шаг хвоста сверх.
    assert!(
        (outcome.rendered_frames_total..=outcome.rendered_frames_total + 1).contains(&(steps.len() as u64)),
        "шаги журнала {} и кадры видео-ISP {}",
        steps.len(),
        outcome.rendered_frames_total
    );

    // Кадры рывка: от «будущего» окна до конца рывка плюс возврат смещения (сглаженная траектория догоняет камеру).
    let future_span_s = number(&frames[40]["look_ahead"], "future_span_ns") / 1e9;
    let window_from_s = FLICK_START_S - future_span_s - 0.05;
    let window_to_s = FLICK_START_S + FLICK_DURATION_S + 0.3;
    let seconds = |frame: &Value| (integer(frame, "sensor_ns") - viewfinder_rig::GRAY_TS) as f64 / 1e9;

    // Спокойный запас до рывка: геометрический, один на все кадры.
    let calm: Vec<&&Value> = frames.iter().filter(|frame| seconds(frame) < window_from_s).collect();
    assert!(calm.len() > 40, "спокойных кадров до рывка: {}", calm.len());
    let calm_margin_px = number(calm[0], "edge_margin_px");
    assert!(calm_margin_px > 30.0, "запас в покое велик: {calm_margin_px}");
    for frame in &calm {
        assert!(
            frame["clamped"] == false && frame["grid_boundary_flag"] == false,
            "в покое упора нет: {frame}"
        );
        assert!(
            (number(frame, "edge_margin_px") - calm_margin_px).abs() < 1e-3,
            "{frame}"
        );
    }

    // Упор — на кадрах рывка и только около них.
    let clamped: Vec<&&Value> = frames.iter().filter(|frame| frame["clamped"] == true).collect();
    eprintln!(
        "T2: кадров с упором {} (frame_id {:?}), запас в покое {calm_margin_px:.2} px, окно рывка [{window_from_s:.3}, {window_to_s:.3}] с",
        clamped.len(),
        clamped
            .iter()
            .map(|frame| frame["frame_id"].as_u64().unwrap_or(0))
            .collect::<Vec<_>>()
    );
    assert!(
        clamped.len() >= 6,
        "рывок обязан дать упор на нескольких кадрах: {}",
        clamped.len()
    );
    for frame in &clamped {
        let at = seconds(frame);
        assert!(
            (window_from_s..=window_to_s).contains(&at),
            "упор вне окна рывка [{window_from_s:.3}, {window_to_s:.3}] с: кадр {} на {at:.3} с",
            frame["frame_id"]
        );
        assert_eq!(
            frame["grid_boundary_flag"], true,
            "старый счётчик упора (`grid_boundary_flag`) видит тот же кадр: {frame}"
        );
        let [swing_x, swing_y, roll] = triple(frame, "limiter");
        assert!(
            swing_x.hypot(swing_y) + roll.abs() > 1e-3,
            "упор без смещения ограничителя: {frame}"
        );
    }
    // Сверка со старой диагностикой на НЕнулевых числах (критерий 1 сессии 03): кадров с флагом «сетка у границы» в
    // журнале ровно столько, сколько насчитал старый счётчик `frames_at_bounds_limit`. Экземпляр один, журнал идёт с
    // первого кадра, поэтому сравнивается всё целиком, без окон.
    let boundary_in_journal = frames
        .iter()
        .filter(|frame| frame["grid_boundary_flag"] == true)
        .count() as u64;
    let boundary_by_diagnostics = outcome.diagnostics.stabilizer_health.frames_at_bounds_limit();
    assert!(
        boundary_by_diagnostics >= 6,
        "старый счётчик упора видит рывок: {boundary_by_diagnostics}"
    );
    assert_eq!(
        boundary_in_journal, boundary_by_diagnostics,
        "журнал и старый счётчик `frames_at_bounds_limit` насчитали разное число кадров у границы"
    );
    assert!(
        frames
            .iter()
            .filter(|frame| frame["grid_boundary_flag"] == true)
            .all(|frame| frame["clamped"] == true),
        "grid_boundary_flag без clamped (горизонт выключен)"
    );
    // Ограничитель держит: ни один кадр не заходит за безопасный отступ, а у края запас равен отступу, а не нулю.
    for frame in &frames {
        assert!(
            number(frame, "edge_margin_px") >= SAFETY_MARGIN_PX - 1e-3,
            "кадр {} вышел за безопасный отступ: {} px",
            frame["frame_id"],
            frame["edge_margin_px"]
        );
    }
    let at_edge: Vec<&&Value> = frames
        .iter()
        .filter(|frame| number(frame, "edge_margin_px") < SAFETY_MARGIN_PX + 0.1)
        .collect();
    assert!(
        at_edge.len() >= 2,
        "рывок обязан довести выборку до края: {}",
        at_edge.len()
    );
    // У края кадр держится автозумом, а когда зума не хватает, ограничитель отступает смещением (тогда `clamped`):
    // один автозум упором не считается и виден в `auto_zoom`.
    for frame in &at_edge {
        assert!(
            frame["clamped"] == true || number(frame, "auto_zoom") > 1.0 + 1e-6,
            "у края без упора и без автозума: {frame}"
        );
    }
    assert!(
        at_edge.iter().any(|frame| frame["clamped"] == true),
        "рывок обязан довести дело до упора со смещением ограничителя"
    );

    // Сводка шейдера: на кадрах у края зона со стороны рывка видит запас ≈ отступу, на спокойных кадрах запас велик.
    let summary_of = |frame: &Value| -> &Value {
        summaries
            .iter()
            .copied()
            .find(|summary| key_of(summary) == key_of(frame))
            .unwrap_or_else(|| panic!("нет сводки video_warp для {frame}"))
    };
    for frame in &calm {
        let summary = summary_of(frame);
        let margins = zone_values(summary, "edge_margin_q4_min");
        let narrowest = *margins.iter().min().expect("зоны");
        assert!(
            narrowest >= q4_of_px(calm_margin_px - 1.0),
            "в покое каждая зона далеко от края: {margins:?}"
        );
        assert!(
            zone_values(summary, "still_shift_q4_max")
                .iter()
                .all(|&shift| shift == 0),
            "{summary}"
        );
    }
    for frame in &at_edge {
        let summary = summary_of(frame);
        let margins = zone_values(summary, "edge_margin_q4_min");
        let narrowest = margins
            .iter()
            .enumerate()
            .min_by_key(|&(_, margin)| *margin)
            .expect("зоны");
        assert!(
            *narrowest.1 <= q4_of_px(SAFETY_MARGIN_PX + 1.0),
            "у края зона видит запас ≈ отступу ({} q4): {margins:?}",
            q4_of_px(SAFETY_MARGIN_PX)
        );
        // Рывок горизонтальный: узкая зона — в крайнем столбце сетки 4×4 (слева или справа), в первой или последней
        // колонке, а не в середине кадра.
        let column = narrowest.0 % 4;
        assert!(column == 0 || column == 3, "узкая зона в столбце {column}: {margins:?}");
        // Сторона — по знаку поправки: отрицательная по оси камеры `y` сдвигает окно выборки к левому краю (столбец 0),
        // положительная — к правому (столбец 3). Сверено на кадрах упора (сдвиг велик, знак однозначен).
        let correction_y = triple(frame, "correction")[1];
        if correction_y.abs() > 0.03 {
            let expected_column = if correction_y < 0.0 { 0 } else { 3 };
            assert_eq!(
                column, expected_column,
                "узкая зона не со стороны рывка: поправка y {correction_y}, зоны {margins:?}"
            );
        }
        assert!(
            zone_values(summary, "still_shift_q4_max")
                .iter()
                .any(|&shift| shift > q4_of_px(5.0)),
            "кадр у края заметно сдвинут от неподвижной камеры: {summary}"
        );
    }
    // Выборок за краем нет нигде: ограничитель держит поле.
    for summary in &summaries {
        assert!(
            zone_values(summary, "edge_px").iter().all(|&count| count == 0),
            "выборка за краем обработанного поля: {summary}"
        );
        assert!(
            zone_values(summary, "edge_overrun_q4_max")
                .iter()
                .all(|&overrun| overrun == 0),
            "{summary}"
        );
    }

    // Картинка на кадрах у края и вокруг рывка: ни чёрной каймы, ни растянутых краёв.
    let step_ordinal = |frame: &Value| {
        steps
            .iter()
            .position(|step| key_of(step) == key_of(frame))
            .map(|index| index as u64 + 1)
            .expect("шаг видео кадра")
    };
    let mut pictures_checked = 0;
    for frame in &frames {
        let at = seconds(frame);
        if !(window_from_s..=window_to_s).contains(&at) {
            continue;
        }
        let ordinal = step_ordinal(frame);
        let Some(captured) = outcome
            .pictures
            .iter()
            .find(|captured| captured.rendered_frames == ordinal)
        else {
            continue;
        };
        assert_eq!(
            damaged_edges(&captured.picture),
            Vec::new(),
            "битый край картинки на кадре {} (шаг {ordinal})",
            frame["frame_id"]
        );
        pictures_checked += 1;
    }
    eprintln!(
        "T2: картинок проверено {pictures_checked}, кадров у края {}",
        at_edge.len()
    );
    assert!(
        pictures_checked >= 15,
        "проверено картинок вокруг рывка: {pictures_checked}"
    );

    // Контроль проверки: тот же детектор ловит растянутый и чёрный край на настоящей картинке стенда.
    let healthy = &outcome.pictures[0].picture;
    assert_eq!(damaged_edges(healthy), Vec::new());
    assert_eq!(
        damaged_edges(&with_stretched_left_edge(healthy, 12)),
        vec![motion_rig::picture::Edge::Left],
        "растянутый левый край"
    );
    assert_eq!(
        damaged_edges(&with_black_bottom_edge(healthy, 6)),
        vec![motion_rig::picture::Edge::Bottom],
        "чёрный нижний край"
    );
}

// ---- T4: смена режима до записи ----

#[test]
fn rearming_with_another_mode_before_recording_shows_two_instances_and_the_new_mode_after_it() {
    let standard = SpecOptions {
        mode: StabilizationMode::Standard,
        ..action_options()
    };
    let mut plan = RunPlan::new("stab-motion-mode", GyroScenario::still(), action_options());
    plan.earlier_arm = Some((standard, 30));
    plan.pre_roll_frames = 20;
    plan.recorded_frames = 40;
    let Some(outcome) = run(plan) else {
        return;
    };
    let configs = outcome.file.of_kind("stab_config");
    let created: Vec<(&Value, u64, &str)> = configs
        .iter()
        .copied()
        .filter(|record| record["reason"] == "created")
        .map(|record| {
            (
                record,
                record["instance"].as_u64().expect("instance"),
                record["mode"].as_str().expect("mode"),
            )
        })
        .collect();
    assert_eq!(created.len(), 2, "два создания стабилизатора за запись: {created:?}");
    let (first, second) = (&created[0], &created[1]);
    assert!(
        first.1 < second.1,
        "номера экземпляров растут: {} -> {}",
        first.1,
        second.1
    );
    assert_eq!((first.2, second.2), ("standard", "action"), "режимы по порядку взводов");
    // Настройки — собственная форма спецификации, и режим внутри неё тот же.
    assert_eq!(first.0["spec"]["settings"]["mode"], "standard");
    assert_eq!(second.0["spec"]["settings"]["mode"], "action");

    // Старт записи — один, у экземпляра с режимом Action.
    let recording_start: Vec<&&Value> = configs
        .iter()
        .filter(|record| record["reason"] == "recording_start")
        .collect();
    assert_eq!(recording_start.len(), 1, "старт записи — одна запись настроек");
    assert_eq!(recording_start[0]["instance"].as_u64(), Some(second.1));
    assert_eq!(recording_start[0]["mode"], "action");

    // Кадры: каждый выход несёт режим своего экземпляра; после создания второго — только Action.
    let stab = StabRecords::of(&outcome.file);
    let first_frames = stab.frames(first.1);
    let second_frames = stab.frames(second.1);
    assert!(!first_frames.is_empty() && !second_frames.is_empty());
    assert!(first_frames.iter().all(|frame| frame["mode"] == "standard"));
    assert!(second_frames.iter().all(|frame| frame["mode"] == "action"));
    let second_created_at = integer(second.0, "t");
    let late_standard = outcome
        .file
        .of_kind("stab_frame")
        .into_iter()
        .filter(|frame| integer(frame, "t") > second_created_at && frame["mode"] == "standard")
        .count();
    assert_eq!(
        late_standard, 0,
        "после создания второго экземпляра записей Standard нет"
    );
    // Первый экземпляр закончил жизнь явной записью.
    assert!(
        outcome
            .file
            .of_kind("stab_control")
            .iter()
            .any(|record| record["instance"].as_u64() == Some(first.1) && record["op"] == "dropped"),
        "экземпляр Standard снят записью dropped"
    );
}

// ---- T6: сырые отсчёты ----

#[test]
fn every_gyro_sample_the_source_gave_is_in_the_journal_exactly_once_in_order_except_the_planted_hole() {
    // Дыра 60 мс посреди записи.
    let scenario = GyroScenario::still()
        .with_motion(
            DeviceAxis::Y,
            MotionTerm::Shake {
                amplitude_rad: 0.01,
                frequency_hz: 5.0,
                starts_at_s: 0.0,
            },
        )
        .with_hole(1.5, 1.56);
    let mut plan = RunPlan::new("stab-motion-raw", scenario, action_options());
    plan.recorded_frames = 100;
    let Some(outcome) = run(plan) else {
        return;
    };
    let stab = StabRecords::of(&outcome.file);
    let instance_of_recording = stab.recording_instance();
    let journaled = stab.gyro_samples();
    assert!(journaled.len() > 400, "сырые отсчёты записаны: {}", journaled.len());
    let (first_ns, last_ns) = (journaled[0].0, journaled[journaled.len() - 1].0);
    // Окно журнала накрывает то, что видел стабилизатор: от начала окна первой подачи до «высокой воды» последней.
    let inputs = stab.inputs(instance_of_recording);
    let first_window_from = integer(&inputs[0]["push"], "window_from_ns");
    let last_high_water = inputs
        .iter()
        .filter_map(|input| input["gyro_hwm_ns"].as_i64())
        .max()
        .expect("высокая вода гироскопа");
    assert!(
        first_ns <= first_window_from,
        "журнал начинается не позже окна первой подачи: {first_ns} против {first_window_from}"
    );
    assert!(
        last_ns >= last_high_water,
        "журнал доходит не раньше последней высокой воды: {last_ns} против {last_high_water}"
    );

    // Что источник отдал в окне журнала.
    let expected: Vec<(i64, [f32; 3])> = outcome
        .emitted
        .iter()
        .filter(|sample| (first_ns..=last_ns).contains(&sample.time.as_nanos()))
        .map(|sample| {
            (
                sample.time.as_nanos(),
                [
                    sample.velocity.x_rad_per_s,
                    sample.velocity.y_rad_per_s,
                    sample.velocity.z_rad_per_s,
                ],
            )
        })
        .collect();
    assert_eq!(
        journaled.len(),
        expected.len(),
        "число отсчётов журнала и источника в окне [{first_ns}, {last_ns}]"
    );
    assert_eq!(
        journaled, expected,
        "время и значения отсчётов: каждый ровно один раз и по порядку"
    );
    assert!(
        journaled.windows(2).all(|pair| pair[1].0 > pair[0].0),
        "время строго растёт: без дублей и шагов назад"
    );

    // Единственная дыра в журнале — подложенная: от последнего отсчёта до первого после неё.
    let gaps: Vec<(i64, i64)> = journaled
        .windows(2)
        .filter(|pair| pair[1].0 - pair[0].0 > 2_500_000)
        .map(|pair| (pair[0].0, pair[1].0))
        .collect();
    let (hole_from, hole_to) = outcome.scenario.holes_ns()[0];
    assert_eq!(gaps.len(), 1, "в журнале ровно одна дыра: {gaps:?}");
    let (gap_from, gap_to) = gaps[0];
    assert!(
        gap_from < hole_from && gap_to >= hole_to,
        "дыра журнала накрывает подложенную"
    );
    assert!(
        gap_from >= hole_from - 2_500_000 && gap_to <= hole_to + 2_500_000,
        "и не шире неё больше чем на шаг: {gap_from}..{gap_to} при дыре {hole_from}..{hole_to}"
    );
    assert_eq!(outcome.file.records_lost, 0, "очередь журнала не переполнилась");
}
