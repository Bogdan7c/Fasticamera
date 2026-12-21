//! Профиль ICC sRGB для JPEG настольной сборки: телефонный кодер кладёт такой в каждый файл.
//!
//! Собирается из чисел стандарта (IEC 61966-2-1), а не лежит двоичным файлом: ни чужих лицензий, ни
//! непрозрачных байт в репозитории. Версия ICC 2.1, матрица и кривая (ICC.1:2001-04).

/// Основные цвета sRGB, приведённые к белой точке D50 (как требует пространство связи ICC), в XYZ.
const RED_XYZ_D50: [f64; 3] = [0.436_07, 0.222_49, 0.013_92];
const GREEN_XYZ_D50: [f64; 3] = [0.385_15, 0.716_87, 0.097_10];
const BLUE_XYZ_D50: [f64; 3] = [0.143_07, 0.060_61, 0.714_10];
/// Белая точка D50 пространства связи.
const WHITE_D50: [f64; 3] = [0.964_2, 1.0, 0.824_91];
/// Точек в таблице кривой: столько же у распространённых профилей sRGB версии 2.
const CURVE_POINTS: u16 = 1024;
const HEADER_LENGTH: usize = 128;
/// Запись таблицы тегов: сигнатура, смещение, длина.
const TAG_ENTRY_LENGTH: usize = 12;
const DESCRIPTION: &str = "sRGB";
const COPYRIGHT: &str = "CC0";

/// Байты профиля.
pub(super) fn srgb_icc_profile() -> Vec<u8> {
    let curve = tone_curve_tag();
    let tags: [([u8; 4], Vec<u8>); 9] = [
        (*b"desc", description_tag()),
        (*b"cprt", text_tag()),
        (*b"wtpt", xyz_tag(WHITE_D50)),
        (*b"rXYZ", xyz_tag(RED_XYZ_D50)),
        (*b"gXYZ", xyz_tag(GREEN_XYZ_D50)),
        (*b"bXYZ", xyz_tag(BLUE_XYZ_D50)),
        (*b"rTRC", curve.clone()),
        (*b"gTRC", curve.clone()),
        (*b"bTRC", curve),
    ];

    let data_start = HEADER_LENGTH + 4 + tags.len() * TAG_ENTRY_LENGTH;
    let mut table = Vec::new();
    let mut blocks = Vec::new();
    for (signature, block) in &tags {
        table.extend_from_slice(signature);
        push_u32(&mut table, data_start + blocks.len());
        push_u32(&mut table, block.len());
        blocks.extend_from_slice(block);
        // Каждый тег начинается на границе 4 байт.
        blocks.resize(blocks.len().next_multiple_of(4), 0);
    }

    let mut profile = header(data_start + blocks.len());
    push_u32(&mut profile, tags.len());
    profile.extend(table);
    profile.extend(blocks);
    profile
}

/// Заголовок 128 байт: экранный профиль RGB → XYZ. Дата и прочие необязательные поля нулевые.
fn header(profile_length: usize) -> Vec<u8> {
    let mut header = Vec::with_capacity(profile_length);
    push_u32(&mut header, profile_length);
    header.resize(8, 0);
    header.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]); // версия 2.1
    header.extend_from_slice(b"mntrRGB XYZ ");
    header.resize(36, 0);
    header.extend_from_slice(b"acsp");
    header.resize(68, 0);
    for component in WHITE_D50 {
        push_fixed(&mut header, component);
    }
    header.resize(HEADER_LENGTH, 0);
    header
}

/// `textDescriptionType`: ASCII, затем пустые Unicode и Macintosh-части (4+4 и 2+1+67 байт).
fn description_tag() -> Vec<u8> {
    let mut tag = b"desc\0\0\0\0".to_vec();
    push_u32(&mut tag, DESCRIPTION.len() + 1);
    tag.extend_from_slice(DESCRIPTION.as_bytes());
    tag.push(0);
    tag.resize(tag.len() + 4 + 4 + 2 + 1 + 67, 0);
    tag
}

fn text_tag() -> Vec<u8> {
    let mut tag = b"text\0\0\0\0".to_vec();
    tag.extend_from_slice(COPYRIGHT.as_bytes());
    tag.push(0);
    tag
}

fn xyz_tag(components: [f64; 3]) -> Vec<u8> {
    let mut tag = b"XYZ \0\0\0\0".to_vec();
    for component in components {
        push_fixed(&mut tag, component);
    }
    tag
}

/// `curveType`: таблица «закодированное значение → линейный свет».
fn tone_curve_tag() -> Vec<u8> {
    let mut tag = b"curv\0\0\0\0".to_vec();
    push_u32(&mut tag, usize::from(CURVE_POINTS));
    for point in 0..CURVE_POINTS {
        let encoded = f64::from(point) / f64::from(CURVE_POINTS - 1);
        // Значение в 0..=1, поэтому округление помещается в u16.
        let linear = (srgb_to_linear(encoded) * f64::from(u16::MAX)).round() as u16;
        tag.extend_from_slice(&linear.to_be_bytes());
    }
    tag
}

/// Передаточная функция sRGB (IEC 61966-2-1).
fn srgb_to_linear(encoded: f64) -> f64 {
    if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

/// Все длины профиля — килобайты, в `u32` помещаются заведомо.
fn push_u32(output: &mut Vec<u8>, value: usize) {
    output.extend_from_slice(&(value as u32).to_be_bytes());
}

/// `s15Fixed16Number`: 16 бит целой части и 16 дробной.
fn push_fixed(output: &mut Vec<u8>, value: f64) {
    output.extend_from_slice(&((value * 65_536.0).round() as i32).to_be_bytes());
}
