//! JPEG настольной сборки читается чужим декодером: те же цвета, размер, цветность и профиль sRGB.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в тестах падение — способ сообщить о провале"
)]

mod still_support;

use desktop_platform::run_journal::StubService;
use desktop_platform::still::jpeg::DesktopJpegCompressor;
use shell_contract::still_media::{EncodeError, JpegCompressor};
use still_support::{TestDir, assert_pixel, decode, journal};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
/// Четыре четверти картинки: красная, зелёная, синяя и серая. Порядок каналов и стороны не спутать.
const QUARTERS: [[u8; 3]; 4] = [[200, 30, 40], [30, 180, 60], [40, 50, 210], [128, 128, 128]];
/// Допуск декодированного цвета при качестве 95 в середине ровного поля.
const TOLERANCE: u8 = 6;

/// Картинка из четырёх четвертей; альфа нарочно не 255: JPEG её отбрасывает, а не смешивает с цветом.
fn quartered_rgba() -> Vec<u8> {
    let mut rgba = Vec::new();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let quarter = usize::from(x >= WIDTH / 2) + 2 * usize::from(y >= HEIGHT / 2);
            rgba.extend_from_slice(&QUARTERS[quarter]);
            rgba.push(17);
        }
    }
    rgba
}

#[test]
fn a_known_picture_survives_compression_with_colours_size_and_srgb_profile() {
    let dir = TestDir::new("jpeg");
    let journal = journal(&dir);
    let compressor = DesktopJpegCompressor::new(journal.clone());

    let jpeg = compressor.compress(&quartered_rgba(), WIDTH, HEIGHT, 95).unwrap();
    let picture = decode(&jpeg);

    assert_eq!((picture.width, picture.height), (WIDTH as usize, HEIGHT as usize));
    for (quarter, colour) in QUARTERS.iter().enumerate() {
        let x = WIDTH as usize / 4 + (quarter % 2) * WIDTH as usize / 2;
        let y = HEIGHT as usize / 4 + (quarter / 2) * HEIGHT as usize / 2;
        assert_pixel(&picture, x, y, *colour, TOLERANCE);
    }
    // Цветность 4:2:0, как у телефонного кодера: у яркости вдвое больше отсчётов по обеим сторонам.
    assert_eq!(picture.sampling, [(2, 2), (1, 1), (1, 1)]);

    let profile = picture.icc.expect("в файле есть ICC");
    assert_eq!(
        u32::from_be_bytes(profile[0..4].try_into().unwrap()) as usize,
        profile.len()
    );
    assert_eq!(&profile[12..24], b"mntrRGB XYZ ");
    assert_eq!(&profile[36..40], b"acsp");
    // Середина кривой: закодированная половина — около 0,214 линейного света, а не 0,5 (не линейный профиль).
    let curve = tag(&profile, *b"gTRC");
    let middle = u16::from_be_bytes([curve[12 + 512 * 2], curve[13 + 512 * 2]]);
    assert!((13_900..=14_200).contains(&middle), "{middle}");
    assert_eq!(journal.count(StubService::JpegCompressor), 1);
}

/// Данные тега профиля по таблице тегов.
fn tag(profile: &[u8], signature: [u8; 4]) -> &[u8] {
    let number = |at: usize| u32::from_be_bytes(profile[at..at + 4].try_into().unwrap()) as usize;
    let entry = (0..number(128))
        .map(|index| 132 + index * 12)
        .find(|entry| profile[*entry..*entry + 4] == signature)
        .expect("тег есть");
    &profile[number(entry + 4)..number(entry + 4) + number(entry + 8)]
}

#[test]
fn a_buffer_that_does_not_match_the_size_is_refused() {
    let dir = TestDir::new("jpeg-bad");
    let compressor = DesktopJpegCompressor::new(journal(&dir));

    let short = compressor.compress(&[0; 12], 2, 2, 95);
    let too_wide = compressor.compress(&vec![0; 70_000 * 4], 70_000, 1, 95);

    assert!(matches!(short, Err(EncodeError::InvalidInput(_))), "{short:?}");
    assert!(matches!(too_wide, Err(EncodeError::InvalidInput(_))), "{too_wide:?}");
}
