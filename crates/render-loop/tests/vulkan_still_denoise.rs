//! Сквозные GPU-тесты шумодава снимков (сессия 10 `denoise`, DN8/DN81/DN83) через настоящий
//! `VulkanDisplayBackend` на RADV с полной validation:
//! 1. `Off` — бит-в-бит прямой конвейер `PhotoDeveloper` (`HamiltonAdams5x5`) и сырой кадр без потерь.
//! 2. 4-кадровый разбег по кольцу снижает шум ниже `0`-кадрового и `Off`, сохраняя резкость полос и выбор кадра.
//! 3. `ChromaOnlyHalfRes` снижает цветной шум при сохранении яркости ближе к `Off`, чем `Bilateral5x5`.
//! 4. Короткое (`Short`) и пустое (`RingHadNoPredecessors`) кольца снимают немедленно без ожидания новых кадров.
//! 5. Кадр со вспышкой пропускает разбег (`Skipped { FlashFrame }`) и не смешивается с окружающими кадрами кольца.
//! 6. Движущийся объект в предшественниках не оставляет привидений на целевом кадре.
//!
//! (DNG-контракты и утечки серии — в `vulkan_still_denoise_dng.rs`.)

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

use camera_contract::auto_exposure::{ExposureDirective, ExposureProduct};
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::control::{ColorTemperature, Tint, WhiteBalanceSetting};
use camera_contract::flash::{FlashDirective, FlashFramePlan, FlashShare, FlashShotId, PreflashMetering};
use denoise_rig::{FrameSpec, OfferOptions, generate_raw_frame};
use isp_vulkan::photo::PhotoConfig;
use render_loop::config::{StillDevelopConfig, ViewfinderDenoiseMode};
use still_contract::denoise::{
    DngOutputMode, DngSampleState, StillDenoiseAlignment, StillDenoiseMode, StillRunupOutcome, StillRunupSkipReason,
};
use still_contract::frame_choice::FrameChoice;
use still_contract::plan::FrameSelection;
use still_denoise_rig::{StillDenoiseRig, direct_photo_from_raw_bytes, measure_rgba_patch, still_plan};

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
fn off_mode_matches_direct_hamilton_adams_and_keeps_raw_bit_exact() {
    let Some(mut rig) = StillDenoiseRig::start(StillDevelopConfig::default(), ViewfinderDenoiseMode::Off, 12, true)
    else {
        return;
    };
    let spec = FrameSpec {
        seed: 10,
        detail_bars: true,
        ..FrameSpec::default()
    };
    push_ambient_sequence(&mut rig, &[spec; 6]);

    // Берём предпоследний показ, чтобы следующий кадр в журнале уже доказывал ShownAtPress.
    let (shown_ts, press) = rig.shown_target_from_end(1);
    let plan = still_plan(
        1,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Off,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        true,
    );
    let (facts, raw, _size, rgba) = rig.run_shot_idle(plan);
    assert_eq!(facts.sensor_timestamp.as_nanos(), shown_ts);
    assert_eq!(
        facts.runup,
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::DenoiseDisabled
        }
    );
    assert_eq!(facts.dng_samples, DngSampleState::Untouched);

    let raw = raw.expect("DNG запрошен");
    let expected_samples = generate_raw_frame(spec);
    let expected_raw_bytes: Vec<u8> = expected_samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    assert_eq!(
        raw.bytes, expected_raw_bytes,
        "в режиме Off сырые отсчёты обязаны совпадать с кадром сенсора бит-в-бит"
    );

    let direct_rgba = direct_photo_from_raw_bytes(
        rig.backend.context(),
        &rig.passport,
        &expected_raw_bytes,
        &PhotoConfig::default(),
    );
    assert_eq!(
        rgba, direct_rgba,
        "проявление Off обязано совпадать бит-в-бит с прямым Hamilton–Adams PhotoDeveloper"
    );
    rig.shutdown();
}

#[test]
fn four_frame_runup_reduces_noise_below_zero_runup_and_preserves_detail_and_frame_choice() {
    let Some(mut rig) = StillDenoiseRig::start(
        StillDevelopConfig::default(),
        ViewfinderDenoiseMode::Bilateral5x5,
        12,
        true,
    ) else {
        return;
    };
    let specs: Vec<FrameSpec> = (1..=6_u64)
        .map(|seed| FrameSpec {
            seed,
            detail_bars: true,
            ..FrameSpec::default()
        })
        .collect();
    push_ambient_sequence(&mut rig, &specs);
    // Кадр 4 имеет 4 предшественника (0..=3) и 1 следующий показ (5) для доказательства ShownAtPress.
    let (target_ts, press) = rig.shown_target_from_end(1);

    let (off_facts, _, size, off_rgba) = rig.run_shot_idle(still_plan(
        1,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Off,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    let (zero_facts, _, _, zero_rgba) = rig.run_shot_idle(still_plan(
        2,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        Some(0),
        DngOutputMode::Untouched,
        false,
    ));
    let (four_facts, _, _, four_rgba) = rig.run_shot_idle(still_plan(
        3,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));

    assert_eq!(off_facts.sensor_timestamp.as_nanos(), target_ts);
    assert_eq!(zero_facts.sensor_timestamp.as_nanos(), target_ts);
    assert_eq!(four_facts.sensor_timestamp.as_nanos(), target_ts);
    assert!(matches!(off_facts.choice, FrameChoice::ShownAtPress { .. }));
    assert!(matches!(four_facts.choice, FrameChoice::ShownAtPress { .. }));
    assert_eq!(
        zero_facts.runup,
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::ConfiguredZero
        }
    );
    assert_eq!(four_facts.runup, StillRunupOutcome::Full { frames_used: 4 });

    let off_flat = measure_rgba_patch(&off_rgba, size, 80..240, 112..208);
    let zero_flat = measure_rgba_patch(&zero_rgba, size, 80..240, 112..208);
    let four_flat = measure_rgba_patch(&four_rgba, size, 80..240, 112..208);

    assert!(
        four_flat.std_luma < zero_flat.std_luma * 0.85 && four_flat.std_luma < off_flat.std_luma * 0.55,
        "4-кадровый разбег должен снижать шум яркости ниже 0-разбега и Off: off={}, zero={}, four={}",
        off_flat.std_luma,
        zero_flat.std_luma,
        four_flat.std_luma
    );
    assert!(
        four_flat.std_chroma < off_flat.std_chroma * 0.55,
        "4-кадровый разбег должен снижать цветной шум ниже Off: off={}, four={}",
        off_flat.std_chroma,
        four_flat.std_chroma
    );

    let off_bars = measure_rgba_patch(&off_rgba, size, 72..152, 268..332);
    let four_bars = measure_rgba_patch(&four_rgba, size, 72..152, 268..332);
    assert!(
        four_bars.std_luma > off_bars.std_luma * 0.70,
        "резкость полос должна сохраниться: off={}, four={}",
        off_bars.std_luma,
        four_bars.std_luma
    );
    rig.shutdown();
}

#[test]
fn chroma_only_reduces_chroma_noise_while_keeping_luma_closer_to_off_than_bilateral() {
    let Some(mut rig) = StillDenoiseRig::start(
        StillDevelopConfig::default(),
        ViewfinderDenoiseMode::Bilateral5x5,
        12,
        true,
    ) else {
        return;
    };
    let specs: Vec<FrameSpec> = (10..=15_u64)
        .map(|seed| FrameSpec {
            seed,
            ..FrameSpec::default()
        })
        .collect();
    push_ambient_sequence(&mut rig, &specs);
    let (_, press) = rig.shown_target_from_end(1);

    let (_, _, size, off_rgba) = rig.run_shot_idle(still_plan(
        1,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Off,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    let (chroma_facts, _, _, chroma_rgba) = rig.run_shot_idle(still_plan(
        2,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::ChromaOnlyHalfRes,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    let (_, _, _, bil_rgba) = rig.run_shot_idle(still_plan(
        3,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    let (_, _, _, bil3_rgba) = rig.run_shot_idle(still_plan(
        4,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral3x3,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    assert_eq!(chroma_facts.runup, StillRunupOutcome::Full { frames_used: 4 });

    let off = measure_rgba_patch(&off_rgba, size, 80..240, 112..208);
    let chroma = measure_rgba_patch(&chroma_rgba, size, 80..240, 112..208);
    let bil = measure_rgba_patch(&bil_rgba, size, 80..240, 112..208);
    let bil3 = measure_rgba_patch(&bil3_rgba, size, 80..240, 112..208);

    assert!(
        bil3.std_luma < off.std_luma * 0.65 && bil3.std_chroma < off.std_chroma * 0.65,
        "Bilateral3x3 должен снижать яркостный и цветной шум снимка: off=({}, {}), bil3=({}, {})",
        off.std_luma,
        off.std_chroma,
        bil3.std_luma,
        bil3.std_chroma
    );

    assert!(
        chroma.std_chroma < off.std_chroma * 0.65,
        "ChromaOnlyHalfRes обязан чистить цветной шум: off={}, chroma={}",
        off.std_chroma,
        chroma.std_chroma
    );
    assert!(
        chroma.std_luma > bil.std_luma,
        "в ChromaOnlyHalfRes пространственная яркость не сглажена, поэтому std_luma ({}) > Bilateral5x5 ({})",
        chroma.std_luma,
        bil.std_luma
    );
    rig.shutdown();
}

#[test]
fn short_ring_and_empty_ring_shoot_immediately_with_honest_outcomes() {
    // 1. В кольце только 2 более старых предшественника (кадр 2 из 0..=3): Short { 2, 4 } без ожидания.
    let Some(mut short_rig) = StillDenoiseRig::start(
        StillDevelopConfig::default(),
        ViewfinderDenoiseMode::Bilateral5x5,
        12,
        true,
    ) else {
        return;
    };
    let short_specs = [
        FrameSpec {
            seed: 21,
            ..FrameSpec::default()
        },
        FrameSpec {
            seed: 22,
            ..FrameSpec::default()
        },
        FrameSpec {
            seed: 23,
            ..FrameSpec::default()
        },
        FrameSpec {
            seed: 24,
            ..FrameSpec::default()
        },
    ];
    push_ambient_sequence(&mut short_rig, &short_specs);
    let (_, press_short) = short_rig.shown_target_from_end(1);
    let (short_facts, _, _, _) = short_rig.run_shot_idle(still_plan(
        1,
        press_short,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    assert_eq!(
        short_facts.runup,
        StillRunupOutcome::Short {
            frames_used: 2,
            requested: 4
        }
    );
    short_rig.shutdown();

    // 2. Перед первым кадром (0 из 0..=1) нет предшественников в кольце: RingHadNoPredecessors без ожидания.
    let Some(mut empty_rig) = StillDenoiseRig::start(
        StillDevelopConfig::default(),
        ViewfinderDenoiseMode::Bilateral5x5,
        12,
        true,
    ) else {
        return;
    };
    push_ambient_sequence(
        &mut empty_rig,
        &[
            FrameSpec {
                seed: 31,
                ..FrameSpec::default()
            },
            FrameSpec {
                seed: 32,
                ..FrameSpec::default()
            },
        ],
    );
    let (_, press_empty) = empty_rig.shown_target_from_end(1);
    let (empty_facts, _, _, _) = empty_rig.run_shot_idle(still_plan(
        2,
        press_empty,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    assert_eq!(
        empty_facts.runup,
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::RingHadNoPredecessors
        }
    );
    empty_rig.shutdown();
}

fn publish_flash_plan(rig: &StillDenoiseRig, shot: FlashShotId, ambient_ts: i64) {
    rig.exposure_directives.publish(ExposureDirective {
        flash: FlashDirective {
            preflash: PreflashMetering::Inactive,
            planned: Some(FlashFramePlan {
                shot,
                ambient_frame: SensorTimestamp::from_nanos(ambient_ts),
                // 10 мс × ISO 1600 = 16.0 с·ISO (совпадает с кадрами OfferOptions этого теста).
                mid_gray_product: ExposureProduct::from_seconds_iso(16.0).expect("произведение"),
                flash_share: FlashShare::new(0.6),
                led_white: WhiteBalanceSetting {
                    temperature: ColorTemperature::from_kelvin(4000.0).expect("kelvin"),
                    tint: Tint::NEUTRAL,
                },
            }),
        },
        ..ExposureDirective::DEFAULT
    });
}

#[test]
fn flash_frame_skips_ambient_ring_and_avoids_ambient_bleed() {
    let shot = FlashShotId(41);
    let ambient_spec = FrameSpec {
        seed: 50,
        flat_override: Some(0.15),
        scene_scale: 0.25,
        ..FrameSpec::default()
    };
    let flash_spec = FrameSpec {
        seed: 99,
        flat_override: Some(0.55),
        scene_scale: 1.0,
        ..FrameSpec::default()
    };

    // Прогон A: полное кольцо из 6 более тёмных окружающих кадров перед вспышкой.
    let Some(mut full_rig) = StillDenoiseRig::start(
        StillDevelopConfig::default(),
        ViewfinderDenoiseMode::Bilateral5x5,
        12,
        true,
    ) else {
        return;
    };
    let first_ts = push_ambient_sequence(&mut full_rig, &[ambient_spec])[0];
    publish_flash_plan(&full_rig, shot, first_ts);
    push_ambient_sequence(&mut full_rig, &[ambient_spec; 5]);
    let (_, press_full) = full_rig.shown_target_from_end(1);
    full_rig.offer_flash_frame(
        shot.0,
        OfferOptions {
            spec: flash_spec,
            exposure_ms: 10,
            sensitivity_iso: Some(1600),
            with_paired_meta: true,
        },
    );
    let (full_facts, _, size, full_flash_rgba) = full_rig.run_shot_idle(still_plan(
        1,
        press_full,
        FrameSelection::FlashFrame { shot },
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    assert_eq!(
        full_facts.runup,
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::FlashFrame
        }
    );
    full_rig.shutdown();

    // Прогон B: тот же кадр вспышки при ring_frames = 1 (в кольце только сам кадр вспышки, без предшественников).
    let Some(mut solo_rig) = StillDenoiseRig::start(
        StillDevelopConfig::default(),
        ViewfinderDenoiseMode::Bilateral5x5,
        1,
        true,
    ) else {
        return;
    };
    let solo_first = push_ambient_sequence(&mut solo_rig, &[ambient_spec])[0];
    publish_flash_plan(&solo_rig, shot, solo_first);
    push_ambient_sequence(&mut solo_rig, &[ambient_spec]);
    let (_, press_solo) = solo_rig.shown_target_from_end(1);
    solo_rig.offer_flash_frame(
        shot.0,
        OfferOptions {
            spec: flash_spec,
            exposure_ms: 10,
            sensitivity_iso: Some(1600),
            with_paired_meta: true,
        },
    );
    let (solo_facts, _, _, solo_flash_rgba) = solo_rig.run_shot_idle(still_plan(
        2,
        press_solo,
        FrameSelection::FlashFrame { shot },
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    assert_eq!(
        solo_facts.runup,
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::FlashFrame
        }
    );

    let with_ring = measure_rgba_patch(&full_flash_rgba, size, 80..240, 112..208);
    let solo = measure_rgba_patch(&solo_flash_rgba, size, 80..240, 112..208);
    assert!(
        (with_ring.mean_luma - solo.mean_luma).abs() < 0.005,
        "вспышка не должна подмешивать тёмных соседей из кольца: with_ring={}, solo={}",
        with_ring.mean_luma,
        solo.mean_luma
    );
    assert_eq!(
        full_flash_rgba, solo_flash_rgba,
        "чистка одного кадра со вспышкой обязана совпадать бит-в-бит независимо от предшественников в кольце"
    );
    solo_rig.shutdown();
}

#[test]
fn moving_object_in_predecessors_leaves_no_ghost_trail() {
    let Some(mut rig) = StillDenoiseRig::start(
        StillDevelopConfig::default(),
        ViewfinderDenoiseMode::Bilateral5x5,
        12,
        true,
    ) else {
        return;
    };
    let mut specs: Vec<FrameSpec> = (1..=4_u64)
        .map(|seed| FrameSpec {
            seed,
            moving_box: Some((150, 150)),
            flat_override: Some(0.18),
            ..FrameSpec::default()
        })
        .collect();
    // Целевой кадр (индекс 4) + замыкающий кадр для доказательства ShownAtPress (индекс 5).
    specs.push(FrameSpec {
        seed: 5,
        moving_box: Some((70, 110)),
        flat_override: Some(0.18),
        ..FrameSpec::default()
    });
    specs.push(FrameSpec {
        seed: 6,
        moving_box: Some((70, 110)),
        flat_override: Some(0.18),
        ..FrameSpec::default()
    });
    push_ambient_sequence(&mut rig, &specs);
    let (_, press) = rig.shown_target_from_end(1);

    let (off_facts, _, size, off_rgba) = rig.run_shot_idle(still_plan(
        1,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Off,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    let (den_facts, _, _, den_rgba) = rig.run_shot_idle(still_plan(
        2,
        press,
        FrameSelection::ShownAtPress,
        StillDenoiseMode::Bilateral5x5,
        StillDenoiseAlignment::GyroAndImage,
        None,
        DngOutputMode::Untouched,
        false,
    ));
    assert_eq!(
        off_facts.runup,
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::DenoiseDisabled
        }
    );
    assert_eq!(den_facts.runup, StillRunupOutcome::Full { frames_used: 4 });

    let off_old = measure_rgba_patch(&off_rgba, size, 154..174, 154..174).mean_luma;
    let den_old = measure_rgba_patch(&den_rgba, size, 154..174, 154..174).mean_luma;
    assert!(
        (den_old - off_old).abs() < 0.03,
        "привидение на старом месте движущегося объекта: off={off_old}, denoise={den_old}"
    );

    let off_new = measure_rgba_patch(&off_rgba, size, 74..94, 114..134).mean_luma;
    let den_new = measure_rgba_patch(&den_rgba, size, 74..94, 114..134).mean_luma;
    assert!(
        den_new > off_old + 0.15 && (den_new - off_new).abs() < 0.05,
        "целевой движущийся объект потерялся или исказился: off_new={off_new}, den_new={den_new}"
    );
    rig.shutdown();
}
