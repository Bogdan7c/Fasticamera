//! Эталон готового кадра: то, что обязан выдать шейдер перевода, посчитанное на процессоре другим путём.
//!
//! Путь намеренно другой, чем в шейдере: сначала каждый пиксель переводится в Y′, Cb, Cr по учебным формулам
//! (BT.709-6 п. 3 и BT.2020-2 таблица 4: `Cb = (B′ − Y′) / 1.8556`, `Cr = (R′ − Y′) / 1.5748` и так далее), и только
//! потом цвет прореживается вдвое с положением отсчёта «left». Коды — ограниченный диапазон, округление к ближайшему.

use ash::vk;
use shell_contract::ready_frame::{ReadyFrameMatrix, ReadyFramePixels};

/// Пиксели картинки кодера (строки плотно, 4 байта на пиксель) в `[r, g, b]` от 0 до 1. `None` — формат не из тех,
/// что бывают у цели кодера.
pub fn rgb_of_picture(bytes: &[u8], format: vk::Format) -> Option<Vec<[f32; 3]>> {
    let words = bytes
        .chunks_exact(4)
        .map(|pixel| [pixel[0], pixel[1], pixel[2], pixel[3]]);
    let eight = |value: u8| f32::from(value) / 255.0;
    let ten = |word: u32, shift: u32| ((word >> shift) & 0x3ff) as f32 / 1023.0;
    match format {
        vk::Format::R8G8B8A8_UNORM => Some(words.map(|[r, g, b, _]| [eight(r), eight(g), eight(b)]).collect()),
        vk::Format::B8G8R8A8_UNORM => Some(words.map(|[b, g, r, _]| [eight(r), eight(g), eight(b)]).collect()),
        vk::Format::A2B10G10R10_UNORM_PACK32 => Some(
            words
                .map(u32::from_le_bytes)
                .map(|word| [ten(word, 0), ten(word, 10), ten(word, 20)])
                .collect(),
        ),
        _ => None,
    }
}

/// Коды готового кадра в порядке байтов кадра: вся яркость, затем пары Cb, Cr. Стороны чётные.
pub fn reference_codes(rgb: &[[f32; 3]], width: usize, pixels: ReadyFramePixels, matrix: ReadyFrameMatrix) -> Vec<u16> {
    let (kr, kb, blue_divisor, red_divisor) = match matrix {
        ReadyFrameMatrix::Bt709 => (0.2126_f32, 0.0722_f32, 1.8556_f32, 1.5748_f32),
        ReadyFrameMatrix::Bt2020NonConstant => (0.2627, 0.0593, 1.8814, 1.4746),
    };
    let step = match pixels {
        ReadyFramePixels::Nv12 => 1.0,
        ReadyFramePixels::P010 => 4.0,
    };
    let analog: Vec<[f32; 3]> = rgb
        .iter()
        .map(|&[r, g, b]| {
            let luma = kr * r + (1.0 - kr - kb) * g + kb * b;
            [luma, (b - luma) / blue_divisor, (r - luma) / red_divisor]
        })
        .collect();
    let code = |value: f32| (value * step).round() as u16;
    let mut codes: Vec<u16> = analog.iter().map(|&[luma, _, _]| code(219.0 * luma + 16.0)).collect();
    let height = rgb.len() / width;
    for row in 0..height / 2 {
        for column in 0..width / 2 {
            let centre = column * 2;
            for component in [1, 2] {
                let at = |x: usize, y: usize| analog[y * width + x][component];
                // По горизонтали веса 1-2-1 вокруг чётного пикселя (у левого края он повторяется), по вертикали —
                // две строки поровну.
                let line = |y: usize| (at(centre.saturating_sub(1), y) + 2.0 * at(centre, y) + at(centre + 1, y)) / 4.0;
                let value = (line(row * 2) + line(row * 2 + 1)) / 2.0;
                codes.push(code(224.0 * value + 128.0));
            }
        }
    }
    codes
}

/// Коды из байтов готового кадра. `None` — у P010 заняты младшие шесть бит (значение обязано стоять в старших десяти).
pub fn frame_codes(bytes: &[u8], pixels: ReadyFramePixels) -> Option<Vec<u16>> {
    match pixels {
        ReadyFramePixels::Nv12 => Some(bytes.iter().map(|&byte| u16::from(byte)).collect()),
        ReadyFramePixels::P010 => bytes
            .chunks_exact(2)
            .map(|pair| {
                let word = u16::from_le_bytes([pair[0], pair[1]]);
                (word.trailing_zeros() >= 6).then_some(word >> 6)
            })
            .collect(),
    }
}

/// Наибольшее расхождение кодов (`None` — разная длина).
pub fn largest_code_difference(actual: &[u16], expected: &[u16]) -> Option<u16> {
    (actual.len() == expected.len()).then(|| {
        actual
            .iter()
            .zip(expected)
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0)
    })
}
