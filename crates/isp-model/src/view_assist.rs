//! Эталон `View Assist` (решение `A1` сессии 03) для экранного композитора `ImageCompositor`.
//!
//! Без второго прогона ISP: `VideoFastIsp` пишет выходной сигнал (`ACEScct`, `HLG10` или `PQ10`)
//! один раз в `VideoOutputImage`, а при выводе на экран фрагментный шейдер композитора переводит
//! эти коды в sRGB/Display P3 по формулам этого модуля.

use crate::color::working_space::ap1_to_gamut;
use crate::image::DisplayGamut;
use crate::transfer_hdr::{
    acescct_decode, encode_sdr_clamped, hdr_hlg_decode, hdr_linear_to_sdr_rolloff, hdr_pq_decode,
};

/// Контраст нейтральной кино-кривой `View Assist` (`A1`): мягкий S-роллофф без резкого среза светов.
pub const VIEW_ASSIST_TONE_CONTRAST: f32 = 1.25;
/// Опорная точка 18% серого ACES AP1 (`0.18`) → `0.20` линейного экрана (как в AgX/ACES, ~0.484 sRGB).
pub const VIEW_ASSIST_SCENE_GREY: f32 = 0.18;
/// `s = 0.18 * ((1 - 0.20) / 0.20)^(1 / 1.25) = 0.18 * 4^0.8` → `s^1.25 = 0.18^1.25 * 4.0`.
pub const VIEW_ASSIST_TONE_SCALE_POW: f32 = 0.468_976_02;

/// Нейтральная кино-S-кривая для одного линейного канала AP1 (`0.18 → 0.20`, `∞ → 1.0`).
#[inline]
pub fn view_assist_acescct_tone_channel(linear_ap1: f32) -> f32 {
    if linear_ap1.is_nan() || linear_ap1 <= 0.0 {
        return 0.0;
    }
    let xp = linear_ap1.powf(VIEW_ASSIST_TONE_CONTRAST);
    xp / (xp + VIEW_ASSIST_TONE_SCALE_POW)
}

/// Перевод одного пикселя `ACEScct [0, 1]³` в закодированный SDR (`Srgb` или `DisplayP3`) для `View Assist`.
///
/// Цепочка (`A1`): `ACEScct → Linear AP1 → нейтральная кино-кривая по каналам → AP1 → target_gamut → sRGB OETF`.
pub fn acescct_to_sdr_preview(acescct_rgb: [f32; 3], target_gamut: DisplayGamut) -> [f32; 3] {
    let lin_ap1 = acescct_rgb.map(|c| acescct_decode(c).max(0.0));
    let toned_ap1 = lin_ap1.map(view_assist_acescct_tone_channel);
    let matrix = match ap1_to_gamut(target_gamut) {
        Ok(m) => m.to_f32(),
        Err(_) => return [0.0; 3],
    };
    let linear_display = matrix.apply(toned_ap1);
    encode_sdr_clamped(linear_display)
}

/// Матрица `Linear Rec. 2020 (D65) → target_gamut (D65)` в `f32` для превью HDR на SDR-экране.
fn rec2020_to_gamut(target_gamut: DisplayGamut) -> [f32; 9] {
    let matrix = match crate::color::working_space::working_to_output(target_gamut) {
        Ok(m) => m.to_f32().rows,
        Err(_) => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };
    [
        matrix[0][0],
        matrix[0][1],
        matrix[0][2],
        matrix[1][0],
        matrix[1][1],
        matrix[1][2],
        matrix[2][0],
        matrix[2][1],
        matrix[2][2],
    ]
}

fn apply_3x3(m: [f32; 9], v: [f32; 3]) -> [f32; 3] {
    [
        (m[0] * v[0] + m[1] * v[1]) + m[2] * v[2],
        (m[3] * v[0] + m[4] * v[1]) + m[5] * v[2],
        (m[6] * v[0] + m[7] * v[1]) + m[8] * v[2],
    ]
}

/// Перевод одного пикселя `HLG10 BT.2020` в SDR-превью (`Srgb` или `DisplayP3`) для экрана.
pub fn hdr_hlg_to_sdr_preview(hlg_rgb: [f32; 3], target_gamut: DisplayGamut) -> [f32; 3] {
    let linear_bt2020 = hlg_rgb.map(hdr_hlg_decode);
    let rolled = hdr_linear_to_sdr_rolloff(linear_bt2020);
    let linear_display = apply_3x3(rec2020_to_gamut(target_gamut), rolled);
    encode_sdr_clamped(linear_display)
}

/// Перевод одного пикселя `HDR10 PQ BT.2020` в SDR-превью (`Srgb` или `DisplayP3`) для экрана.
pub fn hdr_pq_to_sdr_preview(pq_rgb: [f32; 3], target_gamut: DisplayGamut) -> [f32; 3] {
    let linear_bt2020 = pq_rgb.map(hdr_pq_decode);
    let rolled = hdr_linear_to_sdr_rolloff(linear_bt2020);
    let linear_display = apply_3x3(rec2020_to_gamut(target_gamut), rolled);
    encode_sdr_clamped(linear_display)
}
