//! Размер кэша импортов буферов камеры из размера пула `AImageReader`: единственное место, где пул потока кадров
//! (`raw-frame-stream`) переводится в ёмкость кэша (`gpu-vulkan`).
//!
//! # Корень проблемы
//! Камера гоняет по кругу ВЕСЬ пул reader-а (`maxImages`: ячейки видоискателя, кольцо снимков, удержания снимков,
//! look-ahead стабилизатора, шаги видео в полёте). Кэш импортов меньше пула при циклическом доступе (LRU) промахивается
//! на каждом кадре: `vkAllocateMemory` с импортом, image/view и вытеснение — на потоке рендера, а память GPU «дышит» на
//! сотни МиБ. Раньше ёмкость была константой 12 при пуле 37 (4K60: 4 + 2 + 12 + 6 + 1 + 8 + 4).
//!
//! # Как устроено
//! Владелец размера пула — поток кадров: он кладёт [`ReaderPool`] в каждый лизинг. Импортёр на каждом кадре сообщает
//! кэшу «пул такой» ([`follow_reader_pool`]); кэш сам меняет ёмкость и начинает учёт повторных импортов заново при смене
//! эпохи. Ни команд «пересчитай», ни констант: пул растёт и убывает вместе с режимом (видоискатель, взвод видеопути,
//! другой reader после обмена с тёплой камерой), а кэш идёт следом.

use gpu_vulkan::hardware_buffer_cache::{HardwareBufferImportCache, ImportBackend, ImportCapacity, ImportGeneration};
use raw_frame_stream::ReaderPool;

/// Ёмкость и поколение кэша, соответствующие пулу reader-а.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReaderPoolImportSizing {
    /// Поколение набора буферов: номер эпохи потока (новый reader — новые буферы).
    pub generation: ImportGeneration,
    /// Сколько мест нужно кэшу: `maxImages` reader-а плюс именованный запас на стык эпох.
    pub capacity: ImportCapacity,
}

impl ReaderPoolImportSizing {
    /// Размеры кэша для пула `pool`.
    pub fn of(pool: ReaderPool) -> Self {
        // `u32 -> usize` без потерь на всех целевых платформах (32/64 бита).
        let pool_buffers = usize::try_from(pool.max_images()).unwrap_or(usize::MAX);
        Self {
            generation: ImportGeneration(pool.epoch().0),
            capacity: ImportCapacity::covering(pool_buffers),
        }
    }
}

/// Приводит `cache` к пулу `pool` (идемпотентно, звать можно на каждом кадре).
pub fn follow_reader_pool<Backend: ImportBackend>(cache: &mut HardwareBufferImportCache<Backend>, pool: ReaderPool) {
    let sizing = ReaderPoolImportSizing::of(pool);
    cache.follow(sizing.generation, sizing.capacity);
}
