//! Картинка работы для пар «эталон и вариант» (сессия 04a, находка аудита S2-03).
//!
//! Дочерний модуль исполнителя: ему нужны `BenchWork` и контекст GPU, а сам `gpu_executor.rs` у предела размера.
//! Решение «есть ли у работы картинка» — по виду работы в каталоге (`compare_pairs::picture_source`, то же правило
//! проверяет тест всех пар) и по ответу самой работы; итог — [`PairPixels`], из которого строка берёт факт для вердикта.

use super::{BenchWork, CatalogEntry, GpuWorkloadExecutor};
use crate::saturation_bench::compare_pairs::{needs_pixels, picture_source};
use crate::saturation_bench::pair_comparison::PairPixels;

impl GpuWorkloadExecutor {
    /// Картинка работы для пар: вне пар не читается; вид работы без картинки — `NotGiven` без чтения; отказ чтения —
    /// `Unreadable` с причиной (строка не срывается). Звать после прогона, `finish()` и до освобождения работы.
    pub(super) fn pixels_for_comparison(&self, entry: &CatalogEntry, work: &mut dyn BenchWork) -> PairPixels {
        if !needs_pixels(entry.name) {
            return PairPixels::NotInPairs;
        }
        PairPixels::of_pair_member(picture_source(entry.kind), || {
            self.context
                .wait_idle()
                .map_err(|error| format!("ожидание GPU перед чтением картинки: {error}"))?;
            work.output_pixels()
        })
    }
}
