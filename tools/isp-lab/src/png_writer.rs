//! Запись PNG без внешних крейтов: RGBA8, без сжатия (блоки deflate «stored»). Нужна снимку без окна: файл
//! больше сжатого, зато формат читают все просмотрщики, а новых зависимостей нет.

use crc32fast_free::crc32;

/// Сигнатура PNG.
const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
/// Наибольший блок stored в deflate.
const MAX_STORED_BLOCK: usize = 65_535;
/// Байт на пиксель RGBA8.
const BYTES_PER_PIXEL: usize = 4;
/// Наибольший блок IDAT. Длина блока PNG — 31 бит, поэтому поток zlib большой картинки режется на несколько
/// IDAT подряд (формат это разрешает: просмотрщик склеивает их); 1 МиБ — обычный размер у кодеров.
const MAX_IDAT_CHUNK: usize = 1 << 20;

/// Картинка не годится для записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PngError {
    /// Размер пикселей не сходится с шириной и высотой.
    #[error("в картинке {have} байт, а {width}×{height} RGBA8 требует {need}")]
    SizeMismatch {
        /// Ширина.
        width: u32,
        /// Высота.
        height: u32,
        /// Сколько байт есть.
        have: usize,
        /// Сколько нужно.
        need: usize,
    },
}

/// Кодирует RGBA8 `width × height` (построчно, без полей) в байты PNG.
pub fn encode_rgba8(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, PngError> {
    let row_bytes = width as usize * BYTES_PER_PIXEL;
    let need = row_bytes * height as usize;
    if rgba.len() != need || width == 0 || height == 0 {
        return Err(PngError::SizeMismatch {
            width,
            height,
            have: rgba.len(),
            need,
        });
    }
    // Каждая строка начинается байтом фильтра 0 («без фильтра»).
    let mut scanlines = Vec::with_capacity(need + height as usize);
    for row in rgba.chunks_exact(row_bytes) {
        scanlines.push(0);
        scanlines.extend_from_slice(row);
    }
    let mut png = SIGNATURE.to_vec();
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    // Глубина 8 бит, цвет 6 (RGBA), сжатие 0, фильтр 0, без чересстрочности.
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_chunk(&mut png, *b"IHDR", &header);
    for idat in zlib_stored(&scanlines).chunks(MAX_IDAT_CHUNK) {
        push_chunk(&mut png, *b"IDAT", idat);
    }
    push_chunk(&mut png, *b"IEND", &[]);
    Ok(png)
}

/// Блок PNG: длина, тип, данные, CRC по типу и данным. Данные не длиннее [`MAX_IDAT_CHUNK`] (заголовок и
/// конец короче), поэтому длина помещается в 31 бит формата.
fn push_chunk(png: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    let length = u32::try_from(data.len()).unwrap_or(u32::MAX);
    png.extend_from_slice(&length.to_be_bytes());
    let mut checked = kind.to_vec();
    checked.extend_from_slice(data);
    png.extend_from_slice(&checked);
    png.extend_from_slice(&crc32(&checked).to_be_bytes());
}

/// Поток zlib из блоков stored.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    // Заголовок zlib: метод deflate, окно 32 КиБ, без словаря (0x78 0x01 — контрольная сумма заголовка верна).
    let mut out = vec![0x78, 0x01];
    let mut blocks = data.chunks(MAX_STORED_BLOCK).peekable();
    while let Some(block) = blocks.next() {
        let is_last = blocks.peek().is_none();
        out.push(u8::from(is_last));
        out.extend_from_slice(&(block.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn adler32(data: &[u8]) -> u32 {
    const MODULUS: u32 = 65_521;
    let (mut a, mut b) = (1_u32, 0_u32);
    for byte in data {
        a = (a + u32::from(*byte)) % MODULUS;
        b = (b + a) % MODULUS;
    }
    (b << 16) | a
}

/// CRC-32 (IEEE, как у PNG), побитно: восемь сдвигов на байт без таблицы — для снимка в несколько мегабайт
/// этого хватает, а кода меньше.
mod crc32fast_free {
    /// Многочлен IEEE в отражённой форме.
    const POLYNOMIAL: u32 = 0xEDB8_8320;

    pub fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for byte in data {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ POLYNOMIAL
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "в тестах падение и есть сообщение"
    )]

    use super::*;

    /// Независимый разбор: проверяет CRC каждого блока и достаёт пиксели из stored-блоков.
    pub(crate) fn decode_rgba8(png: &[u8]) -> (u32, u32, Vec<u8>) {
        assert_eq!(&png[..8], &SIGNATURE);
        let mut offset = 8;
        let (mut width, mut height) = (0, 0);
        let mut idat = Vec::new();
        while offset < png.len() {
            let length = u32::from_be_bytes(png[offset..offset + 4].try_into().unwrap()) as usize;
            let kind = &png[offset + 4..offset + 8];
            let data = &png[offset + 8..offset + 8 + length];
            let stored = u32::from_be_bytes(png[offset + 8 + length..offset + 12 + length].try_into().unwrap());
            assert_eq!(
                stored,
                crc32(&png[offset + 4..offset + 8 + length]),
                "CRC блока {kind:?}"
            );
            match kind {
                b"IHDR" => {
                    width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                    height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                    assert_eq!(&data[8..], &[8, 6, 0, 0, 0]);
                }
                b"IDAT" => idat.extend_from_slice(data),
                _ => {}
            }
            offset += 12 + length;
        }
        let mut inflated = Vec::new();
        let mut cursor = 2;
        loop {
            let last = idat[cursor] & 1 == 1;
            let length = u16::from_le_bytes([idat[cursor + 1], idat[cursor + 2]]) as usize;
            inflated.extend_from_slice(&idat[cursor + 5..cursor + 5 + length]);
            cursor += 5 + length;
            if last {
                break;
            }
        }
        assert_eq!(
            u32::from_be_bytes(idat[cursor..cursor + 4].try_into().unwrap()),
            adler32(&inflated)
        );
        let row = width as usize * 4;
        let pixels = inflated
            .chunks_exact(row + 1)
            .flat_map(|line| {
                assert_eq!(line[0], 0, "фильтр строки");
                line[1..].to_vec()
            })
            .collect();
        (width, height, pixels)
    }

    #[test]
    fn crc32_and_adler32_match_the_published_check_values() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn an_image_larger_than_one_stored_block_round_trips_pixel_for_pixel() {
        // 300×100 RGBA = 120 КБ: два блока stored.
        let (width, height) = (300_u32, 100_u32);
        let rgba: Vec<u8> = (0..width * height * 4).map(|index| (index * 31 % 251) as u8).collect();
        let png = encode_rgba8(width, height, &rgba).unwrap();
        let (decoded_width, decoded_height, decoded) = decode_rgba8(&png);
        assert_eq!((decoded_width, decoded_height), (width, height));
        assert_eq!(decoded, rgba);
    }

    #[test]
    fn an_image_larger_than_one_idat_chunk_is_split_and_still_round_trips() {
        // 600×500 RGBA ≈ 1,2 МБ: поток zlib длиннее одного IDAT (1 МиБ), блоков IDAT два.
        let (width, height) = (600_u32, 500_u32);
        let rgba: Vec<u8> = (0..width * height * 4).map(|index| (index * 7 % 253) as u8).collect();
        let png = encode_rgba8(width, height, &rgba).unwrap();
        let idat_chunks = png.windows(4).filter(|window| *window == b"IDAT").count();
        assert_eq!(idat_chunks, 2);
        let (_, _, decoded) = decode_rgba8(&png);
        assert_eq!(decoded, rgba);
    }

    #[test]
    fn a_wrong_pixel_count_is_an_error() {
        assert_eq!(
            encode_rgba8(2, 2, &[0; 15]),
            Err(PngError::SizeMismatch {
                width: 2,
                height: 2,
                have: 15,
                need: 16
            })
        );
    }
}
