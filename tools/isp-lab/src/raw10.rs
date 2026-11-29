//! Код RAW10 одного пикселя из байт кадра серии — для строки «значение под курсором».
//!
//! Это разбор формата, а не обработка: упаковка Android `RAW10` — четыре пикселя в пяти байтах. Байты 0–3 —
//! старшие 8 бит пикселей 0–3, байт 4 — младшие 2 бита: пиксель `i` в битах `2i…2i+1`.

/// Пикселей в группе упаковки.
const PIXELS_PER_GROUP: u32 = 4;
/// Байт в группе упаковки.
const BYTES_PER_GROUP: usize = 5;

/// Код RAW10 пикселя `(x, y)` буфера; `None` — пиксель вне буфера.
pub fn raw10_code(bytes: &[u8], row_stride_bytes: u32, width: u32, x: u32, y: u32) -> Option<u16> {
    if x >= width {
        return None;
    }
    let group = (x / PIXELS_PER_GROUP) as usize;
    let lane = (x % PIXELS_PER_GROUP) as usize;
    let group_start = y as usize * row_stride_bytes as usize + group * BYTES_PER_GROUP;
    let high = *bytes.get(group_start + lane)?;
    let low_bits = *bytes.get(group_start + PIXELS_PER_GROUP as usize)?;
    let low = (low_bits >> (2 * lane)) & 0b11;
    Some((u16::from(high) << 2) | u16::from(low))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Упаковывает строку кодов в RAW10 (для теста: обратная операция, написанная независимо).
    fn pack(codes: &[u16]) -> Vec<u8> {
        codes
            .chunks(4)
            .flat_map(|group| {
                let mut bytes: Vec<u8> = group.iter().map(|code| (code >> 2) as u8).collect();
                let low = group
                    .iter()
                    .enumerate()
                    .fold(0_u8, |acc, (lane, code)| acc | (((code & 0b11) as u8) << (2 * lane)));
                bytes.push(low);
                bytes
            })
            .collect()
    }

    #[test]
    fn every_lane_of_a_packed_row_reads_back_its_code() {
        let codes = [0_u16, 1, 2, 3, 1023, 512, 64, 777];
        let row = pack(&codes);
        let stride = row.len() as u32 + 3;
        let mut frame = row.clone();
        frame.extend_from_slice(&[0, 0, 0]);
        frame.extend(pack(&[5, 6, 7, 8, 9, 10, 11, 12]));
        for (x, code) in codes.iter().enumerate() {
            assert_eq!(raw10_code(&frame, stride, 8, x as u32, 0), Some(*code), "x = {x}");
        }
        assert_eq!(raw10_code(&frame, stride, 8, 6, 1), Some(11));
        assert_eq!(raw10_code(&frame, stride, 8, 8, 0), None);
        assert_eq!(raw10_code(&frame, stride, 8, 0, 2), None);
    }
}
