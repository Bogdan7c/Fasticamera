//! Полный ответ камеры и полное описание камеры в виде «капли» (сцена, E97).
//!
//! # Зачем
//! Наш разбор ответа камеры читает список нужных полей, остальное выбрасывает. Для сцены нужен ВЕСЬ
//! ответ: на OnePlus 11 это ~277 полей и ~170 КБ на кадр, из них 99 % — внутренние данные производителя.
//! Порт на ПК должен получить их теми же байтами, поэтому раскладка записи фиксирована здесь, а не
//! в платформенном коде: платформа (`camera-android`) только перекладывает записи платформы в каплю,
//! рекордер — только пишет её в файл, а читают каплю инструменты на ПК.
//!
//! # Раскладка капли (версия 1, все числа little-endian)
//! ```text
//! заголовок: 4 байта "FCMD" | u8 версия = 1 | 3 байта 0 | u32 число записей
//! запись:    u32 tag | u8 type | u32 count | count × размер(type) байт
//! type:      0 byte (1 байт), 1 int32 (4), 2 float (4), 3 int64 (8), 4 double (8), 5 rational (8: два i32)
//! ```
//! Значения записей лежат байтами «как отдала платформа» (LE; rational — числитель и знаменатель `i32`).
//! Коды типов совпадают с `ACAMERA_TYPE_*` из NDK, поэтому платформенный код копирует тип без перевода.
//!
//! # Чьё что
//! * [`BlobWriter`] — построитель: платформа добавляет записи по одной, `finish` дописывает их число;
//! * [`RawMetadataBlob`] — разборщик: проверяет границы и отдаёт записи итератором, любая порча — ошибка
//!   [`BlobError`] с местом (смещением), а не молча урезанные данные;
//! * [`FullCaptureResult`] — ручка полного ответа одного кадра: сама капля строится НЕ на потоке камеры,
//!   а на потоке записи (владелец ручки держит копию платформенных метаданных);
//! * [`CameraDescriptionSource`] — полное описание камеры (характеристики) по требованию, той же раскладкой.

use std::sync::Arc;

use crate::ids::CameraId;

/// Четыре байта в начале капли: «Fasticamera Camera MetaData».
pub const BLOB_MAGIC: [u8; 4] = *b"FCMD";

/// Версия раскладки капли. Меняется только вместе с форматом сцены.
pub const BLOB_VERSION: u8 = 1;

/// Размер заголовка капли в байтах: магия (4) + версия (1) + резерв (3) + число записей (4).
pub const BLOB_HEADER_BYTES: usize = 12;

/// Размер заголовка одной записи в байтах: tag (4) + type (1) + count (4).
pub const ENTRY_HEADER_BYTES: usize = 9;

/// Где в заголовке лежит число записей (его нельзя знать заранее: пишется при `finish`).
const ENTRY_COUNT_OFFSET: usize = 8;

/// Тип значений записи. Коды совпадают с `ACAMERA_TYPE_*` NDK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryType {
    Byte,
    Int32,
    Float,
    Int64,
    Double,
    Rational,
}

impl EntryType {
    /// Код типа в капле.
    pub const fn code(self) -> u8 {
        match self {
            Self::Byte => 0,
            Self::Int32 => 1,
            Self::Float => 2,
            Self::Int64 => 3,
            Self::Double => 4,
            Self::Rational => 5,
        }
    }

    /// Тип по коду; `None` — код неизвестен этой версии раскладки.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Byte),
            1 => Some(Self::Int32),
            2 => Some(Self::Float),
            3 => Some(Self::Int64),
            4 => Some(Self::Double),
            5 => Some(Self::Rational),
            _ => None,
        }
    }

    /// Размер одного значения в байтах.
    pub const fn element_bytes(self) -> usize {
        match self {
            Self::Byte => 1,
            Self::Int32 | Self::Float => 4,
            Self::Int64 | Self::Double | Self::Rational => 8,
        }
    }
}

/// Почему запись не легла в каплю (ошибка стороны, которая строит каплю).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BlobBuildError {
    /// Число байт значений не равно `count × размер(type)`: запись была бы нечитаемой.
    #[error("запись tag {tag:#x}: {actual_bytes} байт значений, ожидалось {expected_bytes} ({count} × тип {kind:?})")]
    PayloadSizeMismatch {
        tag: u32,
        kind: EntryType,
        count: u32,
        expected_bytes: usize,
        actual_bytes: usize,
    },
    /// Записей больше, чем помещается в `u32` заголовка.
    #[error("в капле больше записей, чем помещается в заголовок (u32)")]
    TooManyEntries,
}

/// Построитель капли поверх чужого буфера (дописывает в конец, начало буфера не трогает).
///
/// Заголовок пишется сразу с нулём записей; настоящее число ставит [`Self::finish`]. Пока `finish` не
/// вызван, в буфере лежит капля с неверным числом записей — поэтому построитель нельзя бросать
/// на полпути: при ошибке владелец буфера обрезает его до прежней длины ([`Self::start_offset`]).
#[derive(Debug)]
pub struct BlobWriter<'buffer> {
    out: &'buffer mut Vec<u8>,
    /// С какого смещения буфера начинается эта капля (до неё в буфере могло что-то лежать).
    start_offset: usize,
    entries: u32,
}

impl<'buffer> BlobWriter<'buffer> {
    /// Начинает каплю: пишет заголовок с нулём записей.
    pub fn begin(out: &'buffer mut Vec<u8>) -> Self {
        let start_offset = out.len();
        out.extend_from_slice(&BLOB_MAGIC);
        out.push(BLOB_VERSION);
        out.extend_from_slice(&[0, 0, 0]);
        out.extend_from_slice(&0_u32.to_le_bytes());
        Self {
            out,
            start_offset,
            entries: 0,
        }
    }

    /// Смещение в буфере, с которого начата капля (чтобы откатить буфер при отказе).
    pub fn start_offset(&self) -> usize {
        self.start_offset
    }

    /// Добавляет запись. `payload` — значения как отдала платформа (LE), ровно `count × размер(kind)` байт.
    /// При ошибке запись не пишется (буфер не меняется).
    pub fn push_entry(&mut self, tag: u32, kind: EntryType, count: u32, payload: &[u8]) -> Result<(), BlobBuildError> {
        let expected_bytes = usize::try_from(count)
            .ok()
            .and_then(|count| count.checked_mul(kind.element_bytes()))
            .unwrap_or(usize::MAX);
        if payload.len() != expected_bytes {
            return Err(BlobBuildError::PayloadSizeMismatch {
                tag,
                kind,
                count,
                expected_bytes,
                actual_bytes: payload.len(),
            });
        }
        let next_entries = self.entries.checked_add(1).ok_or(BlobBuildError::TooManyEntries)?;
        self.out.extend_from_slice(&tag.to_le_bytes());
        self.out.push(kind.code());
        self.out.extend_from_slice(&count.to_le_bytes());
        self.out.extend_from_slice(payload);
        self.entries = next_entries;
        Ok(())
    }

    /// Сколько записей уже добавлено.
    pub fn entry_count(&self) -> u32 {
        self.entries
    }

    /// Завершает каплю: пишет настоящее число записей. Возвращает, сколько байт заняла капля.
    pub fn finish(self) -> usize {
        let count_at = self.start_offset + ENTRY_COUNT_OFFSET;
        // Заголовок записан в `begin` и буфер только растёт, так что диапазон всегда внутри.
        if let Some(slot) = self.out.get_mut(count_at..count_at + 4) {
            slot.copy_from_slice(&self.entries.to_le_bytes());
        }
        self.out.len() - self.start_offset
    }
}

/// Одна запись капли: заимствует байты капли, ничего не копирует.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobEntry<'blob> {
    pub tag: u32,
    pub kind: EntryType,
    /// Число значений (не байт).
    pub count: u32,
    /// Значения как отдала платформа: `count × размер(kind)` байт, LE.
    pub payload: &'blob [u8],
}

impl BlobEntry<'_> {
    /// Значения `int32`; `None`, если тип записи другой.
    pub fn int32_values(&self) -> Option<impl Iterator<Item = i32> + '_> {
        (self.kind == EntryType::Int32).then(|| {
            self.payload
                .chunks_exact(4)
                .map(|chunk| i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        })
    }

    /// Значения `float`; `None`, если тип записи другой.
    pub fn float_values(&self) -> Option<impl Iterator<Item = f32> + '_> {
        (self.kind == EntryType::Float).then(|| {
            self.payload
                .chunks_exact(4)
                .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        })
    }
}

/// Почему капля не читается. Везде, где это возможно, названо смещение в байтах от начала капли.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BlobError {
    #[error("капля короче заголовка: {available} байт из {BLOB_HEADER_BYTES}")]
    HeaderTruncated { available: usize },
    #[error("в начале капли не \"FCMD\": {found:02x?}")]
    BadMagic { found: [u8; 4] },
    #[error("версия раскладки {found} не поддерживается (эта сборка знает {BLOB_VERSION})")]
    UnsupportedVersion { found: u8 },
    #[error("резервные байты заголовка не нулевые: {found:02x?}")]
    ReservedNotZero { found: [u8; 3] },
    #[error(
        "запись {entry_index}: заголовок записи обрывается на смещении {offset} (нужно {needed} байт, есть {available})"
    )]
    EntryHeaderTruncated {
        entry_index: u32,
        offset: usize,
        needed: usize,
        available: usize,
    },
    #[error("запись {entry_index} (tag {tag:#x}): неизвестный тип {code} на смещении {offset}")]
    UnknownType {
        entry_index: u32,
        tag: u32,
        code: u8,
        offset: usize,
    },
    #[error(
        "запись {entry_index} (tag {tag:#x}): значения обрываются, смещение {offset}, нужно {needed} байт, есть {available}"
    )]
    PayloadTruncated {
        entry_index: u32,
        tag: u32,
        offset: usize,
        needed: usize,
        available: usize,
    },
    #[error("запись {entry_index} (tag {tag:#x}): размер значений не помещается в память ({count} значений)")]
    PayloadSizeOverflow { entry_index: u32, tag: u32, count: u32 },
    #[error("после {declared} записей, объявленных в заголовке, остались лишние байты со смещения {offset}")]
    TrailingBytes { declared: u32, offset: usize },
}

/// Разобранная (проверенная только по заголовку) капля. Записи проверяются по мере итерации.
#[derive(Debug, Clone, Copy)]
pub struct RawMetadataBlob<'blob> {
    bytes: &'blob [u8],
    declared_entries: u32,
}

impl<'blob> RawMetadataBlob<'blob> {
    /// Проверяет заголовок капли. Записи читаются через [`Self::entries`].
    pub fn parse(bytes: &'blob [u8]) -> Result<Self, BlobError> {
        let Some(header) = bytes.get(..BLOB_HEADER_BYTES) else {
            return Err(BlobError::HeaderTruncated { available: bytes.len() });
        };
        let found_magic = [header[0], header[1], header[2], header[3]];
        if found_magic != BLOB_MAGIC {
            return Err(BlobError::BadMagic { found: found_magic });
        }
        if header[4] != BLOB_VERSION {
            return Err(BlobError::UnsupportedVersion { found: header[4] });
        }
        let reserved = [header[5], header[6], header[7]];
        if reserved != [0, 0, 0] {
            return Err(BlobError::ReservedNotZero { found: reserved });
        }
        let declared_entries = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
        Ok(Self {
            bytes,
            declared_entries,
        })
    }

    /// Сколько записей объявлено в заголовке.
    pub fn declared_entries(&self) -> u32 {
        self.declared_entries
    }

    /// Итератор записей. После последней записи проверяет, что лишних байт нет.
    pub fn entries(&self) -> BlobEntries<'blob> {
        BlobEntries {
            bytes: self.bytes,
            offset: BLOB_HEADER_BYTES,
            next_index: 0,
            declared_entries: self.declared_entries,
            finished: false,
        }
    }

    /// Находит запись по tag (первую; tag в капле уникальны, если их не дублировала платформа).
    pub fn find(&self, tag: u32) -> Result<Option<BlobEntry<'blob>>, BlobError> {
        for entry in self.entries() {
            let entry = entry?;
            if entry.tag == tag {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }
}

/// Итератор записей капли. После первой ошибки заканчивается.
#[derive(Debug, Clone)]
pub struct BlobEntries<'blob> {
    bytes: &'blob [u8],
    offset: usize,
    next_index: u32,
    declared_entries: u32,
    finished: bool,
}

impl<'blob> BlobEntries<'blob> {
    fn read_entry(&mut self) -> Result<BlobEntry<'blob>, BlobError> {
        let entry_index = self.next_index;
        let available = self.bytes.len().saturating_sub(self.offset);
        let Some(header) = self.bytes.get(self.offset..self.offset + ENTRY_HEADER_BYTES) else {
            return Err(BlobError::EntryHeaderTruncated {
                entry_index,
                offset: self.offset,
                needed: ENTRY_HEADER_BYTES,
                available,
            });
        };
        let tag = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let code = header[4];
        let count = u32::from_le_bytes([header[5], header[6], header[7], header[8]]);
        let Some(kind) = EntryType::from_code(code) else {
            return Err(BlobError::UnknownType {
                entry_index,
                tag,
                code,
                offset: self.offset + 4,
            });
        };
        let payload_bytes = usize::try_from(count)
            .ok()
            .and_then(|count| count.checked_mul(kind.element_bytes()))
            .ok_or(BlobError::PayloadSizeOverflow {
                entry_index,
                tag,
                count,
            })?;
        let payload_offset = self.offset + ENTRY_HEADER_BYTES;
        let Some(payload) = self
            .bytes
            .get(payload_offset..payload_offset.saturating_add(payload_bytes))
        else {
            return Err(BlobError::PayloadTruncated {
                entry_index,
                tag,
                offset: payload_offset,
                needed: payload_bytes,
                available: self.bytes.len().saturating_sub(payload_offset),
            });
        };
        self.offset = payload_offset + payload_bytes;
        self.next_index += 1;
        Ok(BlobEntry {
            tag,
            kind,
            count,
            payload,
        })
    }
}

impl<'blob> Iterator for BlobEntries<'blob> {
    type Item = Result<BlobEntry<'blob>, BlobError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        if self.next_index >= self.declared_entries {
            self.finished = true;
            // Конец объявленных записей: лишние байты за ними — тоже порча (капля обрезана или склеена).
            return (self.offset != self.bytes.len()).then_some(Err(BlobError::TrailingBytes {
                declared: self.declared_entries,
                offset: self.offset,
            }));
        }
        let entry = self.read_entry();
        if entry.is_err() {
            self.finished = true;
        }
        Some(entry)
    }
}

/// Полный ответ камеры на один кадр: владеющая ручка, которая умеет дописать каплю на ЧУЖОМ потоке.
///
/// Зачем ручка, а не готовые байты. Копия метаданных у платформы дешёвая (одна операция на потоке
/// камеры), а обход ~277 полей и запись ~170 КБ — дорогие (p95 до 2,7 мс, пики 13 мс): их делает поток
/// рекордера. Поток кадров только спаривает ручку с кадром и несёт её, не заглядывая внутрь.
pub trait FullCaptureResult: Send + Sync {
    /// Дописывает в конец `out` полную каплю ответа (раскладка — в документации модуля).
    ///
    /// Всегда оставляет в `out` читаемую каплю: если платформа не отдала какое-то поле, запись
    /// пропускается, а отказ считает сама реализация (в своей диагностике); сбой обхода целиком даёт
    /// каплю с нулём записей, а не мусор.
    fn write_blob(&self, out: &mut Vec<u8>);
}

/// Общая ручка полного ответа: её держат поток кадров, аренда кадра и рекордер.
pub type FullCaptureResultHandle = Arc<dyn FullCaptureResult>;

/// Почему полное описание камеры не получено.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DescriptionError {
    /// Такой камеры нет среди известных платформе.
    #[error("камера {camera} неизвестна платформе")]
    UnknownCamera { camera: CameraId },
    /// Платформа не отдала характеристики (ошибка менеджера камер, камера занята и т. п.).
    #[error("характеристики камеры {camera} недоступны: {reason}")]
    Unavailable { camera: CameraId, reason: String },
}

/// Источник полного описания камеры (`CameraCharacteristics` целиком) по требованию.
///
/// Описание — разовое на сцену (~190 КБ): его запрашивает владелец сцены, а не поток кадров.
pub trait CameraDescriptionSource: Send + Sync {
    /// Каплю описания камеры `camera` (раскладка — в документации модуля).
    fn full_description(&self, camera: &CameraId) -> Result<Vec<u8>, DescriptionError>;
}

#[cfg(test)]
#[path = "raw_metadata_tests.rs"]
mod tests;
