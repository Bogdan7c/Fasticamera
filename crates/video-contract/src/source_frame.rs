//! Кадр, который видеоцепочка берёт у камеры, и его соотношение с кадром файла (QuickTake из `PHOTO`).
//!
//! Файл видео всегда `16:9`. Режим `VIDEO` показывает ровно этот кадр, и цепочка выдаёт его же. QuickTake из `PHOTO`
//! стартует с превью фото (`4:3` или `1:1`, оно уже на экране): решение владельца — не прыгать зумом, а на экране
//! показать окно `16:9` внутри кадра фото (всё остальное затемнено), и записать в файл ровно то, что внутри окна.
//!
//! Здесь живёт ОДНА формула окна. Ею пользуются и экран (рисует маску), и render (из какого куска кадра кодер
//! читает файл), и тесты сверяют их с ней же: маска и файл не могут разойтись.
//!
//! Все величины — доли короткой стороны кадра фото. Кадр фото и кадр файла вытянуты вдоль одной оси (оси сенсора),
//! поэтому окно всегда занимает всю длинную сторону и центрируется по короткой: на портретном экране это полосы
//! слева и справа, на альбомном — сверху и снизу.

/// Длинная сторона кадра файла в условных единицах (`16:9`).
const FILE_FRAME_LONG_UNITS: u32 = 16;
/// Короткая сторона кадра файла в условных единицах (`16:9`).
const FILE_FRAME_SHORT_UNITS: u32 = 9;

/// Форма кадра фото, УЖЕ ЧЕМ кадр файла (шире бывает только сам `16:9`: там окна нет, см. [`VideoSourceFrame`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhotoFrameShape {
    /// `4:3` — родной кадр фото.
    FourByThree,
    /// `1:1` — квадрат.
    Square,
}

impl PhotoFrameShape {
    /// Длинная и короткая сторона кадра фото в условных единицах.
    pub const fn long_to_short(self) -> (u32, u32) {
        match self {
            Self::FourByThree => (4, 3),
            Self::Square => (1, 1),
        }
    }
}

/// Какой кадр камеры выдаёт видеоцепочка относительно кадра файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoSourceFrame {
    /// Цепочка выдаёт ровно кадр файла (режим `VIDEO`, QuickTake из `PHOTO` в `16:9`): окна внутри кадра нет.
    MatchesFile,
    /// Цепочка выдаёт кадр фото формы `shape`; файл берёт из него центральное окно `16:9` (QuickTake из `PHOTO`).
    PhotoFrame(PhotoFrameShape),
}

impl VideoSourceFrame {
    /// Окно файла внутри кадра цепочки по короткой оси; `None` — окно совпадает со всем кадром (подрезки нет).
    pub fn file_window(self) -> Option<ShortAxisWindow> {
        match self {
            Self::MatchesFile => None,
            Self::PhotoFrame(shape) => Some(file_window_in_photo_frame(shape)),
        }
    }
}

/// Часть короткой стороны кадра, которую занимает окно: начало и длина, доли `0..=1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShortAxisWindow {
    /// Где окно начинается по короткой оси, доля короткой стороны кадра.
    pub start: f32,
    /// Длина окна по короткой оси, доля короткой стороны кадра.
    pub length: f32,
}

impl ShortAxisWindow {
    /// Где окно заканчивается по короткой оси.
    pub fn end(self) -> f32 {
        self.start + self.length
    }
}

/// Окно `16:9` файла внутри кадра фото формы `shape`: вся длинная сторона и центр по короткой.
///
/// `4:3` даёт длину `0.75` (полосы по `0.125` с каждой стороны), `1:1` — `0.5625` (по `0.21875`).
pub fn file_window_in_photo_frame(shape: PhotoFrameShape) -> ShortAxisWindow {
    let (photo_long, photo_short) = shape.long_to_short();
    // Доля короткой стороны фото, на которую хватает файла: (long/short фото) / (long/short файла), через целые.
    let length = (photo_long * FILE_FRAME_SHORT_UNITS) as f32 / (photo_short * FILE_FRAME_LONG_UNITS) as f32;
    ShortAxisWindow {
        start: (1.0 - length) / 2.0,
        length,
    }
}

/// Размер выхода видеоцепочки для файла `file_width × file_height` и источника `source_frame`.
///
/// Для окна внутри кадра фото цепочка выдаёт кадр фото шириной файла, чтобы пиксели окна совпадали с пикселями
/// файла один к одному (файл `3840×2160` из `4:3` — цепочка `3840×2880`). Высота округляется вверх до чётной:
/// ячейки `2×2` мозаики не делятся нечётным размером. `None` — размер нулевой, либо окно внутри кадра фото
/// запрошено для неальбомного файла (окна по короткой оси в нём не построить).
pub fn chain_extent_for_source_frame(
    file_width: u32,
    file_height: u32,
    source_frame: VideoSourceFrame,
) -> Option<(u32, u32)> {
    if file_width == 0 || file_height == 0 {
        return None;
    }
    match source_frame {
        VideoSourceFrame::MatchesFile => Some((file_width, file_height)),
        VideoSourceFrame::PhotoFrame(_) if file_height > file_width => None,
        VideoSourceFrame::PhotoFrame(shape) => {
            let (photo_long, photo_short) = shape.long_to_short();
            let height = (u64::from(file_width) * u64::from(photo_short)).div_ceil(u64::from(photo_long));
            let even_height = height.next_multiple_of(2);
            Some((file_width, u32::try_from(even_height).ok()?))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
    }

    #[test]
    fn four_by_three_photo_leaves_three_quarters_for_the_file_centered() {
        let window = file_window_in_photo_frame(PhotoFrameShape::FourByThree);
        assert_close(window.length, 0.75);
        assert_close(window.start, 0.125);
        assert_close(window.end(), 0.875);
    }

    #[test]
    fn square_photo_leaves_nine_sixteenths_for_the_file_centered() {
        let window = file_window_in_photo_frame(PhotoFrameShape::Square);
        assert_close(window.length, 0.5625);
        assert_close(window.start, 0.21875);
        assert_close(window.end(), 0.78125);
    }

    #[test]
    fn matching_frame_has_no_window() {
        assert_eq!(VideoSourceFrame::MatchesFile.file_window(), None);
        assert_eq!(
            VideoSourceFrame::PhotoFrame(PhotoFrameShape::FourByThree).file_window(),
            Some(file_window_in_photo_frame(PhotoFrameShape::FourByThree))
        );
    }

    #[test]
    fn chain_extent_keeps_file_pixels_one_to_one_and_stays_even() {
        let photo = |shape| VideoSourceFrame::PhotoFrame(shape);
        assert_eq!(
            chain_extent_for_source_frame(3840, 2160, photo(PhotoFrameShape::FourByThree)),
            Some((3840, 2880))
        );
        assert_eq!(
            chain_extent_for_source_frame(1920, 1080, photo(PhotoFrameShape::Square)),
            Some((1920, 1920))
        );
        assert_eq!(
            chain_extent_for_source_frame(3840, 2160, VideoSourceFrame::MatchesFile),
            Some((3840, 2160))
        );
        // Нечётная получившаяся высота округляется вверх до чётной (2x2-ячейки мозаики).
        assert_eq!(
            chain_extent_for_source_frame(1918, 1078, photo(PhotoFrameShape::FourByThree)),
            Some((1918, 1440))
        );
    }

    #[test]
    fn the_window_of_the_chain_extent_is_the_file_extent() {
        // Свёртка: окно по короткой оси от высоты цепочки — ровно высота файла (то, что кодер читает 1:1).
        let (_, chain_height) =
            chain_extent_for_source_frame(3840, 2160, VideoSourceFrame::PhotoFrame(PhotoFrameShape::FourByThree))
                .expect("альбомный файл");
        let window = file_window_in_photo_frame(PhotoFrameShape::FourByThree);
        assert_close(window.length * chain_height as f32, 2160.0);
    }

    #[test]
    fn non_landscape_or_empty_file_has_no_chain_extent() {
        assert_eq!(
            chain_extent_for_source_frame(0, 2160, VideoSourceFrame::MatchesFile),
            None
        );
        assert_eq!(
            chain_extent_for_source_frame(2160, 3840, VideoSourceFrame::MatchesFile),
            Some((2160, 3840)),
            "без окна размер файла не ограничен"
        );
        assert_eq!(
            chain_extent_for_source_frame(2160, 3840, VideoSourceFrame::PhotoFrame(PhotoFrameShape::Square)),
            None
        );
    }
}
