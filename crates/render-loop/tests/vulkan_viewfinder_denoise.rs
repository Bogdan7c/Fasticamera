//! Сквозные GPU-тесты продуктового шумодава видоискателя (`denoise` 09) через настоящий `VulkanDisplayBackend` на RADV:
//! 1. Реальное снижение шума в `Bilateral5x5` и `ChromaOnlyHalfRes`, отсутствие положительного сдвига в тенях,
//!    ноль GPU-памяти и подписок гироскопа в `Off` + паритет с чистым `ViewfinderFrontPass`.
//! 2. Явные причины сброса (`ModeChanged`, `StreamRestarted`, `LensChanged`, `ReturnedFromBackground`, `SurfaceLost`, `Reenabled`)
//!    против сохранения истории (`DN105`: малая смена выдержки, `SetLook`, `Bilateral5x5 ↔ ChromaOnlyHalfRes`).
//! 3. Отсутствие двоения движущегося предмета, `GyroOnly` с `0` байт пирамид (`DN104`), откат при потере гироскопа.
//! 4. Байпас при отсутствии модели шума (`NoNoiseModel`) с сохранением AWB и ноль компиляций в установившемся потоке.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod denoise_rig;
mod support;
mod viewfinder_rig;
mod vulkan_support;

use camera_contract::viewfinder_crop::{CropAspect, CropCenter, ViewfinderCrop, ZoomFactor};
use denoise_model::MemoryResetCause;
use look_contract::LookSettings;
use render_loop::backend::DisplayBackend;
use render_loop::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
use render_loop::viewfinder::{ViewfinderCommand, ViewfinderPreviewScale};
use std::sync::Arc;

use denoise_rig::{
    DenoiseBench, FakeMotionSource, FrameSpec, OfferOptions, measure_patch_normalized, render_config, rms_luma_diff,
};

/// В системе повёрнутого на 90° по часовой (`Degrees90`) экрана размера 384×512:
/// `(x_buf, y_buf) -> (x_u = 383 - y_buf, y_u = x_buf)`.
/// Ровная область буфера `(x in 64..256, y in 96..224)` -> `x_u in 160..288 (0.417..0.750)`,
/// `y_u in 64..256 (0.125..0.500)`.
const FLAT_X_FRAC: (f32, f32) = (0.45, 0.71);
const FLAT_Y_FRAC: (f32, f32) = (0.16, 0.46);

/// Тёмная полоса буфера `(x in 320..448, y in 260..360)` -> `x_u in 24..124 (0.063..0.323)`,
/// `y_u in 320..448 (0.625..0.875)`.
const DARK_X_FRAC: (f32, f32) = (0.09, 0.29);
const DARK_Y_FRAC: (f32, f32) = (0.66, 0.84);

#[test]
fn noise_reduction_zero_dark_bias_and_off_zero_memory() {
    let motion_off = FakeMotionSource::new(true);
    let mut off_bench = match DenoiseBench::start(
        &render_config(
            ViewfinderDenoiseMode::Off,
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderPreviewScale::ScreenSize,
        ),
        Some(Arc::clone(&motion_off)),
        true,
    ) {
        Some(b) => b,
        None => return,
    };
    for seed in 1..=6_u64 {
        off_bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    let off_diag = off_bench.diag();
    assert_eq!(off_diag.denoise.denoise_gpu_bytes, 0);
    assert_eq!(off_diag.denoise.alignment_gpu_bytes, 0);
    assert_eq!(motion_off.active_gyro_subscriptions(), 0, "в Off гироскоп не работает");
    let off_img = off_bench.read_image();
    let off_flat = measure_patch_normalized(&off_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    let off_dark = measure_patch_normalized(&off_img, DARK_X_FRAC, DARK_Y_FRAC);
    off_bench.finish();

    // Bilateral 5×5 + GyroAndImage: 6 кадров подряд.
    let motion_bil = FakeMotionSource::new(true);
    let mut bil_bench = DenoiseBench::start(
        &render_config(
            ViewfinderDenoiseMode::Bilateral5x5,
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderPreviewScale::ScreenSize,
        ),
        Some(Arc::clone(&motion_bil)),
        true,
    )
    .expect("GPU");
    for seed in 1..=6_u64 {
        bil_bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    for _ in 0..4 {
        bil_bench.present_recompose();
    }
    let bil_diag = bil_bench.diag();
    let created_after_warmup = bil_diag.pipeline_variants.created_in_frame;
    assert!(bil_diag.denoise.frames_folded >= 4, "{:?}", bil_diag.denoise);
    assert!(bil_diag.denoise.denoise_gpu_bytes > 0);
    assert!(bil_diag.denoise.alignment_gpu_bytes > 0);
    assert_eq!(motion_bil.active_gyro_subscriptions(), 1);
    let bil_img = bil_bench.read_image();
    let bil_flat = measure_patch_normalized(&bil_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    let bil_dark = measure_patch_normalized(&bil_img, DARK_X_FRAC, DARK_Y_FRAC);

    assert!(
        bil_flat.std_luma < off_flat.std_luma * 0.60,
        "ожидалось заметное снижение шума яркости в Bilateral5x5: off={}, bil={}",
        off_flat.std_luma,
        bil_flat.std_luma
    );
    assert!(
        bil_flat.std_chroma < off_flat.std_chroma * 0.55,
        "ожидалось заметное снижение цветного шума в Bilateral5x5: off={}, bil={}",
        off_flat.std_chroma,
        bil_flat.std_chroma
    );
    // В тенях средняя не должна уползать вверх из-за обрезки шума под чёрным.
    assert!(
        bil_dark.mean_luma <= off_dark.mean_luma + 0.015,
        "подозрение на положительный сдвиг в тенях: off={}, bil={}",
        off_dark.mean_luma,
        bil_dark.mean_luma
    );

    // Переключение на ChromaOnlyHalfRes снижает цветной шум при меньшей фильтрации яркости.
    bil_bench.apply(ViewfinderCommand::SetDenoiseMode(
        ViewfinderDenoiseMode::ChromaOnlyHalfRes,
    ));
    for seed in 7..=12_u64 {
        bil_bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    let chroma_img = bil_bench.read_image();
    let chroma_flat = measure_patch_normalized(&chroma_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    assert!(
        chroma_flat.std_chroma < off_flat.std_chroma * 0.65,
        "ChromaOnlyHalfRes должен чистить цветной шум: off={}, chroma={}",
        off_flat.std_chroma,
        chroma_flat.std_chroma
    );
    assert_eq!(bil_bench.diag().counters.isp_record_failures, 0);
    assert_eq!(
        bil_bench.diag().pipeline_variants.created_in_frame,
        created_after_warmup,
        "переключение Bilateral5x5 → ChromaOnlyHalfRes не должно компилировать пайплайны в кадре"
    );

    // Живое переключение на облегчённые режимы 3×3 тоже не компилирует пайплайны и чистит шум.
    for mode_3x3 in [
        ViewfinderDenoiseMode::Bilateral3x3,
        ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
    ] {
        bil_bench.apply(ViewfinderCommand::SetDenoiseMode(mode_3x3));
        for seed in 13..=16_u64 {
            bil_bench.push_next_frame(OfferOptions {
                spec: FrameSpec {
                    seed,
                    ..FrameSpec::default()
                },
                ..OfferOptions::default()
            });
        }
        let m3_flat = measure_patch_normalized(&bil_bench.read_image(), FLAT_X_FRAC, FLAT_Y_FRAC);
        assert!(
            m3_flat.std_chroma < off_flat.std_chroma * 0.65,
            "{mode_3x3:?} должен чистить цветной шум: off={}, 3x3={}",
            off_flat.std_chroma,
            m3_flat.std_chroma
        );
        assert_eq!(
            bil_bench.diag().pipeline_variants.created_in_frame,
            created_after_warmup,
            "переключение на {mode_3x3:?} не должно компилировать пайплайны в кадре"
        );
    }

    // Одиночный свежий кадр (после сброса потока, без временного сложения) должен явно отличаться по яркости:
    // ChromaOnlyHalfRes оставляет шум яркости нетронутым относительно Bilateral5x5.
    bil_bench.apply(ViewfinderCommand::SetDenoiseMode(ViewfinderDenoiseMode::Bilateral5x5));
    bil_bench.restart_stream_on_camera("2");
    bil_bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 21,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    let bil_single = measure_patch_normalized(&bil_bench.read_image(), FLAT_X_FRAC, FLAT_Y_FRAC);

    bil_bench.apply(ViewfinderCommand::SetDenoiseMode(
        ViewfinderDenoiseMode::ChromaOnlyHalfRes,
    ));
    bil_bench.restart_stream_on_camera("2");
    bil_bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 21,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    let chroma_single = measure_patch_normalized(&bil_bench.read_image(), FLAT_X_FRAC, FLAT_Y_FRAC);
    assert!(
        chroma_single.std_luma > bil_single.std_luma * 1.15,
        "ChromaOnlyHalfRes не должен фильтровать яркость как Bilateral5x5: bil_single={}, chroma_single={}",
        bil_single.std_luma,
        chroma_single.std_luma
    );
    bil_bench.finish();
}

#[test]
fn explicit_reset_causes_vs_non_resetting_live_changes() {
    let motion = FakeMotionSource::new(true);
    let mut bench = match DenoiseBench::start(
        &render_config(
            ViewfinderDenoiseMode::Bilateral5x5,
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderPreviewScale::ScreenSize,
        ),
        Some(Arc::clone(&motion)),
        true,
    ) {
        Some(b) => b,
        None => return,
    };

    // 1. Старт и накопление 3 кадров (1 Restarted/FirstFrame + 2 Folded).
    for seed in 1..=3_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    let base = bench.diag().denoise;
    assert_eq!(base.frames_restarted, 1);
    assert!(base.frames_folded >= 2);

    // 2. Не-сбрасывающие изменения: малая выдержка (10 -> 11 мс), SetLook, переключение Bilateral <-> ChromaOnly (DN105).
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 4,
            ..FrameSpec::default()
        },
        exposure_ms: 11,
        ..OfferOptions::default()
    });
    let mut custom_look = LookSettings::NEUTRAL;
    custom_look.saturation = look_contract::LookKnob::new(0.25).expect("[-1, 1]");
    bench.apply(ViewfinderCommand::SetLook(Arc::new(custom_look)));
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 5,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    bench.apply(ViewfinderCommand::SetDenoiseMode(
        ViewfinderDenoiseMode::ChromaOnlyHalfRes,
    ));
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 6,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    bench.apply(ViewfinderCommand::SetDenoiseMode(ViewfinderDenoiseMode::Bilateral5x5));
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 7,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    let after_non_resets = bench.diag().denoise;
    assert_eq!(
        after_non_resets.frames_restarted, base.frames_restarted,
        "небольшая смена выдержки, вида и Bilateral↔ChromaOnly не должны сбрасывать историю: {after_non_resets:?}"
    );
    assert!(after_non_resets.frames_folded >= base.frames_folded + 4);

    // 3. Зум в ScreenSize -> ModeChanged.
    bench.apply(ViewfinderCommand::SetCrop(ViewfinderCrop {
        aspect: CropAspect::SensorNative,
        zoom: ZoomFactor::new(2.0).unwrap(),
        center: CropCenter::ValidAreaCenter,
    }));
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 8,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    assert_eq!(
        bench.diag().denoise.last_reset_cause,
        Some(MemoryResetCause::ModeChanged)
    );

    // Ещё раз Fold, затем возврат из фона -> ReturnedFromBackground.
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 9,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    bench.backend.presentation_resumed();
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 10,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    assert_eq!(
        bench.diag().denoise.last_reset_cause,
        Some(MemoryResetCause::ReturnedFromBackground)
    );

    // Потеря поверхности -> SurfaceLost.
    bench.backend.note_surface_lost();
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 11,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    assert_eq!(
        bench.diag().denoise.last_reset_cause,
        Some(MemoryResetCause::SurfaceLost)
    );

    // Перезапуск потока -> StreamRestarted.
    bench.restart_stream_on_camera("2");
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 12,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    assert_eq!(
        bench.diag().denoise.last_reset_cause,
        Some(MemoryResetCause::StreamRestarted)
    );

    // Смена объектива -> LensChanged.
    bench.restart_stream_on_camera("3");
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 13,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    assert_eq!(
        bench.diag().denoise.last_reset_cause,
        Some(MemoryResetCause::LensChanged)
    );

    // Off (память 0, гироскоп 0) -> Reenabled.
    bench.apply(ViewfinderCommand::SetDenoiseMode(ViewfinderDenoiseMode::Off));
    for _ in 0..4 {
        bench.present_recompose();
    }
    let diag_off = bench.diag().denoise;
    assert_eq!(diag_off.denoise_gpu_bytes, 0);
    assert_eq!(diag_off.alignment_gpu_bytes, 0);
    assert_eq!(motion.active_gyro_subscriptions(), 0);

    bench.apply(ViewfinderCommand::SetDenoiseMode(ViewfinderDenoiseMode::Bilateral5x5));
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 14,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    assert_eq!(bench.diag().denoise.last_reset_cause, Some(MemoryResetCause::Reenabled));

    bench.finish();
}

#[test]
fn moving_object_no_ghosting_gyro_only_zero_pyramids_and_motion_unavailable() {
    let motion = FakeMotionSource::new(true);
    let mut bench = match DenoiseBench::start(
        &render_config(
            ViewfinderDenoiseMode::Bilateral5x5,
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderPreviewScale::ScreenSize,
        ),
        Some(Arc::clone(&motion)),
        true,
    ) {
        Some(b) => b,
        None => return,
    };

    // Статичный прогрев (ровная середина должна остаться на чистом уровне).
    for seed in 1..=3_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    let moving_old_x = (0.54_f32, 0.60_f32);
    let moving_old_y = (0.30_f32, 0.34_f32);
    let clean_mid = measure_patch_normalized(&bench.read_image(), moving_old_x, moving_old_y).mean_luma;

    // Кадр с ярким движущимся квадратом на ровном поле `(x=150, y=150)`.
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 4,
            moving_box: Some((150, 150)),
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    // Следующий кадр: квадрат уехал далеко; на прежнем месте шлейфа (привидения) оставаться не должно.
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 5,
            moving_box: Some((40, 40)),
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    let after_move = measure_patch_normalized(&bench.read_image(), moving_old_x, moving_old_y).mean_luma;
    assert!(
        (after_move - clean_mid).abs() < 0.03,
        "привидение после ушедшего объекта: baseline={clean_mid}, after={after_move}"
    );

    // Переключение в GyroOnly: уходящие слоты дожидаются fence, пирамиды освобождаются (0 байт), сложение идёт по гироскопу.
    bench.apply(ViewfinderCommand::SetDenoiseAlignment(
        ViewfinderDenoiseAlignment::GyroOnly,
    ));
    for _ in 0..4 {
        bench.present_recompose();
    }
    let folds_before_gyro_only = bench.diag().denoise.frames_folded;
    assert_eq!(bench.diag().denoise.alignment_gpu_bytes, 0);
    for seed in 6..=9_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    let diag_gyro_only = bench.diag().denoise;
    assert_eq!(diag_gyro_only.alignment_gpu_bytes, 0);
    assert!(diag_gyro_only.denoise_gpu_bytes > 0);
    assert!(
        diag_gyro_only.frames_folded >= folds_before_gyro_only + 2,
        "в GyroOnly история должна продолжать складываться: {diag_gyro_only:?}"
    );

    // Без гироскопа (новый запуск без датчика) движение недоступно, но кадр честно показывается без подмены.
    bench.finish();

    let mut no_motion_bench = DenoiseBench::start(
        &render_config(
            ViewfinderDenoiseMode::Bilateral5x5,
            ViewfinderDenoiseAlignment::GyroOnly,
            ViewfinderPreviewScale::ScreenSize,
        ),
        None,
        true,
    )
    .expect("GPU");
    no_motion_bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 1,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    no_motion_bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 2,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    assert!(no_motion_bench.diag().denoise.frames_motion_unavailable >= 1);
    no_motion_bench.finish();
}

#[test]
fn no_noise_model_bypass_keeps_awb_and_steady_state_compiles_zero_pipelines() {
    let motion = FakeMotionSource::new(true);
    let mut bench = match DenoiseBench::start(
        &render_config(
            ViewfinderDenoiseMode::Bilateral5x5,
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderPreviewScale::ScreenSize,
        ),
        Some(Arc::clone(&motion)),
        true,
    ) {
        Some(b) => b,
        None => return,
    };
    // Прогрев.
    bench.push_next_frame(OfferOptions::default());
    let created_after_warmup = bench.diag().pipeline_variants.created_in_frame;

    // Установившийся поток не компилирует пайплайны в кадре.
    for seed in 2..=4_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    assert_eq!(bench.diag().pipeline_variants.created_in_frame, created_after_warmup);

    // Кадр с ISO 99999 вне таблицы шума -> NoNoiseModel байпас, AWB продолжает публиковаться.
    let awb_before = bench.diag().counters.statistics_published;
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 5,
            ..FrameSpec::default()
        },
        sensitivity_iso: Some(99999),
        ..OfferOptions::default()
    });
    for _ in 0..3 {
        bench.present_recompose();
    }
    let diag = bench.diag();
    assert!(diag.denoise.frames_bypassed_no_noise >= 1, "{:?}", diag.denoise);
    assert!(diag.counters.statistics_published > awb_before, "{:?}", diag.counters);
    bench.finish();
}

#[test]
fn inline_gpu_alignment_recovers_shifted_scene_with_zero_gyro() {
    let motion = FakeMotionSource::new(true);
    let mut bench = match DenoiseBench::start(
        &render_config(
            ViewfinderDenoiseMode::ChromaOnlyHalfRes,
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderPreviewScale::ScreenSize,
        ),
        Some(Arc::clone(&motion)),
        true,
    ) {
        Some(b) => b,
        None => return,
    };

    // Сдвиги без повторяющихся позиций подряд и возвратом в `(0, 0)`:
    // только при точном GPU-совмещении все 8 кадров лягут в якорь `(0, 0)` и резко снизят шум текстуры
    // относительно одиночного кадра `ChromaOnlyHalfRes`.
    let shifts = [(0, 0), (4, 2), (2, 1), (6, 3), (3, 1), (8, 4), (4, 2), (0, 0)];
    for (idx, shift_px) in shifts.into_iter().enumerate() {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed: (idx + 1) as u64,
                shift_px,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    for _ in 0..3 {
        bench.present_recompose();
    }
    let folded_img = bench.read_image();
    let diag = bench.diag().denoise;
    assert!(diag.frames_folded >= 6, "сдвинутые кадры должны сложиться: {diag:?}");
    assert!(
        diag.alignment_gpu_bytes > 0,
        "в GyroAndImage пирамиды должны быть выделены"
    );
    assert!(
        diag.alignment_time.is_some(),
        "GPU-время встроенного совмещения должно учитываться: {diag:?}"
    );

    // Одиночный зашумлённый кадр `(0, 0)` в том же `ChromaOnlyHalfRes` и чистый эталон без шума.
    bench.backend.note_surface_lost();
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 9,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    let single_chroma_ref = bench.read_image();

    bench.apply(ViewfinderCommand::SetDenoiseMode(ViewfinderDenoiseMode::Off));
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 10,
            add_noise: false,
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    });
    let clean_shifted_ref = bench.read_image();

    const TEXTURE_X_FRAC: (f32, f32) = (0.44, 0.88);
    const TEXTURE_Y_FRAC: (f32, f32) = (0.56, 0.88);
    let single_chroma_rms = rms_luma_diff(&single_chroma_ref, &clean_shifted_ref, TEXTURE_X_FRAC, TEXTURE_Y_FRAC);
    let folded_rms = rms_luma_diff(&folded_img, &clean_shifted_ref, TEXTURE_X_FRAC, TEXTURE_Y_FRAC);
    assert!(
        folded_rms < single_chroma_rms * 0.72,
        "ожидалось заметное подавление шума относительно одиночного ChromaOnlyHalfRes: folded_rms={folded_rms:.5}, single_chroma_rms={single_chroma_rms:.5}"
    );

    bench.finish();
}
