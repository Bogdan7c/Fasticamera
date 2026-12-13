//! Проверка картинки выхода цепочки на «битые края»: чёрная кайма или «растянутые» края (выборка за краем обработанного
//! поля даёт одинаковые столбцы/строки на краю кадра). Сцена стенда (`BullseyeImporter`) несёт на всём поле шахматку
//! яркости с периодом около 4 пикселей, поэтому у здорового края соседние столбцы и строки различаются так же часто,
//! как в середине кадра.

use render_loop::vulkan_backend::ViewfinderReadback;

/// Ширина полосы у края, в которой считается изменение от пикселя к пикселю, пикселей.
const BAND: usize = 4;
/// Край считается здоровым, если изменение яркости в его полосе не меньше этой доли изменения в середине кадра.
const MIN_CHANGE_RATIO: f32 = 0.5;
/// Край считается чёрным, если его средняя яркость меньше этой доли средней яркости всего кадра.
const MIN_MEAN_RATIO: f32 = 0.5;

/// Имя края кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

fn luma(picture: &ViewfinderReadback, x: usize, y: usize) -> f32 {
    let pixel = picture.pixels[y * picture.width as usize + x];
    (pixel[0] + pixel[1] + pixel[2]) / 3.0
}

/// Среднее `|разность соседних столбцов|` по полосе столбцов `columns` (по всем строкам).
fn column_change(picture: &ViewfinderReadback, columns: std::ops::Range<usize>) -> f32 {
    let height = picture.height as usize;
    let mut sum = 0.0;
    let mut count = 0.0;
    for y in 0..height {
        for x in columns.clone() {
            sum += (luma(picture, x + 1, y) - luma(picture, x, y)).abs();
            count += 1.0;
        }
    }
    sum / count
}

/// Среднее `|разность соседних строк|` по полосе строк `rows` (по всем столбцам).
fn row_change(picture: &ViewfinderReadback, rows: std::ops::Range<usize>) -> f32 {
    let width = picture.width as usize;
    let mut sum = 0.0;
    let mut count = 0.0;
    for y in rows {
        for x in 0..width {
            sum += (luma(picture, x, y + 1) - luma(picture, x, y)).abs();
            count += 1.0;
        }
    }
    sum / count
}

/// Средняя яркость прямоугольника.
fn mean_luma(picture: &ViewfinderReadback, columns: std::ops::Range<usize>, rows: std::ops::Range<usize>) -> f32 {
    let mut sum = 0.0;
    let mut count = 0.0;
    for y in rows {
        for x in columns.clone() {
            sum += luma(picture, x, y);
            count += 1.0;
        }
    }
    sum / count
}

/// Края картинки, на которых есть чёрная кайма или растянутый край (пустой список — картинка здорова).
pub fn damaged_edges(picture: &ViewfinderReadback) -> Vec<Edge> {
    let (width, height) = (picture.width as usize, picture.height as usize);
    assert!(
        width > 4 * BAND && height > 4 * BAND,
        "картинка достаточно велика для полос"
    );
    let centre_columns = column_change(picture, width / 2..width / 2 + BAND);
    let centre_rows = row_change(picture, height / 2..height / 2 + BAND);
    let overall_mean = mean_luma(picture, 0..width, 0..height);
    let healthy = |change: f32, centre: f32, mean: f32| {
        change >= MIN_CHANGE_RATIO * centre && mean >= MIN_MEAN_RATIO * overall_mean
    };
    let mut damaged = Vec::new();
    let edges = [
        (
            Edge::Left,
            column_change(picture, 0..BAND),
            centre_columns,
            mean_luma(picture, 0..BAND, 0..height),
        ),
        (
            Edge::Right,
            column_change(picture, width - BAND - 1..width - 1),
            centre_columns,
            mean_luma(picture, width - BAND..width, 0..height),
        ),
        (
            Edge::Top,
            row_change(picture, 0..BAND),
            centre_rows,
            mean_luma(picture, 0..width, 0..BAND),
        ),
        (
            Edge::Bottom,
            row_change(picture, height - BAND - 1..height - 1),
            centre_rows,
            mean_luma(picture, 0..width, height - BAND..height),
        ),
    ];
    for (edge, change, centre, mean) in edges {
        if !healthy(change, centre, mean) {
            damaged.push(edge);
        }
    }
    damaged
}

/// Копия картинки, у которой `columns` левых столбцов заменены копией столбца за ними («растянутый» край): контроль,
/// что проверка [`damaged_edges`] такой дефект ловит.
pub fn with_stretched_left_edge(picture: &ViewfinderReadback, columns: usize) -> ViewfinderReadback {
    let mut stretched = picture.clone();
    let width = picture.width as usize;
    for y in 0..picture.height as usize {
        let source = picture.pixels[y * width + columns];
        for x in 0..columns {
            stretched.pixels[y * width + x] = source;
        }
    }
    stretched
}

/// Копия картинки с чёрной каймой в `rows` нижних строк: контроль на «чёрный край».
pub fn with_black_bottom_edge(picture: &ViewfinderReadback, rows: usize) -> ViewfinderReadback {
    let mut blackened = picture.clone();
    let (width, height) = (picture.width as usize, picture.height as usize);
    for y in height - rows..height {
        for x in 0..width {
            blackened.pixels[y * width + x] = [0.0, 0.0, 0.0, 1.0];
        }
    }
    blackened
}
