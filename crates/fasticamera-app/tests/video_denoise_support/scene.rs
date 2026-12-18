//! Сцена сквозного теста шумодава: на одном кадре сразу три «героя» (все из сцен стенда сводок `denoise_stage_rig`) и
//! подложенный сбой.
//!
//! * движущийся предмет (маленький текстурный квадрат, едет вправо): нормальное движение, которое НЕ должно выглядеть
//!   как провал истории;
//! * слабая заплатка, сдвигающаяся на долю пикселя за кадр: скрытое подмешивание («пластик»);
//! * сбой: на кадре `JUMP_AT_FRAME` вся сцена внезапно сдвигается на `JUMP_PX` пикселей (гироскоп стенда неподвижен,
//!   поэтому предсказание о сдвиге не знает).
//!
//! Кадр — чистая функция номера кадра и метки сенсора (зерно шума): сцену можно перестроить в тесте и сравнить.

use crate::denoise_scenes::{
    FLAT_LEVEL, PATCH_AMPLITUDE, PATCH_PERIOD_PX, PATCH_SHIFT_PX_PER_FRAME, noisy_frame, texture,
};
use crate::zoom_switch_rig::GeneratedFrame;

/// Кадр (счёт с `1`), на котором сцена резко сдвигается.
pub const JUMP_AT_FRAME: i64 = 60;
/// Величина сдвига сцены, пиксели сенсора.
pub const JUMP_PX: f64 = 48.0;

/// Предмет: сторона, шаг за кадр, начальное положение (пиксели сенсора, сцена до сдвига). Площадь ~2 % кадра: малая доля
/// отвергнутых ячеек — ожидаемое движение, не провал.
pub const MOVER_SIDE: f64 = 64.0;
pub const MOVER_STEP_PX: f64 = 2.5;
pub const MOVER_X0: f64 = 20.0;
pub const MOVER_Y0: f64 = 250.0;

/// Заплатка `[x0, y0, x1, y1)` на сцене до сдвига: вдали от пути предмета.
pub const PATCH_RECT: [f64; 4] = [330.0, 40.0, 450.0, 160.0];

/// Сдвиг сцены на кадре `number`: до сбоя ноль, с `JUMP_AT_FRAME` — `JUMP_PX` вправо.
pub fn scene_shift_px(number: i64) -> f64 {
    if number >= JUMP_AT_FRAME { JUMP_PX } else { 0.0 }
}

/// Прямоугольник предмета на кадре `number` в координатах сцены (без сдвига сбоя).
pub fn mover_rect(number: i64) -> [f64; 4] {
    let x0 = MOVER_X0 + MOVER_STEP_PX * (number - 1) as f64;
    [x0, MOVER_Y0, x0 + MOVER_SIDE, MOVER_Y0 + MOVER_SIDE]
}

/// Прямоугольник на кадре `number` на сенсоре: сцена вместе со сдвигом сбоя.
pub fn on_sensor(number: i64, rect: [f64; 4]) -> [f64; 4] {
    let shift = scene_shift_px(number);
    [rect[0] + shift, rect[1], rect[2] + shift, rect[3]]
}

/// Яркость сцены в точке `(x, y)` координат сцены кадра `number`.
fn scene_level(x: f64, y: f64, number: i64) -> f64 {
    let [mx0, my0, mx1, my1] = mover_rect(number);
    let [px0, py0, px1, py1] = PATCH_RECT;
    if (mx0..mx1).contains(&x) && (my0..my1).contains(&y) {
        // Текстура предмета привязана к его углу: предмет едет жёстко, вместе со своей текстурой, но она не похожа на
        // текстуру фона (края предмета видны совмещению как разрыв).
        texture((x - mx0) * 0.5 + 300.0, (y - my0) * 0.6 + 90.0)
    } else if (px0..px1).contains(&x) && (py0..py1).contains(&y) {
        // Слабоконтрастные полосы, едущие на долю пикселя за кадр поверх ровного фона заплатки.
        let shift = PATCH_SHIFT_PX_PER_FRAME * (number - 1) as f64;
        FLAT_LEVEL + PATCH_AMPLITUDE * (2.0 * std::f64::consts::PI * (x - shift) / PATCH_PERIOD_PX).sin()
    } else {
        texture(x, y)
    }
}

/// Кадр Байера сцены: яркость в координатах сцены (со сдвигом сбоя) и шум по модели таблицы устройства.
pub fn product_scene(frame: &GeneratedFrame) -> Vec<u16> {
    let shift = scene_shift_px(frame.number);
    noisy_frame(frame, |x, y| scene_level(x - shift, y, frame.number))
}

/// Кадр (счёт с `1`), с которого сцена быстрой панорамы начинает ехать, и шаг за кадр (пиксели сенсора).
pub const PAN_STARTS_AFTER_FRAME: i64 = 40;
/// Шаг панорамы больше, чем подгонка по картинке достаёт от опоры прошлого кадра. Замер `sim-04` на стенде с осевшей
/// видеокартой: при 8 px шумодав ведёт ровную панораму по картинке почти сто кадров без сброса; при 24 px серия рвётся
/// на 12 находок; при 48 px видеокарта сбрасывает память с первого кадра панорамы, одной серией.
pub const PAN_STEP_PX: f64 = 48.0;

/// Быстрая панорама, которой гироскоп стенда не видит (он неподвижен): вся текстура едет вправо на `PAN_STEP_PX` за кадр с кадра
/// `PAN_STARTS_AFTER_FRAME`. Подгонка по картинке не достаёт сдвиг, и решатель на видеокарте сбрасывает память — настоящие
/// сбросы, на которых сверяется журнал со старыми счётчиками.
pub fn fast_pan_scene(frame: &GeneratedFrame) -> Vec<u16> {
    let shift = (frame.number - PAN_STARTS_AFTER_FRAME).max(0) as f64 * PAN_STEP_PX;
    noisy_frame(frame, |x, y| texture(x - shift, y))
}
