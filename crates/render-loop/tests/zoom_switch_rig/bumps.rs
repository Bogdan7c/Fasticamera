//! Решётка пятен стенда и оценка центра тяжести пятна в файле (сессия `11a`, пакет `P1d`).

use render_loop::vulkan_backend::ViewfinderReadback;

use super::SensorBump;

/// Сетка 4×4 пятен: шаг 70 px по сенсору, `sigma` 4 px. Зум `2×` по центру видит из них 9, со смещённым центром — другие;
/// пятна лежат вдали от краёв окна у всех проверяемых зумов.
pub const BUMP_GRID: &[SensorBump] = &[
    SensorBump {
        x: 180.0,
        y: 150.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 250.0,
        y: 150.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 320.0,
        y: 150.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 390.0,
        y: 150.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 180.0,
        y: 190.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 250.0,
        y: 190.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 320.0,
        y: 190.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 390.0,
        y: 190.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 180.0,
        y: 230.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 250.0,
        y: 230.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 320.0,
        y: 230.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 390.0,
        y: 230.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 180.0,
        y: 270.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 250.0,
        y: 270.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 320.0,
        y: 270.0,
        sigma: 4.0,
    },
    SensorBump {
        x: 390.0,
        y: 270.0,
        sigma: 4.0,
    },
];

/// Центр тяжести яркого пятна картинки у точки `near` (пиксели файла, координаты границ: центр пикселя — `+0.5`):
/// вес пикселя — его яркость над фоном (медианой картинки) в квадрате `±CENTROID_HALF` вокруг текущей оценки; окно
/// переставляется на найденный центр ещё два раза, чтобы край окна не резал пятно несимметрично. Пятно гладкое и
/// симметричное, поэтому размытие (широкий план) центр не смещает, а округление решётки выборки не мешает.
pub fn centroid_near(image: &ViewfinderReadback, near: (f64, f64)) -> (f64, f64) {
    centroid_near_of(image, near, Channel::Luma)
}

/// Половина стороны окна центра тяжести, пиксели файла: пятно сигма `4` px сенсора занимает на зуме `≤ 2.1×` не более
/// `3.5 · 4 · 1.6 ≈ 22.4` px файла.
const CENTROID_HALF: f64 = 24.0;

/// Что считать яркостью пикселя при поиске центра тяжести.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// Среднее трёх каналов.
    Luma,
    Red,
    Green,
    Blue,
}

/// То же, что [`centroid_near`], но по выбранному каналу (разделяет сдвиг каналов R, G, B друг относительно друга).
pub fn centroid_near_of(image: &ViewfinderReadback, near: (f64, f64), channel: Channel) -> (f64, f64) {
    let (width, height) = (image.width as usize, image.height as usize);
    let luma: Vec<f64> = image
        .pixels
        .iter()
        .map(|pixel| match channel {
            Channel::Luma => f64::from(pixel[0] + pixel[1] + pixel[2]) / 3.0,
            Channel::Red => f64::from(pixel[0]),
            Channel::Green => f64::from(pixel[1]),
            Channel::Blue => f64::from(pixel[2]),
        })
        .collect();
    let mut sorted = luma.clone();
    sorted.sort_by(f64::total_cmp);
    let background = sorted[sorted.len() / 2];
    let mut estimate = near;
    for _ in 0..3 {
        let (mut sum, mut sum_x, mut sum_y) = (0.0, 0.0, 0.0);
        for y in 0..height {
            for x in 0..width {
                let (cx, cy) = (x as f64 + 0.5, y as f64 + 0.5);
                if (cx - estimate.0).abs() > CENTROID_HALF || (cy - estimate.1).abs() > CENTROID_HALF {
                    continue;
                }
                let weight = (luma[y * width + x] - background).max(0.0);
                sum += weight;
                sum_x += weight * cx;
                sum_y += weight * cy;
            }
        }
        assert!(sum > 0.0, "у точки {estimate:?} в файле нет пятна");
        estimate = (sum_x / sum, sum_y / sum);
    }
    estimate
}
