//! Полный ответ камеры и описание камеры «каплей» (сцена, E97): нейтральная часть.
//!
//! # Что здесь, а что на Android
//! Здесь — всё, что можно проверить на ПК: переключатель копии ([`FullResultCopySwitch`]), счётчики цены
//! ([`FullResultDiagnostics`]), узкий трейт «перечисли все записи метаданных» ([`RawMetadataReader`]) и
//! сама сборка капли по нему ([`write_full_blob`]). На Android (`android/full_result_copy.rs`) — только
//! привязка к NDK: копия `ACameraMetadata_copy`, владелец копии и чтение записей `getAllTags`/`getConstEntry`.
//!
//! # Цена и где она платится
//! На потоке колбэка камеры делается ОДНА операция — копия метаданных (замеряется). Обход ~277 полей и запись
//! ~170 КБ идут потом в `FullCaptureResult::write_blob` на потоке рекордера. Пока переключатель выключен
//! (обычная работа камеры), на потоке колбэка нет ничего, кроме одного атомарного чтения флага.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::raw_metadata::{BlobWriter, EntryType};
use serde::Serialize;

/// Копировать ли полный ответ каждого кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullResultCopyMode {
    /// Не копировать (обычная работа камеры, ноль лишних операций).
    Off,
    /// Копировать на потоке колбэка (только на время записи сцены).
    On,
}

/// Общий переключатель копии полного ответа. Владелец — приложение: оно включает его только на время сцены.
///
/// Клон делит одно состояние: бэкенд и колбэки читают тот же флаг, который меняет приложение.
#[derive(Debug, Clone, Default)]
pub struct FullResultCopySwitch {
    enabled: Arc<AtomicBool>,
}

impl FullResultCopySwitch {
    /// Новый переключатель в положении «выключено».
    pub fn new() -> Self {
        Self::default()
    }

    /// Ставит режим. Вступает в силу для следующих результатов; уже снятые копии живут до своего конца.
    pub fn set_mode(&self, mode: FullResultCopyMode) {
        self.enabled.store(mode == FullResultCopyMode::On, Ordering::Release);
    }

    /// Действующий режим.
    pub fn mode(&self) -> FullResultCopyMode {
        if self.enabled.load(Ordering::Acquire) {
            FullResultCopyMode::On
        } else {
            FullResultCopyMode::Off
        }
    }
}

/// Живые счётчики цены полного ответа. Пишут поток колбэка (копия) и поток рекордера (капля), без замков.
#[derive(Debug, Default)]
pub struct FullResultDiagnostics {
    copies: AtomicU64,
    copy_failures: AtomicU64,
    copy_nanos_total: AtomicU64,
    copy_nanos_max: AtomicU64,
    blobs_written: AtomicU64,
    blob_bytes_written: AtomicU64,
    blob_entries_written: AtomicU64,
    blob_entries_skipped: AtomicU64,
    blob_failures: AtomicU64,
}

/// Снимок [`FullResultDiagnostics`] для приложения (JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct FullResultSnapshot {
    /// Сколько копий ответа снято на потоке колбэка.
    pub copies: u64,
    /// Сколько раз платформа отказала в копии (`ACameraMetadata_copy` вернул null): кадр остался без ответа.
    pub copy_failures: u64,
    /// Время копий на потоке колбэка, нс: сумма и самая долгая (среднее = сумма / `copies`).
    pub copy_nanos_total: u64,
    pub copy_nanos_max: u64,
    /// Сколько капель ответа записано на потоке рекордера, их суммарный размер и число записей в них.
    pub blobs_written: u64,
    pub blob_bytes_written: u64,
    pub blob_entries_written: u64,
    /// Записи, которые платформа не отдала при обходе (код ошибки чтения) или с неизвестным типом.
    pub blob_entries_skipped: u64,
    /// Капли, которые вышли пустыми: платформа не отдала даже список тегов.
    pub blob_failures: u64,
}

const ORDER: Ordering = Ordering::Relaxed;

impl FullResultDiagnostics {
    /// Копия снята за `elapsed` (поток колбэка).
    pub fn record_copy(&self, elapsed: Duration) {
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        self.copies.fetch_add(1, ORDER);
        self.copy_nanos_total.fetch_add(nanos, ORDER);
        self.copy_nanos_max.fetch_max(nanos, ORDER);
    }

    /// Платформа не дала копию.
    pub fn record_copy_failure(&self) {
        self.copy_failures.fetch_add(1, ORDER);
    }

    fn record_blob(&self, bytes: usize, entries_written: u32, entries_skipped: u32) {
        self.blobs_written.fetch_add(1, ORDER);
        self.blob_bytes_written
            .fetch_add(u64::try_from(bytes).unwrap_or(u64::MAX), ORDER);
        self.blob_entries_written.fetch_add(u64::from(entries_written), ORDER);
        self.blob_entries_skipped.fetch_add(u64::from(entries_skipped), ORDER);
    }

    fn record_blob_failure(&self) {
        self.blob_failures.fetch_add(1, ORDER);
    }

    pub fn snapshot(&self) -> FullResultSnapshot {
        FullResultSnapshot {
            copies: self.copies.load(ORDER),
            copy_failures: self.copy_failures.load(ORDER),
            copy_nanos_total: self.copy_nanos_total.load(ORDER),
            copy_nanos_max: self.copy_nanos_max.load(ORDER),
            blobs_written: self.blobs_written.load(ORDER),
            blob_bytes_written: self.blob_bytes_written.load(ORDER),
            blob_entries_written: self.blob_entries_written.load(ORDER),
            blob_entries_skipped: self.blob_entries_skipped.load(ORDER),
            blob_failures: self.blob_failures.load(ORDER),
        }
    }
}

/// Одна запись метаданных «как отдала платформа»: значения байтами (LE), заимствованными у источника.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawEntry<'source> {
    pub kind: EntryType,
    /// Число значений (не байт).
    pub count: u32,
    /// `count × размер(kind)` байт значений.
    pub payload: &'source [u8],
}

/// Итог чтения записи: отсутствие, сбой и неизвестный тип — разные исходы (как у `EntryLookup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawEntryLookup<'source> {
    Present(RawEntry<'source>),
    /// Тег из списка не нашёлся (гонка невозможна на копии, но исход различим).
    Absent,
    /// Платформа отказала в чтении; `status` — `camera_status_t`.
    Unreadable {
        status: i32,
    },
    /// Платформа отдала тип, которого нет в раскладке капли v1.
    UnknownType {
        code: u8,
    },
}

/// Источник метаданных, который умеет перечислить ВСЕ записи (в отличие от `MetadataSource`, читающего по тегу).
pub trait RawMetadataReader {
    /// Все теги источника. `Err(status)` — платформа не отдала список.
    fn all_tags(&self) -> Result<Vec<u32>, i32>;
    /// Запись по тегу в сыром виде.
    fn raw_entry(&self, tag: u32) -> RawEntryLookup<'_>;
}

/// Дописывает в `out` каплю со всеми записями источника.
///
/// Всегда оставляет читаемую каплю: запись, которую платформа не отдала, пропускается и считается
/// (`blob_entries_skipped`); если не получен даже список тегов — в `out` капля с нулём записей и счётчик
/// `blob_failures`. Молча не глотается ничего: каждый пропуск виден в [`FullResultSnapshot`].
pub fn write_full_blob(reader: &dyn RawMetadataReader, diagnostics: &FullResultDiagnostics, out: &mut Vec<u8>) {
    let mut writer = BlobWriter::begin(out);
    let tags = match reader.all_tags() {
        Ok(tags) => tags,
        Err(_) => {
            diagnostics.record_blob_failure();
            let bytes = writer.finish();
            diagnostics.record_blob(bytes, 0, 0);
            return;
        }
    };
    let mut skipped = 0_u32;
    for tag in tags {
        let RawEntryLookup::Present(entry) = reader.raw_entry(tag) else {
            skipped = skipped.saturating_add(1);
            continue;
        };
        // Платформа отдаёт согласованные размеры; несогласованная запись пропускается и считается,
        // а не портит каплю.
        if writer.push_entry(tag, entry.kind, entry.count, entry.payload).is_err() {
            skipped = skipped.saturating_add(1);
        }
    }
    let written = writer.entry_count();
    let bytes = writer.finish();
    diagnostics.record_blob(bytes, written, skipped);
}

#[cfg(test)]
#[path = "full_result_tests.rs"]
mod tests;
