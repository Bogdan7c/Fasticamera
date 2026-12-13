//! Черновик слов зон сводки шейдера: куда журнал копирует числа зон из приёмника перед сборкой записи.
//!
//! Запись [`frame_journal::ShaderSummaryRecord`] принимает числа срезом. Раньше срез лежал в массиве на стеке потока
//! рендера размером с предел записи (сетка 32×32 по 12 полей = 12 288 слов ≈ 48 КБ); теперь его место — буфер, которым
//! владеет журнал: он выделяется ОДИН раз при первой сводке включённого слоя и переиспользуется всеми стадиями. Слой
//! выключен — буфер не выделяется вовсе (E13).
//!
//! Что остаётся за пределами этого модуля: сама запись `ShaderSummaryRecord` — значение того же размера, и её
//! собирает и двигает по полосе `frame-journal` (`ShaderSummaryRecord::new`, `emit_shader_summary`); без «заполнить
//! на месте» в его API копия записи на стеке остаётся там.

use std::ops::Range;

use frame_journal::{MAX_SUMMARY_WORDS, SummaryShapeError};
use gpu_vulkan::shader_summary::{SummaryReadout, SummaryZoneMap};

/// Буфер-черновик слов зон: `None` — ни одной сводки ещё не отдавалось.
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct SummaryScratch {
    words: Option<Box<[u32]>>,
}

impl SummaryScratch {
    /// Копирует поля `shader_fields` каждой зоны (зона за зоной) из приёмника в черновик и возвращает занятую часть.
    ///
    /// Ошибка — приёмник короче карты зон (внутренняя ошибка стадии): сводка отбрасывается, а не дописывается нулями.
    pub(super) fn pack(
        &mut self,
        zone_map: &SummaryZoneMap,
        readout: &SummaryReadout,
        shader_fields: &Range<usize>,
    ) -> Result<&[u32], SummaryShapeError> {
        let zones = zone_map.zone_count();
        let per_zone = shader_fields.len();
        let used = zones * per_zone;
        // Единственное выделение за жизнь журнала (после него — только копирование).
        let words = self
            .words
            .get_or_insert_with(|| vec![0_u32; MAX_SUMMARY_WORDS].into_boxed_slice());
        for zone in 0..zones {
            let range = zone * per_zone..(zone + 1) * per_zone;
            let (Some(target), Some(source)) = (
                words.get_mut(range),
                readout
                    .zone_fields(zone)
                    .and_then(|fields| fields.get(shader_fields.clone())),
            ) else {
                return Err(SummaryShapeError::WordCountMismatch {
                    expected: used,
                    actual: zone * per_zone,
                });
            };
            target.copy_from_slice(source);
        }
        Ok(&words[..used])
    }
}
