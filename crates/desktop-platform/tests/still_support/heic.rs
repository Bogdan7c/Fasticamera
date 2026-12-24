//! Чтение HEIC в тестах: чужой декодер `heif-dec` из libheif (он же переносит в PNG Exif и ICC и применяет
//! поворот) и асимметричная картинка, по которой видно и ориентацию, и цвет.

use std::path::Path;
use std::process::Command;

/// Сторона картинки до поворота.
pub const WIDTH: u32 = 64;
pub const HEIGHT: u32 = 48;

/// Цвета четвертей исходной картинки: лево-верх, право-верх, лево-низ, право-низ.
const QUADRANTS: [[u8; 3]; 4] = [[200, 30, 40], [30, 180, 60], [40, 60, 210], [128, 128, 128]];

/// RGBA8 построчно: четыре разноцветные четверти.
pub fn quadrant_rgba() -> Vec<u8> {
    let mut rgba = Vec::new();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let [r, g, b] = source_pixel(x, y);
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    rgba
}

fn source_pixel(x: u32, y: u32) -> [u8; 3] {
    QUADRANTS[usize::from(x >= WIDTH / 2) + 2 * usize::from(y >= HEIGHT / 2)]
}

pub struct Heic {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    pub icc: Option<Vec<u8>>,
    pub exif: Option<Vec<u8>>,
    /// Вывод `heif-info`: свойства контейнера (поворот, цвет).
    pub info: String,
}

pub fn read_heic(path: &Path) -> Heic {
    let decoded = path.with_extension("decoded.png");
    let status = Command::new("heif-dec").arg(path).arg(&decoded).output().unwrap();
    assert!(status.status.success(), "heif-dec: {status:?}");
    let info = Command::new("heif-info").arg(path).output().unwrap();
    let file = std::io::BufReader::new(std::fs::File::open(&decoded).unwrap());
    let mut reader = png::Decoder::new(file).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!(frame.color_type, png::ColorType::Rgb);
    pixels.truncate(frame.buffer_size());
    let metadata = reader.info();
    let heic = Heic {
        width: frame.width,
        height: frame.height,
        rgb: pixels,
        icc: metadata.icc_profile.as_deref().map(<[u8]>::to_vec),
        exif: metadata.exif_metadata.as_deref().map(<[u8]>::to_vec),
        info: String::from_utf8(info.stdout).unwrap(),
    };
    std::fs::remove_file(decoded).unwrap();
    heic
}

/// Декодированная картинка — исходная, повёрнутая на 90° по часовой стрелке, с потерями не больше кодерных:
/// средняя ошибка канала не выше 3 ступеней из 255, в серединах четвертей — не выше 6. Неверная матрица цвета,
/// диапазон или направление поворота дают десятки ступеней.
pub fn assert_quadrants_rotated_clockwise(heic: &Heic) {
    assert_eq!((heic.width, heic.height), (HEIGHT, WIDTH), "стороны поменялись местами");
    let decoded = |x: u32, y: u32| {
        let at = usize::try_from((y * heic.width + x) * 3).unwrap();
        [heic.rgb[at], heic.rgb[at + 1], heic.rgb[at + 2]]
    };
    // Точка (x, y) повёрнутой картинки пришла из (y, HEIGHT - 1 - x) исходной.
    let expected = |x: u32, y: u32| source_pixel(y, HEIGHT - 1 - x);
    let mut error_sum = 0_u64;
    for y in 0..heic.height {
        for x in 0..heic.width {
            for (actual, wanted) in decoded(x, y).into_iter().zip(expected(x, y)) {
                error_sum += u64::from(actual.abs_diff(wanted));
            }
        }
    }
    let mean = error_sum / u64::from(heic.width * heic.height * 3);
    assert!(mean <= 3, "средняя ошибка канала {mean}");
    for (x, y) in [(12, 16), (36, 16), (12, 48), (36, 48)] {
        let (actual, wanted) = (decoded(x, y), expected(x, y));
        assert!(
            actual.into_iter().zip(wanted).all(|(a, w)| a.abs_diff(w) <= 6),
            "точка ({x}, {y}): {actual:?}, ждали {wanted:?}"
        );
    }
}
