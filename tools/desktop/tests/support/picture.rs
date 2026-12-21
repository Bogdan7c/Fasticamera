//! Что видно в видоискателе: узнаваемая картинка синтетической сцены (цвет поля камеры и номер кадра).
//!
//! Живая сцена не успокаивается, поэтому снимки не сравниваются попиксельно: из каждого читается узор. Полоса с
//! номером на экране телефона стоит вертикально посередине видоискателя (сенсор повёрнут на 90°), старший бит сверху.

use std::time::{Duration, Instant};

use fasticamera_desktop::png_io::DecodedPng;
use raw_series::scene::synthetic::NumberStrip;

use super::{FIRST_FRAME_DEADLINE, InProcessApp, Region, pixel};

/// Видоискатель 4:3 на экране 1080×2412: строки снимка.
pub const VIEWFINDER: (u32, u32) = (460, 1890);
/// Середина полосы с номером по ширине экрана.
const STRIP_COLUMN: u32 = 540;
/// Точка поля: в стороне от полосы и от кнопок.
const FIELD_POINT: (u32, u32) = (150, 900);
/// Светлее этого по всем каналам — белая клетка; темнее [`DARK_BELOW`] по всем — чёрная.
const LIT_ABOVE: u8 = 232;
const DARK_BELOW: u8 = 40;
/// Стык белой и чёрной клеток размыт увеличением картинки и не разрывает полосу: столько строк не белых и не чёрных
/// подряд допустимо (клетка на экране — около ста строк).
const SEAM_ROWS: u32 = 45;
/// Короче этого на экране полосы нет: восемь клеток при 1× занимают около 800 строк.
const STRIP_MIN_ROWS: u32 = 500;
/// Насколько преобладающий канал поля выше остальных.
const DOMINANCE: u8 = 40;

/// Цвет поля кадра: по нему видно, какая камера (или какая сцена) на экране.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Red,
    Green,
    Blue,
    /// Ничего из перечисленного (чёрный экран, серая картинка).
    Other,
}

/// Прочитанный узор.
#[derive(Clone, Copy, Debug)]
pub struct Picture {
    pub field: Field,
    /// Младшие восемь бит номера кадра сцены; `None` — полосы на экране нет.
    pub number: Option<u8>,
    /// Длина полосы в строках экрана: растёт вместе с зумом.
    pub strip_rows: u32,
}

/// Цвет пикселя по преобладающему каналу.
pub fn field_of([red, green, blue, _]: [u8; 4]) -> Field {
    let above = |one: u8, other: u8| one > other.saturating_add(DOMINANCE);
    if above(red, green) && above(red, blue) {
        Field::Red
    } else if above(green, red) && above(green, blue) {
        Field::Green
    } else if above(blue, red) && above(blue, green) {
        Field::Blue
    } else {
        Field::Other
    }
}

/// Клетка в этом пикселе: `Some(true)` — белая, `Some(false)` — чёрная.
fn cell_at(image: &DecodedPng, y: u32) -> Option<bool> {
    let [red, green, blue, _] = pixel(image, STRIP_COLUMN, y);
    let channels = [red, green, blue];
    if channels.iter().all(|&channel| channel > LIT_ABOVE) {
        Some(true)
    } else if channels.iter().all(|&channel| channel < DARK_BELOW) {
        Some(false)
    } else {
        None
    }
}

/// Самый длинный отрезок столбца из белых и чёрных клеток (стыки терпим).
fn strip_of(image: &DecodedPng) -> (u32, u32) {
    let mut best = (0, 0);
    let mut start = None;
    let mut last = 0;
    for y in VIEWFINDER.0..VIEWFINDER.1 {
        if cell_at(image, y).is_none() {
            continue;
        }
        let begun = match start {
            Some(begun) if y - last <= SEAM_ROWS => begun,
            _ => y,
        };
        start = Some(begun);
        last = y;
        if y + 1 - begun > best.1 - best.0 {
            best = (begun, y + 1);
        }
    }
    best
}

/// Читает узор со снимка.
pub fn read_picture(image: &DecodedPng) -> Picture {
    let field = field_of(pixel(image, FIELD_POINT.0, FIELD_POINT.1));
    let (top, bottom) = strip_of(image);
    let strip_rows = bottom - top;
    let number = (strip_rows >= STRIP_MIN_ROWS).then(|| {
        (0..NumberStrip::BITS).fold(0_u8, |number, bit| {
            let middle = top + strip_rows * (2 * bit + 1) / (2 * NumberStrip::BITS);
            (number << 1) | u8::from(cell_at(image, middle) == Some(true))
        })
    });
    Picture {
        field,
        number,
        strip_rows,
    }
}

/// Сколько пикселей области преобладающего цвета `field` (для двух картинок на экране разом).
pub fn count_field(image: &DecodedPng, region: Region, field: Field) -> usize {
    (region.y0..region.y1)
        .flat_map(|y| (region.x0..region.x1).map(move |x| (x, y)))
        .filter(|&(x, y)| field_of(pixel(image, x, y)) == field)
        .count()
}

/// Снимает экран, пока `accept` не примет узор; не дождались — провал с тем, что видно.
pub fn wait_picture(app: &InProcessApp, what: &str, accept: impl Fn(&Picture) -> bool) -> Picture {
    let started = Instant::now();
    loop {
        let image = app.snapshot("picture.png");
        let picture = read_picture(&image);
        if accept(&picture) {
            return picture;
        }
        assert!(
            started.elapsed() < FIRST_FRAME_DEADLINE,
            "на экране так и не появилось: {what}; видно {picture:?}; пометки {}",
            app.command("notices")
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Картинка камеры `field` идёт: два снимка с разными номерами кадра подряд.
pub fn wait_moving(app: &InProcessApp, what: &str, field: Field) -> Picture {
    let first = wait_picture(app, what, |picture| picture.field == field && picture.number.is_some());
    wait_picture(app, what, |picture| {
        picture.field == field && picture.number.is_some() && picture.number != first.number
    })
}
