//! Проверка записи `Untouched` и `Cleaned` DNG (`DngSampleState`, DN9):
//! * `Untouched`: `NoiseProfile` есть, `NoiseReductionApplied` нет, `DNGBackwardVersion == 1.1.0.0`;
//! * `Cleaned { level_scale: 64 }`: `BlackLevel` и `WhiteLevel` масштабированы на 64, `NoiseReductionApplied == 1/1`,
//!   `NoiseProfile` отсутствует, `DNGBackwardVersion == 1.2.0.0` (или `1.3.0.0` при `GainMap`);
//! * недопустимый `level_scale` (`0` или переполнение `u16`) отвергается до записи.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тесты")]

mod support;

use std::sync::Arc;

use camera_contract::frame_passport::{NoiseModelCoefficients, NoiseProfile};
use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::lens_shading::LensShadingGainGrid;
use photo_output::dng::{DngError, DngInputs, write_dng};
use still_contract::denoise::DngSampleState;
use still_contract::lens_shading::AppliedLensShading;
use support::still_fixture::{camera_description, capture_moment, main_camera_stream, still_facts, synthetic_raw};
use support::tiff_reader::ParsedTiff;

const RAW_SIZE: PixelSize = PixelSize::new(16, 12);
const TAG_DNG_BACKWARD_VERSION: u16 = 50707;
const TAG_BLACK_LEVEL: u16 = 50714;
const TAG_WHITE_LEVEL: u16 = 50717;
const TAG_NOISE_REDUCTION_APPLIED: u16 = 50935;
const TAG_NOISE_PROFILE: u16 = 51041;

fn write_into(facts: &still_contract::shot::StillFrameFacts, out: &mut Vec<u8>) -> Result<(), DngError> {
    let raw = synthetic_raw(RAW_SIZE);
    let camera = camera_description();
    let moment = capture_moment();
    write_dng(
        &DngInputs {
            facts,
            raw: &raw,
            camera: &camera,
            captured_at: &moment,
        },
        out,
    )
}

fn write_bytes(facts: &still_contract::shot::StillFrameFacts) -> Result<Vec<u8>, DngError> {
    let mut out = Vec::new();
    write_into(facts, &mut out)?;
    Ok(out)
}

fn base_facts() -> still_contract::shot::StillFrameFacts {
    let area = PixelRect {
        left: 0,
        top: 0,
        size: RAW_SIZE,
    };
    let mut facts = still_facts(main_camera_stream(area), area);
    facts.capture.color.noise_profile = Some(NoiseProfile(
        [NoiseModelCoefficients {
            scale: 1.0e-4,
            offset: 2.0e-6,
        }; 4],
    ));
    facts
}

#[test]
fn untouched_keeps_sensor_noise_profile_and_no_noise_reduction_applied_tag() {
    let facts = base_facts();
    assert_eq!(facts.dng_samples, DngSampleState::Untouched);

    let bytes = write_bytes(&facts).unwrap();
    let tiff = ParsedTiff::open(&bytes);
    let ifd = tiff.first_ifd();

    assert_eq!(ifd.entry(TAG_DNG_BACKWARD_VERSION).bytes(), &[1, 1, 0, 0]);
    assert_eq!(ifd.entry(TAG_WHITE_LEVEL).longs(), vec![1023]);
    assert!(ifd.maybe(TAG_NOISE_PROFILE).is_some());
    assert!(ifd.maybe(TAG_NOISE_REDUCTION_APPLIED).is_none());
}

#[test]
fn cleaned_scales_levels_sets_noise_reduction_applied_and_omits_noise_profile() {
    let mut facts = base_facts();
    facts.dng_samples = DngSampleState::Cleaned { level_scale: 64 };

    let bytes = write_bytes(&facts).unwrap();
    let tiff = ParsedTiff::open(&bytes);
    let ifd = tiff.first_ifd();

    assert_eq!(ifd.entry(TAG_DNG_BACKWARD_VERSION).bytes(), &[1, 2, 0, 0]);
    assert_eq!(ifd.entry(TAG_WHITE_LEVEL).longs(), vec![1023 * 64]);
    let untouched_black = ParsedTiff::open(&write_bytes(&base_facts()).unwrap())
        .first_ifd()
        .entry(TAG_BLACK_LEVEL)
        .rationals();
    let cleaned_black = ifd.entry(TAG_BLACK_LEVEL).rationals();
    assert_eq!(cleaned_black.len(), untouched_black.len());
    for ((cn, cd), (un, ud)) in cleaned_black.iter().zip(&untouched_black) {
        assert_eq!(*cn, un * 64);
        assert_eq!(*cd, *ud);
    }
    assert_eq!(ifd.entry(TAG_NOISE_REDUCTION_APPLIED).rationals(), vec![(1, 1)]);
    assert!(
        ifd.maybe(TAG_NOISE_PROFILE).is_none(),
        "у очищенного DNG сенсорный NoiseProfile должен отсутствовать"
    );
}

#[test]
fn cleaned_with_gain_map_keeps_backward_version_1_3() {
    let mut facts = base_facts();
    facts.dng_samples = DngSampleState::Cleaned { level_scale: 64 };
    let grid = LensShadingGainGrid::new(2, 2, vec![[1.0_f32; 4]; 4]).unwrap();
    facts.lens_shading = AppliedLensShading::Applied(Arc::new(grid));

    let bytes = write_bytes(&facts).unwrap();
    let ifd = ParsedTiff::open(&bytes).first_ifd();
    assert_eq!(ifd.entry(TAG_DNG_BACKWARD_VERSION).bytes(), &[1, 3, 0, 0]);
    assert_eq!(ifd.entry(TAG_NOISE_REDUCTION_APPLIED).rationals(), vec![(1, 1)]);
    assert!(ifd.maybe(TAG_NOISE_PROFILE).is_none());
}

#[test]
fn cleaned_rejects_zero_or_overflowing_level_scale_and_writes_zero_bytes() {
    for bad_scale in [0_u16, 65] {
        let mut facts = base_facts();
        facts.dng_samples = DngSampleState::Cleaned { level_scale: bad_scale };
        let mut out = Vec::new();
        let err = write_into(&facts, &mut out).unwrap_err();
        assert!(matches!(err, DngError::InvalidInput(_)), "scale={bad_scale}: {err:?}");
        assert!(out.is_empty(), "при отказе DNG не должен писать ни байта");
    }
}
