//! Перевод картинки swapchain в RGBA8 для снимка экрана: каждый формат политики даёт те же числа, что ушли на
//! экран, а чужой формат — отказ, а не мусор.

use ash::vk;

use super::{ScreenCaptureError, to_rgba8};

/// Слово 10:10:10:2 из каналов (порядок полей в слове — как у формата).
fn packed(low: u32, middle: u32, high: u32, alpha: u32) -> [u8; 4] {
    (low | (middle << 10) | (high << 20) | (alpha << 30)).to_le_bytes()
}

#[test]
fn eight_bit_formats_keep_values_and_swap_only_blue_and_red() {
    let raw = [10_u8, 20, 30, 255, 200, 100, 50, 0];
    assert_eq!(to_rgba8(vk::Format::R8G8B8A8_UNORM, &raw).unwrap(), raw.to_vec());
    assert_eq!(
        to_rgba8(vk::Format::B8G8R8A8_UNORM, &raw).unwrap(),
        vec![30, 20, 10, 255, 50, 100, 200, 0],
        "BGRA: синий и красный меняются местами, зелёный и альфа на месте"
    );
}

#[test]
fn ten_bit_formats_round_channels_to_nearest_eight_bit_value() {
    // R = 1023 (полный), G = 512 (середина → 128), B = 0, альфа 3 → 255.
    let abgr = packed(1023, 512, 0, 3);
    assert_eq!(
        to_rgba8(vk::Format::A2B10G10R10_UNORM_PACK32, &abgr).unwrap(),
        vec![255, 128, 0, 255]
    );
    // В A2R10G10B10 красный — в старших битах: те же поля дают R = 0, B = 255.
    assert_eq!(
        to_rgba8(vk::Format::A2R10G10B10_UNORM_PACK32, &abgr).unwrap(),
        vec![0, 128, 255, 255]
    );
    // Альфа 1 и 2 — равные доли шкалы, а не обрезка.
    let alphas: Vec<u8> = [0_u32, 1, 2, 3]
        .iter()
        .flat_map(|&alpha| to_rgba8(vk::Format::A2B10G10R10_UNORM_PACK32, &packed(0, 0, 0, alpha)).unwrap())
        .skip(3)
        .step_by(4)
        .collect();
    assert_eq!(alphas, vec![0, 85, 170, 255]);
}

#[test]
fn ten_bit_rounding_matches_exact_scale_for_every_value() {
    // Каждое 10-битное значение c попадает в ближайшее к c·255/1023: ошибка округления ≤ 0,5 ступени.
    for channel in 0_u32..1024 {
        let rgba = to_rgba8(vk::Format::A2B10G10R10_UNORM_PACK32, &packed(channel, 0, 0, 0)).unwrap();
        let exact = f64::from(channel) * 255.0 / 1023.0;
        assert!(
            (f64::from(rgba[0]) - exact).abs() <= 0.5,
            "канал {channel}: {} против точного {exact}",
            rgba[0]
        );
    }
}

#[test]
fn unknown_format_is_refused_instead_of_guessed() {
    let refused = to_rgba8(vk::Format::R16G16B16A16_SFLOAT, &[0_u8; 8]).unwrap_err();
    assert_eq!(
        refused,
        ScreenCaptureError::UnsupportedFormat {
            format: vk::Format::R16G16B16A16_SFLOAT
        }
    );
}
