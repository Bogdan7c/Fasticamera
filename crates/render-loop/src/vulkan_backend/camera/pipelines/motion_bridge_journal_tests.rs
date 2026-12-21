//! Тесты журнальных фактов моста движения (flight-recorder 04, E37): причина отсутствия опоры и буферы копии плиток.
//! Дочерний модуль `tests`: общие помощники (`RetentionRingMotionSource`, паспорта кадров) берутся оттуда.

use super::*;
use crate::vulkan_backend::camera::pipelines::denoise_summaries::TileCopyRequest;
use crate::vulkan_backend::camera::pipelines::screen_tests::context_or_skip;

/// Журнал: у кадра без опоры названа причина, и она живёт, пока опору не построят заново (наблюдение, решений не меняет).
#[test]
fn the_missing_anchor_is_named_by_its_cause_until_a_new_anchor_exists() {
    use super::AnchorGap;
    let Some(context) = context_or_skip() else {
        return;
    };
    let source = RetentionRingMotionSource::new();
    let motion_src: Arc<dyn MotionSource> = source.clone();
    let mut bridge = MotionBridge::new(&context, 3, Some(test_motion_profile()), Some(motion_src));
    bridge.sync_mode(
        ViewfinderDenoiseMode::Bilateral5x5,
        ViewfinderDenoiseAlignment::GyroOnly,
    );
    let ring = source.ring();
    let stream = test_stream_passport();
    let base_ns: i64 = 1_000_000_000;
    let step_ns: i64 = 16_666_667;
    // Гироскоп покрывает все кадры теста с запасом.
    let mut time = base_ns - 62_500_000;
    while time <= base_ns + 10 * step_ns + 60_000_000 {
        let _ = ring.push(GyroSample {
            time: BoottimeNanos::from_nanos(time),
            velocity: AngularVelocity {
                x_rad_per_s: 0.0,
                y_rad_per_s: 0.0,
                z_rad_per_s: 0.0,
            },
        });
        time += 2_500_000;
    }
    let mut frame = 0_u64;
    let mut prepare = |bridge: &mut MotionBridge| {
        let ts = base_ns + i64::try_from(frame).expect("кадр") * step_ns;
        let passport = test_passport(&stream, frame, ts);
        frame += 1;
        let prepared = bridge.prepare_alignment(
            &passport,
            StreamGeneration(1),
            None,
            ViewfinderDenoiseAlignment::GyroOnly,
            0.6,
        );
        let cause = bridge.take_anchor_missing_fact();
        (prepared, cause)
    };

    // Опоры не было никогда: ответ заменён, причина — «перестраивается».
    let (first, cause) = prepare(&mut bridge);
    assert!(matches!(first.alignment, FrameAlignment::Unavailable(_)));
    assert_eq!(cause, Some(AnchorGap::AnchorRebuild));
    bridge.commit_after_submit(true, false, false, first.target_stamp, first.sensor_to_anchor);
    // Опора есть: ответ настоящий, причины нет.
    let (second, cause) = prepare(&mut bridge);
    assert!(
        matches!(second.alignment, FrameAlignment::Aligned { .. }),
        "{:?}",
        second.alignment
    );
    assert_eq!(cause, None, "у кадра с настоящим ответом причины-заменителя нет");
    bridge.commit_after_submit(false, false, false, second.target_stamp, second.sensor_to_anchor);

    // GPU сказал «сброс»: опора снята, причина названа и переживает снятия «без причины».
    bridge.invalidate_anchor();
    bridge.journal.note_gpu_fallback_reset();
    bridge.invalidate_anchor();
    let (third, cause) = prepare(&mut bridge);
    assert!(matches!(third.alignment, FrameAlignment::Unavailable(_)));
    assert_eq!(cause, Some(AnchorGap::GpuFallbackReset));
    // Новая опора построена — причина исчезла: следующее снятие снова «без причины».
    bridge.commit_after_submit(true, false, false, third.target_stamp, third.sensor_to_anchor);
    bridge.invalidate_anchor();
    let (fourth, cause) = prepare(&mut bridge);
    assert!(matches!(fourth.alignment, FrameAlignment::Unavailable(_)));
    assert_eq!(cause, Some(AnchorGap::AnchorRebuild));

    // Шум был не готов: опору не строили; причина уточняется и держится, пока опоры нет.
    bridge.note_anchor_gap_noise_not_ready();
    let (fifth, cause) = prepare(&mut bridge);
    assert!(matches!(fifth.alignment, FrameAlignment::Unavailable(_)));
    assert_eq!(cause, Some(AnchorGap::NoiseNotReady));
    // Опору построили (перезапуск с записью опоры): у следующего кадра настоящий ответ и нет причины.
    bridge.commit_after_submit(true, false, false, fifth.target_stamp, fifth.sensor_to_anchor);
    let (sixth, cause) = prepare(&mut bridge);
    assert!(
        matches!(sixth.alignment, FrameAlignment::Aligned { .. }) && cause.is_none(),
        "после новой опоры причины нет: {:?} {cause:?}",
        sixth.alignment
    );
}

fn bridge_with_image_alignment(context: &gpu_vulkan::context::GpuContext) -> MotionBridge {
    let source = RetentionRingMotionSource::new();
    let motion_src: Arc<dyn MotionSource> = source;
    let mut bridge = MotionBridge::new(context, 3, Some(test_motion_profile()), Some(motion_src));
    bridge.sync_mode(
        ViewfinderDenoiseMode::Bilateral5x5,
        ViewfinderDenoiseAlignment::GyroAndImage,
    );
    bridge
}

/// Журнал: буферы копии плиток выделяет взвод слоя (не запись кадра) и только когда слой включён; память совмещения в
/// диагностике от слоя не зависит (E10).
#[test]
fn arming_the_layer_allocates_the_tile_copy_buffers_outside_the_alignment_memory_the_diagnostic_reports() {
    let Some(context) = context_or_skip() else {
        return;
    };
    let mut bridge = bridge_with_image_alignment(&context);
    let alignment_memory = bridge.alignment_memory_bytes();
    assert!(alignment_memory > 0, "сессия совмещения живёт");
    assert_eq!(
        bridge.journal_tile_copy_memory_bytes(),
        0,
        "слой не взводили — буферов нет"
    );

    // Слой выключен на взводе: ничего не выделяется.
    bridge.arm_tile_copy(TileCopyRequest::Off);
    assert_eq!(bridge.journal_tile_copy_memory_bytes(), 0);

    // Слой включён на взводе: буферы выделены до первого кадра, а диагностика памяти совмещения та же.
    bridge.arm_tile_copy(TileCopyRequest::Copy);
    let journal_memory = bridge.journal_tile_copy_memory_bytes();
    assert_eq!(journal_memory, 3 * 64 * 32, "по буферу на каждый из трёх слотов");
    assert_eq!(
        bridge.alignment_memory_bytes(),
        alignment_memory,
        "память журнала не попадает в диагностику памяти совмещения"
    );
    // Повторный взвод ничего не добавляет.
    bridge.arm_tile_copy(TileCopyRequest::Copy);
    assert_eq!(bridge.journal_tile_copy_memory_bytes(), journal_memory);
}

/// Слой включили уже ПОСЛЕ взвода (настройка меняется вне записи): буферы выделяются один раз на очередной просьбе
/// кадра, до записи его команд; выключенный слой ничего не выделяет.
#[test]
fn a_layer_switched_on_after_the_arm_gets_its_tile_copy_buffers_once_before_the_frame_is_recorded() {
    let Some(context) = context_or_skip() else {
        return;
    };
    let mut bridge = bridge_with_image_alignment(&context);
    bridge.arm_tile_copy(TileCopyRequest::Off);
    bridge.set_tile_copy_request(TileCopyRequest::Off);
    assert_eq!(
        bridge.journal_tile_copy_memory_bytes(),
        0,
        "слой выключен — буферов нет"
    );

    bridge.set_tile_copy_request(TileCopyRequest::Copy);
    let allocated = bridge.journal_tile_copy_memory_bytes();
    assert_eq!(allocated, 3 * 64 * 32, "слой включён после взвода — буферы выделены");
    bridge.set_tile_copy_request(TileCopyRequest::Copy);
    assert_eq!(
        bridge.journal_tile_copy_memory_bytes(),
        allocated,
        "повторная просьба ничего не выделяет"
    );
}

/// Слой включён ДО появления сессии совмещения (политика включила её позже): буферы готовятся при создании сессии.
#[test]
fn a_session_created_after_the_arm_gets_its_tile_copy_buffers_when_it_is_created() {
    let Some(context) = context_or_skip() else {
        return;
    };
    let source = RetentionRingMotionSource::new();
    let motion_src: Arc<dyn MotionSource> = source;
    let mut bridge = MotionBridge::new(&context, 2, Some(test_motion_profile()), Some(motion_src));
    bridge.arm_tile_copy(TileCopyRequest::Copy);
    assert_eq!(bridge.journal_tile_copy_memory_bytes(), 0, "сессии ещё нет");
    bridge.sync_mode(
        ViewfinderDenoiseMode::Bilateral5x5,
        ViewfinderDenoiseAlignment::GyroAndImage,
    );
    assert_eq!(bridge.journal_tile_copy_memory_bytes(), 2 * 64 * 32);
}

/// Журнал: причина отсутствия опоры не переживает обход шумодава (пауза политики, выключение режима).
#[test]
fn a_bypass_or_a_disabled_mode_makes_the_next_restart_a_plain_rebuild_not_a_stale_gpu_reset() {
    use super::AnchorGap;
    let Some(context) = context_or_skip() else {
        return;
    };
    let source = RetentionRingMotionSource::new();
    let motion_src: Arc<dyn MotionSource> = source.clone();
    let mut bridge = MotionBridge::new(&context, 3, Some(test_motion_profile()), Some(motion_src));
    bridge.sync_mode(
        ViewfinderDenoiseMode::Bilateral5x5,
        ViewfinderDenoiseAlignment::GyroOnly,
    );
    let ring = source.ring();
    let stream = test_stream_passport();
    let base_ns: i64 = 1_000_000_000;
    let step_ns: i64 = 16_666_667;
    let mut time = base_ns - 62_500_000;
    while time <= base_ns + 10 * step_ns + 60_000_000 {
        let _ = ring.push(GyroSample {
            time: BoottimeNanos::from_nanos(time),
            velocity: AngularVelocity {
                x_rad_per_s: 0.0,
                y_rad_per_s: 0.0,
                z_rad_per_s: 0.0,
            },
        });
        time += 2_500_000;
    }
    let mut frame = 0_u64;
    let mut missing_cause = |bridge: &mut MotionBridge| {
        let ts = base_ns + i64::try_from(frame).expect("кадр") * step_ns;
        let passport = test_passport(&stream, frame, ts);
        frame += 1;
        bridge.prepare_alignment(
            &passport,
            StreamGeneration(1),
            None,
            ViewfinderDenoiseAlignment::GyroOnly,
            0.6,
        );
        bridge.take_anchor_missing_fact()
    };
    // Без обхода причина GPU-сброса доезжает до кадра без опоры.
    bridge.invalidate_anchor();
    bridge.journal.note_gpu_fallback_reset();
    assert_eq!(missing_cause(&mut bridge), Some(AnchorGap::GpuFallbackReset));
    // Пауза политики (дневной обход / серия снимков): причина забыта.
    bridge.pause_preserving_vram();
    assert_eq!(missing_cause(&mut bridge), Some(AnchorGap::AnchorRebuild));
    // Выключение режима: тоже.
    bridge.invalidate_anchor();
    bridge.journal.note_gpu_fallback_reset();
    bridge.sync_mode(ViewfinderDenoiseMode::Off, ViewfinderDenoiseAlignment::GyroOnly);
    assert_eq!(missing_cause(&mut bridge), Some(AnchorGap::AnchorRebuild));
}

/// Шумодав потребляет гироскоп только на кадре, где ему нужна опора и база: первый кадр (опоры нет) окно не читает,
/// следующий читает целое окно; а если кольцо успело вытеснить начало окна — доставка называет его урезанным.
#[test]
fn the_gyro_window_read_for_a_frame_is_reported_as_whole_or_truncated_and_only_once() {
    use frame_journal::record::SensorWindow;
    let Some(context) = context_or_skip() else {
        return;
    };
    let base_ns: i64 = 1_000_000_000;
    let step_ns: i64 = 16_666_667;
    // `extra_samples` — сколько отсчётов лечь в кольцо ПОСЛЕ первого кадра, далеко в будущее: это вытесняет окно второго.
    let second_frame_delivery = |extra_samples: i64| {
        let source = RetentionRingMotionSource::new();
        let motion_src: Arc<dyn MotionSource> = source.clone();
        let mut bridge = MotionBridge::new(&context, 3, Some(test_motion_profile()), Some(motion_src));
        bridge.sync_mode(
            ViewfinderDenoiseMode::Bilateral5x5,
            ViewfinderDenoiseAlignment::GyroOnly,
        );
        let ring = source.ring();
        let stream = test_stream_passport();
        let push_gyro_at = |time: i64| {
            let _ = ring.push(GyroSample {
                time: BoottimeNanos::from_nanos(time),
                velocity: AngularVelocity {
                    x_rad_per_s: 0.0,
                    y_rad_per_s: 0.0,
                    z_rad_per_s: 0.0,
                },
            });
        };
        let mut time = base_ns - 62_500_000;
        while time <= base_ns + 3 * step_ns + 60_000_000 {
            push_gyro_at(time);
            time += 2_500_000;
        }
        let prepare_frame = |bridge: &mut MotionBridge, frame: u64| {
            let passport = test_passport(&stream, frame, base_ns + i64::try_from(frame).expect("кадр") * step_ns);
            let prepared = bridge.prepare_alignment(
                &passport,
                StreamGeneration(1),
                None,
                ViewfinderDenoiseAlignment::GyroOnly,
                0.6,
            );
            (prepared, bridge.take_gyro_delivery_fact())
        };
        let (first, first_delivery) = prepare_frame(&mut bridge, 0);
        assert_eq!(
            first_delivery, None,
            "первый кадр без опоры гироскоп не читал: записи доставки нет"
        );
        bridge.commit_after_submit(true, false, false, first.target_stamp, first.sensor_to_anchor);
        // Время идёт вперёд: новые отсчёты после окон кадров, столько, сколько просили.
        let mut later = base_ns + 10_000_000_000;
        for _ in 0..extra_samples {
            push_gyro_at(later);
            later += 2_500_000;
        }
        let (_, delivery) = prepare_frame(&mut bridge, 1);
        assert_eq!(
            bridge.take_gyro_delivery_fact(),
            None,
            "доставка кадра отдаётся один раз"
        );
        delivery
    };

    let whole = second_frame_delivery(0).expect("второй кадр читал окно гироскопа");
    assert_eq!(whole.window, SensorWindow::Complete);
    assert!(
        whole.until_ns.is_some_and(|until| until >= base_ns + step_ns),
        "окно дошло до конца кадра: {whole:?}"
    );

    // Кольцо на 5 секунд (около 2000 отсчётов) переполнено отсчётами с «будущего»: окно кадра 1 вытеснено.
    let evicted = second_frame_delivery(3_000).expect("второй кадр читал окно гироскопа");
    assert_eq!(evicted.window, SensorWindow::Truncated);
}
