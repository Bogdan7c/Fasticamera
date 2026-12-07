//! Тесты профиля выхода: конструкторы, отказ заделов и выбор кривой.

use super::{OutputBitDepth, OutputProfile, OutputRendering, OutputTransfer, UnsupportedOutputProfile};
use crate::image::DisplayGamut;
use crate::transfer::{srgb_decode, srgb_encode};
use crate::transfer_hdr::{
    ACESCCT_CUT_ENCODED, ACESCCT_CUT_LINEAR, ACESCCT_INTERCEPT, acescct_decode, acescct_encode,
    acescct_encode_unclamped, hdr_highlight_boost, hdr_hlg_decode, hdr_hlg_encode, hdr_pq_decode, hdr_pq_encode,
    hlg_oetf_bt2100, pq_decode_nits, pq_encode_nits,
};
use crate::view_assist::acescct_to_sdr_preview;

#[test]
fn srgb_and_display_p3_profiles_are_supported_sdr_eight_bit() {
    for (profile, gamut) in [
        (OutputProfile::srgb(), DisplayGamut::Srgb),
        (OutputProfile::display_p3(), DisplayGamut::DisplayP3),
        (OutputProfile::sdr(DisplayGamut::DisplayP3), DisplayGamut::DisplayP3),
    ] {
        assert_eq!(profile.gamut(), gamut);
        assert_eq!(profile.rendering(), OutputRendering::DisplayReferredSdr);
        assert_eq!(profile.transfer(), OutputTransfer::Srgb);
        assert_eq!(profile.bit_depth(), OutputBitDepth::Eight);
        assert_eq!(profile.hdr_peak_nits(), None);
        assert_eq!(profile.check_supported(), Ok(()));
    }
}

#[test]
fn hdr_hlg_pq_and_acescct_profiles_are_supported_ten_bit() {
    let hlg = OutputProfile::hdr_hlg_bt2020();
    assert_eq!(hlg.gamut(), DisplayGamut::Rec2020);
    assert_eq!(hlg.rendering(), OutputRendering::Hdr);
    assert_eq!(hlg.transfer(), OutputTransfer::HlgBt2100);
    assert_eq!(hlg.bit_depth(), OutputBitDepth::Ten);
    assert_eq!(hlg.hdr_peak_nits(), Some(1000));
    assert_eq!(hlg.check_supported(), Ok(()));

    let pq = OutputProfile::hdr_pq_bt2020(1000);
    assert_eq!(pq.gamut(), DisplayGamut::Rec2020);
    assert_eq!(pq.rendering(), OutputRendering::Hdr);
    assert_eq!(
        pq.transfer(),
        OutputTransfer::PqSt2084 {
            nominal_peak_nits: 1000
        }
    );
    assert_eq!(pq.bit_depth(), OutputBitDepth::Ten);
    assert_eq!(pq.hdr_peak_nits(), Some(1000));
    assert_eq!(pq.check_supported(), Ok(()));

    let log = OutputProfile::log_acescct_ap1();
    assert_eq!(log.gamut(), DisplayGamut::AcesAp1);
    assert_eq!(log.rendering(), OutputRendering::SceneLog);
    assert_eq!(log.transfer(), OutputTransfer::Acescct);
    assert_eq!(log.bit_depth(), OutputBitDepth::Ten);
    assert_eq!(log.hdr_peak_nits(), None);
    assert_eq!(log.check_supported(), Ok(()));
}

#[test]
fn mismatched_renderings_and_bit_depths_are_refused_with_distinct_errors() {
    for rendering in [OutputRendering::SceneLog, OutputRendering::Hdr] {
        let profile = OutputProfile::display_p3().with_rendering(rendering);
        assert_eq!(
            profile.check_supported(),
            Err(UnsupportedOutputProfile::Rendering(rendering))
        );
        assert_eq!(profile.gamut(), DisplayGamut::DisplayP3);
    }
    let ten_srgb = OutputProfile::srgb().with_bit_depth(OutputBitDepth::Ten);
    assert_eq!(
        ten_srgb.check_supported(),
        Err(UnsupportedOutputProfile::BitDepth(OutputBitDepth::Ten))
    );
    let eight_hlg = OutputProfile::hdr_hlg_bt2020().with_bit_depth(OutputBitDepth::Eight);
    assert_eq!(
        eight_hlg.check_supported(),
        Err(UnsupportedOutputProfile::BitDepth(OutputBitDepth::Eight))
    );
    let bad_peak = OutputProfile::hdr_pq_bt2020(50);
    assert_eq!(
        bad_peak.check_supported(),
        Err(UnsupportedOutputProfile::InvalidHdrPeakNits(50))
    );
}

#[test]
fn srgb_transfer_matches_the_srgb_curve_bit_for_bit() {
    for step in 0..=256_u32 {
        let value = step as f32 / 256.0;
        assert_eq!(OutputTransfer::Srgb.encode(value), srgb_encode(value));
        assert_eq!(OutputTransfer::Srgb.decode(value), srgb_decode(value));
    }
    assert_eq!(OutputTransfer::Srgb.encode(f32::NAN), 0.0);
}

#[test]
fn acescct_reference_vectors_match_academy_s_2016_001() {
    // Чёрный (0.0 → intercept 0.072905534), стык 0.0078125 → 0.15525114, 18% серый → 0.4135884,
    // единица → 0.5547945, высокий свет 16.0 → 0.7831050 (без раннего клипа VA1).
    let vectors = [
        (0.0_f32, ACESCCT_INTERCEPT, 1e-6),
        (ACESCCT_CUT_LINEAR, ACESCCT_CUT_ENCODED, 1e-6),
        (0.18_f32, 0.413_588_4, 1e-6),
        (1.0_f32, 0.554_794_5, 1e-6),
        (16.0_f32, 0.783_105, 1e-6),
    ];
    for (lin, expected, tol) in vectors {
        let enc = acescct_encode_unclamped(lin);
        assert!(
            (enc - expected).abs() <= tol,
            "lin={lin}: got {enc}, expected {expected}"
        );
        let dec = acescct_decode(enc);
        assert!((dec - lin).abs() <= 1e-5, "roundtrip lin={lin}: got {dec}");
    }
    assert_eq!(acescct_encode(f32::NAN), 0.0);
    assert_eq!(acescct_encode(0.18), OutputTransfer::Acescct.encode(0.18));
    // Задел VA1: 16.0 и 32.0 строго возрастают без насыщения в 1.0.
    assert!(acescct_encode(32.0) > acescct_encode(16.0));
    assert!(acescct_encode(32.0) < 1.0);
}

#[test]
fn pq_and_hlg_reference_vectors_and_va1_highlight_boost() {
    // SMPTE ST 2084: 100 нит → ~0.5080784, 203 нит → ~0.5806889, 1000 нит → ~0.751827.
    assert!((pq_encode_nits(100.0) - 0.508_078_4).abs() < 1e-5);
    assert!((pq_encode_nits(203.0) - 0.580_688_9).abs() < 1e-5);
    assert!((pq_encode_nits(1000.0) - 0.751_827_1).abs() < 1e-5);
    let decoded_203 = pq_decode_nits(pq_encode_nits(203.0));
    assert!((decoded_203 - 203.0).abs() < 0.02, "decoded_203={decoded_203}");
    assert!((hdr_pq_decode(hdr_pq_encode(2.5, 1000)) - 2.5).abs() < 1e-4);

    // BT.2100 HLG: 1/12 → 0.5, BT.2408 203 нит (rel=1.0) → ~0.750, 1000 нит → 1.0.
    assert!((hlg_oetf_bt2100(1.0 / 12.0) - 0.5).abs() < 1e-6);
    assert!((hdr_hlg_encode(1.0) - 0.750_1).abs() < 1e-3);
    assert!((hdr_hlg_encode(1000.0 / 203.0) - 1.0).abs() < 1e-5);
    assert!((hdr_hlg_decode(hdr_hlg_encode(2.5)) - 2.5).abs() < 1e-4);

    // Расширение светов VA1: на диффузном белом 1.0, выше — монотонно до пика < peak_ratio.
    let diffuse = 0.075 / 0.18;
    assert_eq!(hdr_highlight_boost([diffuse; 3], diffuse, 1000.0 / 203.0), 1.0);
    let b2 = hdr_highlight_boost([diffuse * 2.0; 3], diffuse, 1000.0 / 203.0);
    let b8 = hdr_highlight_boost([diffuse * 8.0; 3], diffuse, 1000.0 / 203.0);
    assert!(b2 > 1.0 && b8 > b2 && b8 < 1000.0 / 203.0);
}

#[test]
fn view_assist_maps_acescct_mid_gray_and_highlights_smoothly() {
    let mid_log = acescct_encode(0.18);
    let srgb_mid = acescct_to_sdr_preview([mid_log; 3], DisplayGamut::Srgb);
    let p3_mid = acescct_to_sdr_preview([mid_log; 3], DisplayGamut::DisplayP3);
    assert!((srgb_mid[0] - srgb_encode(0.20)).abs() < 1e-4);
    assert!((srgb_mid[0] - srgb_mid[1]).abs() < 1e-5);
    assert!((p3_mid[0] - srgb_encode(0.20)).abs() < 1e-4);

    // Высокие света (+4.5 EV) плавно сжимаются без жёсткого клиппинга до 1.0.
    let high = acescct_to_sdr_preview([acescct_encode(4.0); 3], DisplayGamut::Srgb);
    assert!(high[0] > 0.90 && high[0] < 0.99);
}
