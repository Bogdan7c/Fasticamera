//! Сверка снимка настольной сборки с эталоном экрана камеры (`test-assets/camera-screen/golden`).
//!
//! Эталоны хранятся уменьшенными в 6 раз усреднением блоков, 8 бит RGB (формат `camera_screen_golden`). Снимок
//! настольной сборки уменьшается тем же способом и сравнивается в ПОЛОСАХ ИНТЕРФЕЙСА: эталон рисует под
//! интерфейсом испытательную картинку, а у настольной сборки камеры нет и под интерфейсом чёрное (FR115). Это
//! честная разница подложки, а не допуск, поэтому полосы с подложкой не сравниваются вовсе.

use std::path::Path;

use gpu_vulkan::swapchain::ScreenImage;

/// Во сколько раз эталон меньше кадра (как у `camera_screen_golden`).
const DOWNSCALE: u32 = 6;
/// Допуск на канал — тот же, что у эталонных тестов экрана: 6/255.
const TOLERANCE: f32 = 6.0 / 255.0;

/// Полоса экрана по высоте в пикселях кадра `[верх, низ)` (кратно `DOWNSCALE`).
#[derive(Debug, Clone, Copy)]
pub struct Band {
    pub top_px: u32,
    pub bottom_px: u32,
}

/// Худшее расхождение снимка с эталоном `name` в полосах: (расхождение на канал 0..1, y и x блока).
pub fn worst_difference_in_bands(image: &ScreenImage, name: &str, bands: &[Band]) -> (f32, u32, u32) {
    let golden = read_golden(name);
    let width = image.width / DOWNSCALE;
    let mut worst = (0.0_f32, 0, 0);
    for band in bands {
        for block_y in band.top_px / DOWNSCALE..band.bottom_px / DOWNSCALE {
            for block_x in 0..width {
                let actual = block_average(image, block_x, block_y);
                let expected = golden[(block_y * width + block_x) as usize];
                for channel in 0..3 {
                    let difference = (actual[channel] - expected[channel]).abs();
                    if difference > worst.0 {
                        worst = (difference, block_y * DOWNSCALE, block_x * DOWNSCALE);
                    }
                }
            }
        }
    }
    worst
}

/// Допуск сверки с эталоном.
pub fn tolerance() -> f32 {
    TOLERANCE
}

fn block_average(image: &ScreenImage, block_x: u32, block_y: u32) -> [f32; 3] {
    let mut sum = [0.0_f32; 3];
    for y in block_y * DOWNSCALE..(block_y + 1) * DOWNSCALE {
        for x in block_x * DOWNSCALE..(block_x + 1) * DOWNSCALE {
            let offset = ((y * image.width + x) * 4) as usize;
            for (channel, total) in sum.iter_mut().enumerate() {
                *total += f32::from(image.rgba8[offset + channel]) / 255.0;
            }
        }
    }
    sum.map(|total| total / (DOWNSCALE * DOWNSCALE) as f32)
}

/// Пиксели эталона 180×402 RGB (0..1).
fn read_golden(name: &str) -> Vec<[f32; 3]> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-assets/camera-screen/golden")
        .join(format!("{name}.pam"));
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("эталон {}: {error}", path.display()));
    let header = "P7\nWIDTH 180\nHEIGHT 402\nDEPTH 3\nMAXVAL 255\nTUPLTYPE RGB\nENDHDR\n";
    let body = bytes
        .strip_prefix(header.as_bytes())
        .unwrap_or_else(|| panic!("эталон {name}: заголовок не 180×402 RGB8"));
    assert_eq!(body.len(), 180 * 402 * 3, "эталон {name}: размер тела");
    body.chunks_exact(3)
        .map(|chunk| [chunk[0], chunk[1], chunk[2]].map(|value| f32::from(value) / 255.0))
        .collect()
}
