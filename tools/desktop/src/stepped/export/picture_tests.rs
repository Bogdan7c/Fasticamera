//! 16 бит из картинки кодера: все коды восстанавливаются, каналы не перепутаны.

use super::*;

/// Пиксели RGB по 16 бит из байтов PNG.
fn pixels(rgb: &[u8]) -> Vec<[u16; 3]> {
    rgb.as_chunks::<6>()
        .0
        .iter()
        .map(|pixel| [0, 2, 4].map(|at| u16::from_be_bytes([pixel[at], pixel[at + 1]])))
        .collect()
}

#[test]
fn every_ten_bit_code_survives_and_the_ends_reach_the_ends() {
    let words: Vec<u8> = (0..=1023_u32)
        .flat_map(|code| (code | ((1023 - code) << 10) | (512 << 20) | (3 << 30)).to_le_bytes())
        .collect();
    let wide = pixels(&to_rgb16_be(SumPixelFormat::A2B10G10R10, &words).unwrap());
    let narrow = |value: u16| (u32::from(value) * 1023 + 32767) / 65535;
    for (code, [r, g, b]) in (0..=1023_u32).zip(&wide) {
        assert_eq!((narrow(*r), narrow(*g), narrow(*b)), (code, 1023 - code, 512));
    }
    assert_eq!((wide[0][0], wide[1023][0]), (0, 65535));
    // Тот же набор слов в формате с обратным порядком каналов меняет местами красный и синий.
    let swapped = pixels(&to_rgb16_be(SumPixelFormat::A2R10G10B10, &words).unwrap());
    assert_eq!(swapped[7], [wide[7][2], wide[7][1], wide[7][0]]);
}

#[test]
fn eight_bit_codes_are_scaled_by_257_in_the_right_channel_order() {
    let bytes: Vec<u8> = (0..=255_u8).flat_map(|code| [code, 255 - code, 7, 9]).collect();
    let rgba = pixels(&to_rgb16_be(SumPixelFormat::Rgba8, &bytes).unwrap());
    for (code, [r, g, b]) in (0..=255_u16).zip(&rgba) {
        assert_eq!((*r / 257, *g / 257, *b / 257), (code, 255 - code, 7));
        assert_eq!((*r % 257, *g % 257, *b % 257), (0, 0, 0));
    }
    let bgra = pixels(&to_rgb16_be(SumPixelFormat::Bgra8, &bytes).unwrap());
    assert_eq!(bgra[3], [rgba[3][2], rgba[3][1], rgba[3][0]]);
    assert_eq!(
        to_rgb16_be(SumPixelFormat::Rgba8, &bytes[..7]),
        None,
        "неполный пиксель"
    );
    assert_eq!(to_rgb16_be(SumPixelFormat::Other(1), &bytes), None);
}

#[test]
fn colour_follows_the_recording_profile_and_the_screen_space() {
    let of = |profile, screen| FrameColor::of(profile, screen).map(|color| (color.primaries, color.cicp()));
    let sdr = VideoColorProfile::Sdr8Rec709;
    assert_eq!(of(sdr, Some("display_p3")), Some(("display_p3", Some([12, 13, 0, 1]))));
    assert_eq!(of(sdr, Some("srgb")), Some(("bt709", Some([1, 13, 0, 1]))));
    assert_eq!(of(sdr, None), None);
    assert_eq!(of(sdr, Some("новое")), None);
    assert_eq!(
        of(VideoColorProfile::Hdr10Hlg, None),
        Some(("bt2020", Some([9, 18, 0, 1])))
    );
    assert_eq!(
        of(VideoColorProfile::Hdr10Pq, None),
        Some(("bt2020", Some([9, 16, 0, 1])))
    );
    assert_eq!(of(VideoColorProfile::LogAcescct, None), Some(("aces_ap1", None)));
}
