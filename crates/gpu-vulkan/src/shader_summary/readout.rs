//! [`SummaryReadout`] — приёмник прочитанной сводки фиксированного размера.
//!
//! Выделяется ОДИН раз (при создании читателя) под предел сетки `16×16` × `12` полей; каждое чтение кадра копирует слова
//! прямо в него и не выделяет память. Поэтому чтение годится для горячего пути рендера: ни `Vec`, ни `Box` на кадр.

use super::layout::{SUMMARY_MAX_FIELDS, SUMMARY_MAX_ZONES, SummaryZoneMap};

/// Прочитанная сводка: слова накопителей зона за зоной (`зона × поле`) + карта зон, по которой их читать.
///
/// Пока ни одно чтение не завершилось (`Ready`), [`Self::zone_map`] — `None`, а срезы пусты: «нет данных» не выдаётся
/// за нулевую сводку.
#[derive(Debug, Clone)]
pub struct SummaryReadout {
    /// Слова под предел сетки и полей; валидна только начальная часть `zone_count * field_count`.
    words: Box<[u32]>,
    zone_map: Option<SummaryZoneMap>,
    field_count: usize,
}

impl SummaryReadout {
    /// Выделяет приёмник под предел механизма (единственное выделение за жизнь приёмника).
    pub fn new() -> Self {
        Self {
            words: vec![0_u32; SUMMARY_MAX_ZONES * SUMMARY_MAX_FIELDS].into_boxed_slice(),
            zone_map: None,
            field_count: 0,
        }
    }

    /// Карта зон последнего успешного чтения; `None` — чтения ещё не было.
    pub fn zone_map(&self) -> Option<&SummaryZoneMap> {
        self.zone_map.as_ref()
    }

    /// Полей на зону в последнем чтении (0 — чтения не было).
    pub fn field_count(&self) -> usize {
        self.field_count
    }

    /// Поля одной зоны (по порядку полей стадии); `None` — зоны нет в последнем чтении.
    pub fn zone_fields(&self, zone: usize) -> Option<&[u32]> {
        let map = self.zone_map.as_ref()?;
        if zone >= map.zone_count() {
            return None;
        }
        let start = zone * self.field_count;
        self.words.get(start..start + self.field_count)
    }

    /// Сумма поля `field` по всем зонам (в `u64`: сумма зон может не поместиться в `u32`); `None` — поля или
    /// чтения нет.
    pub fn field_total(&self, field: usize) -> Option<u64> {
        let map = self.zone_map.as_ref()?;
        if field >= self.field_count {
            return None;
        }
        Some(
            (0..map.zone_count())
                .filter_map(|zone| self.zone_fields(zone))
                .map(|fields| u64::from(fields[field]))
                .sum(),
        )
    }

    /// Область под чтение `zone_count * field_count` слов (вызывает буфер сводки до заполнения).
    pub(super) fn destination(&mut self, word_count: usize) -> Option<&mut [u32]> {
        self.words.get_mut(..word_count)
    }

    /// Фиксирует успешное чтение: карта и число полей, по которым слова читаются.
    pub(super) fn mark_filled(&mut self, zone_map: SummaryZoneMap, field_count: usize) {
        self.zone_map = Some(zone_map);
        self.field_count = field_count;
    }
}

impl Default for SummaryReadout {
    fn default() -> Self {
        Self::new()
    }
}
