//! Копия полного ответа камеры и чтение «всех записей» метаданных через NDK (сцена, E97). Только Android.
//!
//! # Кто что делает
//! * Поток колбэка (`capture_on_completed`) зовёт [`copy_full_result_if_enabled`]: одна операция
//!   `ACameraMetadata_copy`, её время замеряется. Больше на этом потоке ничего.
//! * Поток рекордера зовёт `FullCaptureResult::write_blob` у [`CopiedCaptureResult`]: обход `getAllTags` +
//!   `getConstEntry` по КОПИИ (оригинал из колбэка к этому времени давно недействителен) и запись капли
//!   (`full_result::write_full_blob`). Копия освобождается, когда последний держатель ручки её отпустит.
//!
//! Раскладка капли и решения о пропусках — в нейтральном модуле `full_result`; тут только привязка к NDK.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use camera_contract::raw_metadata::{EntryType, FullCaptureResult, FullCaptureResultHandle};
use camera_ndk_sys as ndk;
use std::ptr::{self, NonNull};

use crate::diagnostics::BackendDiagnostics;
use crate::full_result::{
    FullResultCopyMode, FullResultCopySwitch, RawEntry, RawEntryLookup, RawMetadataReader, write_full_blob,
};
use crate::tags;

use super::manager::MetadataView;

/// Снимает копию полного ответа, если приложение включило копию. Зовётся на потоке колбэка результата.
///
/// Выключено — возвращает `None` после одного чтения флага. Платформа отказала в копии — `None`, отказ считается
/// (`copy_failures`): кадр остаётся без полного ответа, остальной конвейер не страдает.
pub(super) fn copy_full_result_if_enabled(
    switch: &FullResultCopySwitch,
    result: *const ndk::ACameraMetadata,
    diagnostics: &Arc<BackendDiagnostics>,
) -> Option<FullCaptureResultHandle> {
    if switch.mode() == FullResultCopyMode::Off {
        return None;
    }
    let started = Instant::now();
    // SAFETY: `result` — метаданные из колбэка NDK, живые на время этого колбэка (вызывающий не уходит из него).
    let copied = unsafe { CopiedCaptureResult::copy_from(result, Arc::clone(diagnostics)) };
    match copied {
        Some(copy) => {
            diagnostics.full_result().record_copy(started.elapsed());
            Some(Arc::new(copy))
        }
        None => {
            diagnostics.full_result().record_copy_failure();
            None
        }
    }
}

/// Владеющая копия `ACameraMetadata` ответа одного кадра. Освобождается в `Drop`.
struct CopiedCaptureResult {
    raw: NonNull<ndk::ACameraMetadata>,
    /// Чтения копии идут по одному: ручку могут разобрать с разных потоков, а потокобезопасность чтения
    /// `ACameraMetadata` нам нигде не обещана, поэтому не рассчитываем на неё.
    read_lock: Mutex<()>,
    diagnostics: Arc<BackendDiagnostics>,
}

// SAFETY: копия принадлежит только этой структуре (никто другой указателя не знает); любое чтение идёт под
// `read_lock`, то есть не более чем одним потоком за раз; освобождение — в `Drop` единственного владельца.
unsafe impl Send for CopiedCaptureResult {}
// SAFETY: см. выше — доступ к указателю через `&self` сериализован `read_lock`.
unsafe impl Sync for CopiedCaptureResult {}

impl CopiedCaptureResult {
    /// Копирует метаданные; `None`, если платформа вернула null.
    ///
    /// # Safety
    /// `result` — валидные `ACameraMetadata`, живые на время вызова.
    unsafe fn copy_from(result: *const ndk::ACameraMetadata, diagnostics: Arc<BackendDiagnostics>) -> Option<Self> {
        // SAFETY: по контракту функции `result` валиден; `ACameraMetadata_copy` не изменяет оригинал и
        // возвращает владеющий указатель (или null при отказе).
        let raw = unsafe { ndk::ACameraMetadata_copy(result) };
        NonNull::new(raw).map(|raw| Self {
            raw,
            read_lock: Mutex::new(()),
            diagnostics,
        })
    }
}

impl FullCaptureResult for CopiedCaptureResult {
    fn write_blob(&self, out: &mut Vec<u8>) {
        let _exclusive_read = self.read_lock.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: копия жива, пока жив `self` (освобождается в `Drop`); взгляд не переживает этот вызов.
        match unsafe { MetadataView::from_raw(self.raw.as_ptr().cast_const()) } {
            Some(view) => write_full_blob(&view, self.diagnostics.full_result(), out),
            // Указатель не null по конструкции; ветка нужна только типу `Option` и оставляет читаемую пустую каплю.
            None => write_full_blob(&NoEntries, self.diagnostics.full_result(), out),
        }
    }
}

impl Drop for CopiedCaptureResult {
    fn drop(&mut self) {
        // SAFETY: копия получена `ACameraMetadata_copy` и принадлежит только нам; читателей больше нет.
        unsafe { ndk::ACameraMetadata_free(self.raw.as_ptr()) };
    }
}

/// Источник без записей: запасной вариант, чтобы капля оставалась читаемой.
struct NoEntries;

impl RawMetadataReader for NoEntries {
    fn all_tags(&self) -> Result<Vec<u32>, i32> {
        Ok(Vec::new())
    }

    fn raw_entry(&self, _tag: u32) -> RawEntryLookup<'_> {
        RawEntryLookup::Absent
    }
}

impl RawMetadataReader for MetadataView<'_> {
    fn all_tags(&self) -> Result<Vec<u32>, i32> {
        let mut entries_count: i32 = 0;
        let mut tag_list: *const u32 = ptr::null();
        // SAFETY: метаданные живы (инвариант `MetadataView`), оба выходных места валидны.
        let status = unsafe { ndk::ACameraMetadata_getAllTags(self.as_ptr(), &mut entries_count, &mut tag_list) };
        if status != tags::STATUS_OK {
            return Err(status);
        }
        let count = usize::try_from(entries_count).unwrap_or(0);
        if count == 0 {
            return Ok(Vec::new());
        }
        if tag_list.is_null() {
            return Err(tags::STATUS_UNKNOWN);
        }
        // SAFETY: NDK вернул массив из `count` тегов, который живёт, пока живы метаданные; копируем сразу.
        Ok(unsafe { std::slice::from_raw_parts(tag_list, count) }.to_vec())
    }

    fn raw_entry(&self, tag: u32) -> RawEntryLookup<'_> {
        let mut entry = ndk::ACameraMetadata_const_entry::default();
        // SAFETY: метаданные живы, `entry` — валидное выходное место.
        let status = unsafe { ndk::ACameraMetadata_getConstEntry(self.as_ptr(), tag, &mut entry) };
        match status {
            tags::STATUS_OK => {
                // SAFETY: после успешного `getConstEntry` данные записи живы, пока живы метаданные, а взгляд
                // (`&self`) не переживает метаданные.
                unsafe { raw_entry_of(&entry) }
            }
            tags::STATUS_METADATA_NOT_FOUND => RawEntryLookup::Absent,
            other => RawEntryLookup::Unreadable { status: other },
        }
    }
}

/// Превращает запись NDK в сырой вид: тип и байты значений «как есть».
///
/// # Safety
/// `entry` заполнена успешным `ACameraMetadata_getConstEntry`; метаданные живут не меньше выбранного `'source`.
unsafe fn raw_entry_of<'source>(entry: &ndk::ACameraMetadata_const_entry) -> RawEntryLookup<'source> {
    let Some(kind) = EntryType::from_code(entry.type_) else {
        return RawEntryLookup::UnknownType { code: entry.type_ };
    };
    let Some(byte_len) = usize::try_from(entry.count)
        .ok()
        .and_then(|count| count.checked_mul(kind.element_bytes()))
    else {
        return RawEntryLookup::Unreadable {
            status: tags::STATUS_UNKNOWN,
        };
    };
    if byte_len == 0 {
        return RawEntryLookup::Present(RawEntry {
            kind,
            count: entry.count,
            payload: &[],
        });
    }
    // SAFETY: все варианты объединения — указатели одного размера и по одному адресу, активный определяет `type_`;
    // читаем байтовый, потому что нужны именно байты записи «как отдала платформа» (LE на arm64), без перевода типов.
    let data = unsafe { entry.data.u8_ };
    if data.is_null() {
        return RawEntryLookup::Unreadable {
            status: tags::STATUS_UNKNOWN,
        };
    }
    // SAFETY: NDK гарантирует `count` элементов типа `kind` по этому адресу, то есть `byte_len` байт, живых,
    // пока живы метаданные (контракт функции).
    let payload = unsafe { std::slice::from_raw_parts(data, byte_len) };
    RawEntryLookup::Present(RawEntry {
        kind,
        count: entry.count,
        payload,
    })
}
