//! Первый кадр новой камеры после переворота в записи БЕЗ стабилизации (sim-04d, найдено на телефоне 20.12.2026).
//!
//! Без окна «взгляда вперёд» первый кадр новой камеры идёт на шаг в том же пробуждении, в котором заполнитель дописывает
//! зазор до его метки. Оба берут место в одном кольце шагов. Раньше место для кадра выбиралось ДО заполнителя, заполнитель
//! занимал его же, и кадр выбрасывался («слот кольца ещё занят GPU», `frame_lost{render_not_live}`).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod camera_switch_rig;
mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::time::Duration;

use camera_switch_rig::{BACK_2, FRONT_1, SwitchBench, keys_of, queued_encoder_submits};
use vulkan_support::gpu_burner::GpuBurner;

#[test]
fn the_first_frame_of_the_new_camera_reaches_the_file_when_the_filler_closes_the_gap_on_the_same_wake() {
    let probe = SwitchBench::journal_probe("flip-without-stabilization");
    let Some(mut stand) = SwitchBench::start_without_stabilization(&probe, BACK_2, &[BACK_2, FRONT_1]) else {
        return;
    };
    stand.start_recording();
    stand.ticks(12);
    let flipped_at_ns = stand.bench.now_ns;
    let mut burner = GpuBurner::new(stand.bench.backend.context());
    stand.flip_to(FRONT_1, 20);
    // Телефон не успевает освободить место кольца между заполнителем и кадром; ПК успевает, поэтому GPU занят нарочно.
    stand.tick_on_a_busy_gpu(&mut burner, Duration::from_millis(300));
    stand.ticks(12);
    let file = stand.finish(probe);

    assert!(
        file.events("frame_lost").is_empty(),
        "переворот не теряет кадров новой камеры: {:?}",
        file.events("frame_lost")
    );
    // Первый же кадр новой камеры дошёл до шага видео и до файла.
    let (_, first_new_sensor_ns) = *keys_of(&file, "camera_frame")
        .iter()
        .find(|(_, sensor_ns)| *sensor_ns > flipped_at_ns)
        .expect("кадры новой камеры пришли");
    let live_in_file: Vec<i64> = file
        .of_kind("encoder_submit")
        .iter()
        .filter(|record| record["kind"] == "live" && record["outcome"] == "queued")
        .map(|record| record["sensor_ns"].as_i64().expect("sensor_ns"))
        .collect();
    assert!(
        live_in_file.contains(&first_new_sensor_ns),
        "первый кадр новой камеры записан в файл: {first_new_sensor_ns}, в файле {live_in_file:?}"
    );
    // Зазор закрыт заполнителем: между соседними метками файла меньше двух периодов, и метки только растут.
    let submits = queued_encoder_submits(&file);
    assert!(
        submits.iter().any(|(_, kind)| kind == "held_transition"),
        "заполнитель работал, сценарий честен: {submits:?}"
    );
    for pair in submits.windows(2) {
        let step = pair[1].0 - pair[0].0;
        assert!(
            step > 0 && step < 2 * live_orientation_rig::FRAME_STEP_NS,
            "шаг меток файла {step} нс между {pair:?}"
        );
    }
}
