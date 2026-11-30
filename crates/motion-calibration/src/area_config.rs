//! Подгонка сетки плиток и числа уровней пирамиды под размер анализируемого окна.
//!
//! Умолчания модуля движения рассчитаны на кадр 12 Мп. Вырезка 512×512 (штативные серии) с такой
//! сеткой не помещается: плитка на самом грубом уровне должна быть не меньше нескольких пикселей.
//! Замер на вырезке уменьшает пирамиду и сетку ровно настолько, чтобы плитка поместилась;
//! полный кадр остаётся с настройками модуля без изменений.

use camera_motion::ImageAlignConfig;

/// Плитка на самом грубом уровне не меньше этого (пикселей уровня). Модуль движения требует 4;
/// запас в один пиксель страхует от округлений деления размеров по уровням.
const MIN_COARSE_TILE_SIDE: u32 = 5;
/// Меньше трёх уровней пирамида не ловит заметного сдвига.
const MIN_LEVELS: u32 = 3;

/// Подгоняет настройки под окно `width × height` пикселей буфера; `None` — окно слишком мало даже
/// для самой простой сетки.
pub fn fit_image_config(config: &ImageAlignConfig, width: u32, height: u32) -> Option<ImageAlignConfig> {
    if config.levels == 0 || config.tile_columns == 0 || config.tile_rows == 0 {
        return None;
    }
    let mut fitted = *config;
    let (base_width, base_height) = (width / 2, height / 2);
    loop {
        let coarse_width = base_width >> (fitted.levels - 1);
        let coarse_height = base_height >> (fitted.levels - 1);
        let tile_is_big_enough = coarse_width / fitted.tile_columns >= MIN_COARSE_TILE_SIDE
            && coarse_height / fitted.tile_rows >= MIN_COARSE_TILE_SIDE;
        if tile_is_big_enough {
            fitted.finest_level = fitted.finest_level.min(fitted.levels - 1);
            return Some(fitted);
        }
        if fitted.levels > MIN_LEVELS {
            fitted.levels -= 1;
        } else if fitted.tile_columns > 1 || fitted.tile_rows > 1 {
            if fitted.tile_columns >= fitted.tile_rows {
                fitted.tile_columns -= 1;
            } else {
                fitted.tile_rows -= 1;
            }
        } else {
            return None;
        }
    }
}

#[cfg(test)]
#[path = "area_config_tests.rs"]
mod area_config_tests;
