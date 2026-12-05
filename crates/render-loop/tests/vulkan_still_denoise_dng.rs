//! Сквозные GPU-тесты DNG-режимов (`Untouched` vs `Cleaned`), защиты светов и изоляции/утечек серии
//! (`vulkan_still_denoise_dng.rs`, сессия 10 `denoise`, DN8/DN9).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в GPU-тестах падение и есть сигнал о провале"
)]

mod continuity_rig;
mod denoise_rig;
mod still_denoise_rig;
mod still_rig;
mod support;
mod viewfinder_rig;
mod vulkan_support;

use denoise_rig::{BLACK_LEVEL, FRAME_SIZE, FrameSpec, OfferOptions, WHITE_LEVEL, generate_raw_frame};
use isp_vulkan::photo::PhotoConfig;
use render_loop::backend::DisplayBackend;
use render_loop::config::{StillDenoiseConfig, StillDevelopConfig, ViewfinderDenoiseMode};
use still_contract::denoise::{DngOutputMode, DngSampleState, StillDenoiseAlignment, StillDenoiseMode};
use still_contract::develop::DevelopEvent;
use still_contract::plan::FrameSelection;
use still_denoise_rig::{
    RawCapturerResult, StillDenoiseRig, direct_photo_from_raw_bytes, measure_rgba_channels, still_plan,
};

fn raw_flat_patch_stats(raw: &RawCapturerResult, black: f64, white: f64) -> (f64, f64) {
    let span = (white - black).max(1.0);
    let mut vals = Vec::new();
    // Один зелёный канал BGGR `(x % 2 == 1, y % 2 == 0)`, чтобы чистый tint канала не искажал дисперсию.
    for y in (112..208_u32).step_by(2) {
        for x in (81..240_u32).step_by(2) {
            vals.push((f64::from(raw.sample_at(x, y)) - black) / span);
        }
    }
    let n = vals.len() as f64;
    let mean = vals.iter().sum::<f64>() / n;
    let var = vals.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / n;
    (mean, var.sqrt())
}

fn push_ambient_sequence(rig: &mut StillDenoiseRig, specs: &[FrameSpec]) -> Vec<i64> {
    specs
        .iter()
        .map(|&spec| {
            rig.push_frame(OfferOptions {
                spec,
                exposure_ms: 10,
                sensitivity_iso: Some(1600),
                with_paired_meta: true,
            })
        })
        .collect()
}

#[test]
fn untouched_and_cleaned_dng_preserve_contracts_and_highlight_headroom() {
    let Some(mut rig) = StillDenoiseRig::start(
        StillDevelopConfig::default(),
        ViewfinderDenoiseMode::Bilateral5x5,
        12,
        true,
    ) else {
        return;
    };
    let specs: Vec<FrameSpec> = (60..=65_u64)
        .map(|seed| FrameSpec {
            seed,
            highlight_patch: true,
            ..FrameSpec::default()
        })
        .collect();
    push_ambient_sequence(&mut rig, &specs);
    // Выбираем предпоследний кадр: 4 старых предшественника (0..=3) и ещё 1 поздний показ (5) для доказательства.
    let target_spec = specs[4];
    let (_, press) = rig.shown_target_from_end(1);

    let (untouched_facts, untouched_raw, _, _) = rig.run_shot_idle(still_plan(
        1,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        true,
    ));
    let (cleaned_facts, cleaned_raw, _, _) = rig.run_shot_idle(still_plan(
        2,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Cleaned,
        true,
    ));

    assert_eq!(untouched_facts.dng_samples, DngSampleState::Untouched);
    let level_scale = match cleaned_facts.dng_samples {
        DngSampleState::Cleaned { level_scale } => level_scale,
        other => panic!("ожидался DngSampleState::Cleaned, получено {other:?}"),
    };
    assert!(level_scale > 1, "level_scale={level_scale}");
    assert!(u32::from(WHITE_LEVEL) * u32::from(level_scale) <= 65_535);

    let untouched_raw = untouched_raw.expect("Untouched DNG");
    let cleaned_raw = cleaned_raw.expect("Cleaned DNG");
    let expected_raw_bytes: Vec<u8> = generate_raw_frame(target_spec)
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(
        untouched_raw.bytes, expected_raw_bytes,
        "Untouched DNG при включённом шумодаве обязан нести нетронутые отсчёты сенсора"
    );

    let (_u_mean, u_std) = raw_flat_patch_stats(&untouched_raw, f64::from(BLACK_LEVEL), f64::from(WHITE_LEVEL));
    let (c_mean, c_std) = raw_flat_patch_stats(
        &cleaned_raw,
        f64::from(BLACK_LEVEL) * f64::from(level_scale),
        f64::from(WHITE_LEVEL) * f64::from(level_scale),
    );
    assert!(
        c_std < u_std * 0.55 && c_mean > 0.25 && c_mean < 0.45,
        "очищенный DNG должен иметь заметно меньший шум отсчётов: untouched std={u_std}, cleaned std={c_std}, mean={c_mean}"
    );

    // Насыщенный белый участок в очищенном DNG не теряет запас светов и не уходит в пурпур при проявлении.
    let mut scaled_passport = (*rig.passport).clone();
    scaled_passport.static_levels.black_level_pattern = [u32::from(BLACK_LEVEL) * u32::from(level_scale); 4];
    scaled_passport.static_levels.white_level = u32::from(WHITE_LEVEL) * u32::from(level_scale);
    let cleaned_developed = direct_photo_from_raw_bytes(
        rig.backend.context(),
        &scaled_passport,
        &cleaned_raw.bytes,
        &PhotoConfig::default(),
    );
    let untouched_developed = direct_photo_from_raw_bytes(
        rig.backend.context(),
        &rig.passport,
        &untouched_raw.bytes,
        &PhotoConfig::default(),
    );
    let hi_rgb = measure_rgba_channels(&cleaned_developed, FRAME_SIZE, 296..344, 136..184);
    let untouched_hi = measure_rgba_channels(&untouched_developed, FRAME_SIZE, 296..344, 136..184);
    assert!(
        hi_rgb[1] > 0.85
            && hi_rgb[0] <= hi_rgb[1] + 0.03
            && (hi_rgb[0] - untouched_hi[0]).abs() < 0.03
            && (hi_rgb[1] - untouched_hi[1]).abs() < 0.03
            && (hi_rgb[2] - untouched_hi[2]).abs() < 0.03,
        "насыщенный белый в Cleaned DNG не должен терять цвета/давать пурпурный отлив: cleaned={hi_rgb:?}, untouched={untouched_hi:?}"
    );
    rig.shutdown();
}

#[test]
fn burst_abandon_and_detach_leak_zero_leases_while_viewfinder_stays_isolated() {
    let config = StillDevelopConfig {
        denoise: StillDenoiseConfig {
            runup_frames: 4,
            ..StillDenoiseConfig::default()
        },
        ..StillDevelopConfig::default()
    };
    let Some(mut rig) = StillDenoiseRig::start(config, ViewfinderDenoiseMode::Bilateral5x5, 12, true) else {
        return;
    };
    let specs: Vec<FrameSpec> = (1..=8_u64)
        .map(|seed| FrameSpec {
            seed,
            ..FrameSpec::default()
        })
        .collect();
    push_ambient_sequence(&mut rig, &specs);
    let (_, press_a) = rig.shown_target_from_end(2);
    let (_, press_b) = rig.shown_target_from_end(1);
    let vf_before = rig.backend.diagnostics().viewfinder.expect("видоискатель").denoise;

    let sink_a = rig.begin(still_plan(
        10,
        press_a,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Cleaned,
        true,
    ));
    let sink_b = rig.begin(still_plan(
        11,
        press_b,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::ChromaOnlyHalfRes,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    let mut offered_a = false;
    let mut offered_b = false;
    for _ in 0..100 {
        if !offered_a && sink_a.has_secured() {
            rig.offer_readback(10);
            offered_a = true;
        }
        if !offered_b && sink_b.has_secured() {
            rig.offer_readback(11);
            offered_b = true;
        }
        if sink_a.finals() == 1 && sink_b.finals() == 1 {
            break;
        }
        rig.push_frame(OfferOptions::default());
    }
    assert_eq!((sink_a.finals(), sink_b.finals()), (1, 1));
    assert!(
        matches!(sink_a.events().last(), Some(DevelopEvent::PrimaryReadback { .. })),
        "{:?}",
        sink_a.events()
    );
    assert!(
        matches!(sink_b.events().last(), Some(DevelopEvent::PrimaryReadback { .. })),
        "{:?}",
        sink_b.events()
    );
    sink_a.events().clear();
    sink_b.events().clear();

    // Видоискатель продолжил считать свои кадры без сбросов от работы StillDenoiseGpu.
    let vf_after = rig.backend.diagnostics().viewfinder.expect("видоискатель").denoise;
    assert!(vf_after.frames_folded > vf_before.frames_folded);
    assert_eq!(vf_after.frames_restarted, vf_before.frames_restarted);

    // Третий снимок бросаем через отсоединение поверхности прямо во время активного разбега/захвата.
    let (_, press_c) = rig.shown_target_from_end(1);
    let sink_c = rig.begin(still_plan(
        12,
        press_c,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        true,
    ));
    rig.tick_stills_without_new_frames();
    rig.stream.producer().end_stream(rig.epoch);
    for _ in 0..8 {
        let _ = rig.backend.render_and_present(viewfinder_rig::timing(rig.frame_index));
        rig.frame_index += 1;
        rig.backend.advance_stills();
    }
    rig.backend.detach();
    sink_c.events().clear();

    vulkan_support::assert_no_validation_errors(rig.backend.context());
    let stream = rig.stream;
    drop(rig.backend);

    let counters = stream.counters();
    assert_eq!(
        counters.leaked_leases, 0,
        "после серии и отмены не должно остаться ни одного удержания кольца: {counters:?}"
    );
    assert_eq!(
        counters.frames_outstanding, 0,
        "все кадры потока должны вернуться в пул: {counters:?}"
    );
}
