//! [`ShaderSummaryBuffers`] — буферы сводки по слотам кадров: запись заголовка и обнуление, барьеры, привязка, чтение.
//!
//! По образцу `AwbTileBuffers` (`isp-vulkan`): один `HostBuffer` (host-visible coherent, `ReadWriteStorage`) на слот
//! кадра, чтобы не затереть то, что GPU ещё читает. Буфер выделяется под предел сетки `32×32` × `12` полей ОДИН раз
//! (около 48 КБ на слот) — смена размера сетки не перевыделяет память и не добавляет пайплайнов.
//!
//! # Жизнь слота за кадр
//! 1. [`ShaderSummaryBuffers::record_begin`] — в командный буфер: заголовок (`vkCmdUpdateBuffer`), обнуление накопителей
//!    (`vkCmdFillBuffer`), барьер «передача → compute». Слот помечается «ожидает сбора» с картой зон.
//! 2. Стадия привязывает [`ShaderSummaryBuffers::binding`] к дескриптору и делает dispatch варианта шейдера со сводкой.
//! 3. [`ShaderSummaryBuffers::record_end`] — барьер «compute → чтение хоста».
//! 4. После fence слота — [`ShaderSummaryBuffers::collect`]: слова копируются в [`SummaryReadout`] без выделения памяти.
//!    Не отправленный сабмит — [`ShaderSummaryBuffers::note_not_submitted`]: ожидание снимается без чтения.

use ash::vk;

use crate::compute::DescriptorResource;
use crate::context::GpuContext;
use crate::host_buffer::{HostBuffer, HostBufferUsage};

use super::error::SummaryError;
use super::layout::{
    SUMMARY_ACCUMULATOR_OFFSET_WORDS, SUMMARY_FIRST_STAGE_WORD, SUMMARY_HEADER_WORDS, SUMMARY_MAX_FIELDS,
    SUMMARY_MAX_ZONES, SUMMARY_STAGE_WORDS, SummaryDispatchShape, SummaryFields, SummaryGrid, SummaryZoneMap,
};
use super::readout::SummaryReadout;

/// Размер буфера сводки одного слота, байт: заголовок + накопители под предел сетки и полей.
const SUMMARY_BUFFER_BYTES: u64 =
    ((SUMMARY_HEADER_WORDS + SUMMARY_MAX_ZONES * SUMMARY_MAX_FIELDS) * std::mem::size_of::<u32>()) as u64;

/// Что записать в заголовок буфера перед проходом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryActivation {
    /// Сводка включена: сетка `grid` (урезается до числа групп) и форма dispatch стадии. Слот становится «ожидает сбора».
    Collect {
        /// Запрошенная сетка зон.
        grid: SummaryGrid,
        /// Как dispatch раскладывается по выходу.
        shape: SummaryDispatchShape,
    },
    /// Вариант шейдера со сводкой, но заголовок обнулён: шейдер не делает ничего (замер цены «переключателя внутри
    /// одного шейдера»). Накопители обнуляются целиком, слот НЕ ожидает сбора.
    DisabledInHeader,
}

/// Слова стадии заголовка (`[3..8]`): параметры, которые стадия передаёт СВОЕМУ шейдеру сводки (например, «неподвижная
/// камера» для сдвига выборки). Механизм их смысла не знает и не читает. Пять 32-битных слов; вещественные кладутся
/// битами (`f32::to_bits`), шейдер читает `uintBitsToFloat(shader_summary_stage_word(i))`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SummaryStageWords([u32; SUMMARY_STAGE_WORDS]);

impl SummaryStageWords {
    /// Слов нет (все нули): так писал заголовок механизм до появления слов стадии.
    pub const NONE: Self = Self([0; SUMMARY_STAGE_WORDS]);

    /// Слова по порядку; лишние нули дополняются, больше пяти — ошибка вызывающего (`None`).
    pub fn from_words(words: &[u32]) -> Option<Self> {
        if words.len() > SUMMARY_STAGE_WORDS {
            return None;
        }
        let mut padded = [0_u32; SUMMARY_STAGE_WORDS];
        padded[..words.len()].copy_from_slice(words);
        Some(Self(padded))
    }

    /// Слова как массив (по порядку заголовка).
    pub const fn as_array(&self) -> &[u32; SUMMARY_STAGE_WORDS] {
        &self.0
    }
}

/// Итог [`ShaderSummaryBuffers::record_begin`]: различие важно читателю журнала (потерянная сводка прошлого кадра).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryBegin {
    /// Слот был свободен.
    Started,
    /// В слоте оставалась несобранная сводка прошлого кадра: она отброшена (счётчик
    /// [`ShaderSummaryBuffers::uncollected_discarded`] вырос), числа прошлого кадра новому не достанутся.
    StartedAfterDiscardingUncollected,
}

/// Итог [`ShaderSummaryBuffers::collect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryCollect {
    /// Сводка прочитана в приёмник; карта зон — для чтения слов (та же лежит в `SummaryReadout::zone_map`).
    Ready(SummaryZoneMap),
    /// В слоте нечего собирать (сводка не записывалась, уже собрана или отброшена): приёмник НЕ тронут.
    /// Это не нулевая сводка.
    NothingPending,
}

/// Итог [`ShaderSummaryBuffers::note_not_submitted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryDiscard {
    /// Ожидавшая сводка слота снята без чтения.
    DiscardedPending,
    /// Ожидающей сводки не было.
    NothingPending,
}

/// Буферы сводки по слотам кадров.
pub struct ShaderSummaryBuffers {
    buffers: Vec<HostBuffer>,
    /// Карта зон сводки, записанной в слот и ещё не собранной (`None` — слот свободен).
    pending: Vec<Option<SummaryZoneMap>>,
    fields: SummaryFields,
    uncollected_discarded: u64,
}

impl std::fmt::Debug for ShaderSummaryBuffers {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "ShaderSummaryBuffers({} слотов, {} полей)",
            self.buffers.len(),
            self.fields.len()
        )
    }
}

impl ShaderSummaryBuffers {
    /// Выделяет по буферу сводки на каждый слот кадра (`frame_slots > 0`).
    pub fn new(context: &GpuContext, frame_slots: usize, fields: SummaryFields) -> Result<Self, SummaryError> {
        if frame_slots == 0 {
            return Err(SummaryError::SlotOutOfRange { slot: 0, slots: 0 });
        }
        let buffers = (0..frame_slots)
            .map(|_| HostBuffer::new(context, SUMMARY_BUFFER_BYTES, HostBufferUsage::ReadWriteStorage))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            buffers,
            pending: vec![None; frame_slots],
            fields,
            uncollected_discarded: 0,
        })
    }

    /// Имена полей, которые считает стадия.
    pub fn fields(&self) -> SummaryFields {
        self.fields
    }

    /// Число слотов.
    pub fn frame_slots(&self) -> usize {
        self.buffers.len()
    }

    /// Сколько раз новая запись нашла в слоте записанную, но несобранную сводку и отбросила её (через
    /// [`Self::record_begin`] или [`Self::discard_uncollected`]); откаты [`Self::note_not_submitted`] не считаются.
    pub fn uncollected_discarded(&self) -> u64 {
        self.uncollected_discarded
    }

    /// Ждёт ли слот сбора.
    pub fn is_pending(&self, slot: usize) -> Result<bool, SummaryError> {
        self.check_slot(slot)?;
        Ok(self.pending[slot].is_some())
    }

    /// Ресурс для записи в привязку шейдера (`ReadWriteStorageBuffer`, последняя привязка варианта).
    pub fn binding(&self, slot: usize) -> Result<DescriptorResource, SummaryError> {
        Ok(self.buffers[self.check_slot(slot)?].binding())
    }

    /// Начало кадра слота: пишет заголовок и обнуляет накопители (см. [`SummaryActivation`]), делает это видимым
    /// compute-шейдеру. Ждущая несобранная сводка слота отбрасывается и считается ([`SummaryBegin`]).
    ///
    /// Контракт: GPU не использует буфер слота (fence прошлой записи слота сигнален). Все проверки — ДО записи
    /// команд: при ошибке командный буфер не тронут.
    pub fn record_begin(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        activation: SummaryActivation,
    ) -> Result<SummaryBegin, SummaryError> {
        self.record_begin_with_stage_words(command_buffer, slot, activation, SummaryStageWords::NONE)
    }

    /// То же, что [`Self::record_begin`], но в заголовок дополнительно пишутся слова стадии (`stage_words`) — параметры
    /// кадра для шейдера стадии. При `DisabledInHeader` слова не пишутся (шейдер выключен и заголовок не читает).
    pub fn record_begin_with_stage_words(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        activation: SummaryActivation,
        stage_words: SummaryStageWords,
    ) -> Result<SummaryBegin, SummaryError> {
        self.check_slot(slot)?;
        let field_count = self.fields.len();
        let (header, zone_map, zeroed_words) = match activation {
            SummaryActivation::Collect { grid, shape } => {
                let map = SummaryZoneMap::new(grid, shape);
                let header = summary_header(map.columns(), map.rows(), field_count, stage_words);
                (header, Some(map), map.zone_count() * field_count)
            }
            SummaryActivation::DisabledInHeader => (
                summary_header(0, 0, field_count, SummaryStageWords::NONE),
                None,
                SUMMARY_MAX_ZONES * SUMMARY_MAX_FIELDS,
            ),
        };
        self.buffers[slot].record_write_header_and_zero_range_for_compute(
            command_buffer,
            &header,
            SUMMARY_ACCUMULATOR_OFFSET_WORDS as u64,
            zeroed_words as u64,
        )?;
        // Команды записаны успешно: старая ожидающая сводка вытеснена, новая (если есть) становится ожидающей.
        let previous = std::mem::replace(&mut self.pending[slot], zone_map);
        if previous.is_some() {
            self.uncollected_discarded += 1;
            Ok(SummaryBegin::StartedAfterDiscardingUncollected)
        } else {
            Ok(SummaryBegin::Started)
        }
    }

    /// Конец прохода слота: барьер «запись compute → чтение хоста». Слот без ожидающей сводки (выключено в заголовке
    /// или не начато) — пустая операция: читать будет нечего.
    pub fn record_end(&self, command_buffer: vk::CommandBuffer, slot: usize) -> Result<(), SummaryError> {
        let index = self.check_slot(slot)?;
        if self.pending[index].is_some() {
            self.buffers[index].record_compute_write_to_host_read(command_buffer);
        }
        Ok(())
    }

    /// Собирает сводку слота в `readout`. Контракт: fence сабмита слота дождались (иначе слова недописаны).
    ///
    /// Память не выделяется: слова копируются из отображённого буфера прямо в приёмник, выделенный читателем один раз
    /// (на горячем пути рендера кадровая аллокация запрещена). Слот без ожидающей сводки —
    /// [`SummaryCollect::NothingPending`], приёмник не меняется.
    pub fn collect(&mut self, slot: usize, readout: &mut SummaryReadout) -> Result<SummaryCollect, SummaryError> {
        let index = self.check_slot(slot)?;
        let Some(zone_map) = self.pending[index] else {
            return Ok(SummaryCollect::NothingPending);
        };
        let field_count = self.fields.len();
        let word_count = zone_map.zone_count() * field_count;
        let destination = readout.destination(word_count).ok_or(SummaryError::InvalidShape {
            reason: format!("{word_count} слов не помещаются в приёмник сводки"),
        })?;
        self.buffers[index].read_words_into(
            (SUMMARY_ACCUMULATOR_OFFSET_WORDS * std::mem::size_of::<u32>()) as u64,
            destination,
        )?;
        // Поля «минимум» лежат в буфере перевёрнутыми (шейдер копит их максимумом): читатель получает натуральные числа.
        self.decode_fields_in_place(destination);
        readout.mark_filled(zone_map, field_count);
        // Только после успешного чтения: при ошибке слот остаётся ожидающим.
        self.pending[index] = None;
        Ok(SummaryCollect::Ready(zone_map))
    }

    /// Разворачивает накопленные слова полей «минимум» в натуральные значения (остальные поля не трогает). Память не
    /// выделяется; для стадий без «минимума» цикл не делает ничего.
    fn decode_fields_in_place(&self, words: &mut [u32]) {
        let field_count = self.fields.len();
        if self.fields.max_field_mask() == 0 {
            return;
        }
        for zone_words in words.chunks_exact_mut(field_count) {
            for (index, word) in zone_words.iter_mut().enumerate() {
                *word = self.fields.kind(index).decode(*word);
            }
        }
    }

    /// Командный буфер слота не отправлен: ожидание снимается без чтения (сводка не будет записана GPU).
    pub fn note_not_submitted(&mut self, slot: usize) -> Result<SummaryDiscard, SummaryError> {
        let index = self.check_slot(slot)?;
        Ok(if self.pending[index].take().is_some() {
            SummaryDiscard::DiscardedPending
        } else {
            SummaryDiscard::NothingPending
        })
    }

    /// Слот хотят переписать, а в нём осталась сводка, которую записали и отправили, но так и не собрали: она
    /// отбрасывается и ЗАСЧИТЫВАЕТСЯ в [`Self::uncollected_discarded`] (число потерянных сводок), в отличие от
    /// [`Self::note_not_submitted`] (откат: сводка не была ни записана GPU, ни потеряна). Без счёта потерянная сводка
    /// неотличима от «стадия не запускалась».
    pub fn discard_uncollected(&mut self, slot: usize) -> Result<SummaryDiscard, SummaryError> {
        let discard = self.note_not_submitted(slot)?;
        if discard == SummaryDiscard::DiscardedPending {
            self.uncollected_discarded += 1;
        }
        Ok(discard)
    }

    /// Сырые слова накопителей слота (без учёта ожидания) — для тестов, которым надо увидеть, что шейдер оставил в
    /// буфере при выключенной сводке. Контракт чтения — как у [`Self::collect`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_raw_accumulators_for_tests(&self, slot: usize, destination: &mut [u32]) -> Result<(), SummaryError> {
        let index = self.check_slot(slot)?;
        self.buffers[index].read_words_into(
            (SUMMARY_ACCUMULATOR_OFFSET_WORDS * std::mem::size_of::<u32>()) as u64,
            destination,
        )?;
        Ok(())
    }

    fn check_slot(&self, slot: usize) -> Result<usize, SummaryError> {
        if slot < self.buffers.len() {
            Ok(slot)
        } else {
            Err(SummaryError::SlotOutOfRange {
                slot,
                slots: self.buffers.len(),
            })
        }
    }
}

/// Заголовок буфера: колонки, строки, полей на зону, слова стадии (раскладка — в `shader_summary.glsl`).
fn summary_header(
    columns: u32,
    rows: u32,
    field_count: usize,
    stage_words: SummaryStageWords,
) -> [u32; SUMMARY_HEADER_WORDS] {
    let mut header = [0_u32; SUMMARY_HEADER_WORDS];
    header[0] = columns;
    header[1] = rows;
    // `field_count` ≤ 12 (проверено в `SummaryFields`), в `u32` помещается всегда.
    header[2] = u32::try_from(field_count).unwrap_or(u32::MAX);
    header[SUMMARY_FIRST_STAGE_WORD..SUMMARY_FIRST_STAGE_WORD + SUMMARY_STAGE_WORDS]
        .copy_from_slice(stage_words.as_array());
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_puts_grid_field_count_and_stage_words_in_their_slots() {
        let stage_words = SummaryStageWords::from_words(&[11, 22, 33]).unwrap();
        let header = summary_header(4, 3, 11, stage_words);
        assert_eq!(header, [4, 3, 11, 11, 22, 33, 0, 0]);
        // Слова стадии не заходят на слова колонок/строк/полей.
        assert_eq!(&header[..3], &[4, 3, 11]);
    }

    #[test]
    fn stage_words_reject_more_than_five_and_pad_with_zeros() {
        assert!(SummaryStageWords::from_words(&[1; 6]).is_none());
        assert_eq!(SummaryStageWords::from_words(&[]).unwrap(), SummaryStageWords::NONE);
        assert_eq!(
            SummaryStageWords::from_words(&[7]).unwrap().as_array(),
            &[7, 0, 0, 0, 0]
        );
    }
}
