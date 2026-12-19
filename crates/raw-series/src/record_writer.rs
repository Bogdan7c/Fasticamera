//! Запись одного кадра-шага в `frames.bin` с учётом выравнивания приёмника.
//!
//! [`RecordWriter`] получает куски кадра по порядку (области из буфера камеры) и отправляет их
//! приёмнику так, чтобы запись была допустима для `O_DIRECT`, если приёмник этого требует:
//! * [`WriteAlignment::Block`]: кадр ВСЕГДА копируется в СОБСТВЕННЫЙ выровненный буфер
//!   ([`StagingBuffer`]) емкостью в целый шаг записи, добивается нулями до `frame_record_bytes` и уходит
//!   приёмнику ОДНОЙ записью. Прямая запись из буфера камеры исключена сознательно: буфер камеры —
//!   dma-buf (`AHardwareBuffer_lock`), и `O_DIRECT` из такого маппинга падает с `EFAULT` (ядро не может
//!   закрепить его страницы для DMA). Отличить память камеры от обычной по адресу нельзя, поэтому
//!   «прямой путь при удачном выравнивании» не оставлен вовсе. Одна большая запись быстрее множества
//!   мелких: каждая синхронная запись `O_DIRECT` ждёт флеш;
//! * [`WriteAlignment::Unaligned`]: куски идут приёмнику прямо, без копии и без добивки.

use std::io::{self, Write};

use crate::frames_io::{WriteAlignment, round_up_to_block};

/// Выровненный по блоку буфер на ОДИН шаг записи; выделяется один раз на серию и переиспользуется, в том числе под
/// другой шаг (сцена сменила камеру).
///
/// Нужен потому, что писать `O_DIRECT` напрямую из буфера камеры нельзя (dma-buf, `EFAULT`): кадр
/// сначала копируется сюда, в обычную память процесса, а оттуда уходит приёмнику одной записью.
///
/// Выравнивание сделано БЕЗ `unsafe`: берётся `Vec` с запасом в один блок, а рабочая область
/// начинается с первого адреса, кратного блоку. Вектор после создания не растёт и не
/// перевыделяется (его куча не двигается), поэтому адрес рабочей области стабилен. Такой
/// способ выбран вместо `alloc::alloc_zeroed` с `Layout`, чтобы не заводить ручное освобождение и
/// `unsafe` ради одного буфера: лишний блок памяти (4 КиБ) — несущественная цена.
#[derive(Debug)]
pub(crate) struct StagingBuffer {
    storage: Vec<u8>,
    /// Индекс в `storage`, с которого адрес кратен `block_bytes`.
    start: usize,
    /// Размер рабочей области (кратен `block_bytes`): целый шаг записи кадра.
    capacity: usize,
    filled: usize,
    /// Длина области, добитой нулями и готовой к записи (0 — кадр ещё не закончен).
    padded_len: usize,
    block_bytes: usize,
}

impl StagingBuffer {
    /// `record_bytes` — шаг записи кадра; рабочая область округляется вверх до блока.
    pub(crate) fn new(block_bytes: usize, record_bytes: u64) -> Self {
        Self::with_headroom(block_bytes, record_bytes, 0)
    }

    /// То же с запасом памяти `headroom_bytes` сверх шага: он понадобится, если буфер потом отдадут под кадр крупнее
    /// ([`Self::refit`]). Нетронутый запас физической памяти не занимает: система выдаёт страницы при первой записи.
    pub(crate) fn with_headroom(block_bytes: usize, record_bytes: u64, headroom_bytes: usize) -> Self {
        let capacity = round_up_to_block(record_bytes, block_bytes as u64) as usize;
        Self::over_storage(
            vec![0u8; capacity + headroom_bytes + block_bytes],
            block_bytes,
            capacity,
        )
    }

    /// Отдаёт буфер под другой шаг записи. Память остаётся прежней, если шаг в неё помещается; иначе буфер не годится и
    /// возвращается как есть.
    pub(crate) fn refit(self, block_bytes: usize, record_bytes: u64) -> Result<Self, Self> {
        let capacity = round_up_to_block(record_bytes, block_bytes as u64) as usize;
        if self.storage.len() < capacity + block_bytes {
            return Err(self);
        }
        Ok(Self::over_storage(self.storage, block_bytes, capacity))
    }

    /// Размечает память: рабочая область `capacity` с первого адреса, кратного блоку. Вызывающий отвечает за то, что
    /// в памяти есть `capacity + block_bytes` байт.
    fn over_storage(storage: Vec<u8>, block_bytes: usize, capacity: usize) -> Self {
        let misalignment = storage.as_ptr() as usize % block_bytes;
        let start = if misalignment == 0 {
            0
        } else {
            block_bytes - misalignment
        };
        Self {
            storage,
            start,
            capacity,
            filled: 0,
            padded_len: 0,
            block_bytes,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.filled = 0;
        self.padded_len = 0;
    }

    /// Размер рабочей области (целый шаг записи, кратный блоку).
    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    /// Выравнивание начала и длины области, байты.
    pub(crate) fn block_bytes(&self) -> usize {
        self.block_bytes
    }

    /// Сколько полезных байт уже скопировано (без добивки).
    pub(crate) fn filled(&self) -> usize {
        self.filled
    }

    /// Готовая к записи область (после [`StagingBuffer::padded_for_write`]); пустая, пока кадр не закончен.
    pub(crate) fn record(&self) -> &[u8] {
        &self.storage[self.start..self.start + self.padded_len]
    }

    /// Дописывает `bytes` в конец заполненного; `false`, если не помещается (буфер не меняется).
    pub(crate) fn append(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > self.capacity - self.filled {
            return false;
        }
        let from = self.start + self.filled;
        self.storage[from..from + bytes.len()].copy_from_slice(bytes);
        self.filled += bytes.len();
        true
    }

    /// Добивает нулями до кратного блоку и отдаёт готовую к записи область.
    pub(crate) fn padded_for_write(&mut self) -> &[u8] {
        let padded_len = round_up_to_block(self.filled as u64, self.block_bytes as u64) as usize;
        let from = self.start + self.filled;
        // Буфер переиспользуется: после прошлого кадра в хвосте могут лежать его байты, а не нули.
        self.storage[from..self.start + padded_len].fill(0);
        self.padded_len = padded_len;
        &self.storage[self.start..self.start + padded_len]
    }
}

/// Каким путём ушёл кадр.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordRoute {
    /// Куски ушли приёмнику прямо из буфера источника (только приёмник без требований).
    Direct,
    /// Кадр прошёл через собственный выровненный буфер и ушёл одной записью.
    ViaCopy,
}

/// Пишет кадры-шаги в приёмник с учётом [`WriteAlignment`].
#[derive(Debug)]
pub(crate) struct RecordWriter {
    /// Есть только у приёмника с требованием выравнивания.
    staging: Option<StagingBuffer>,
    /// Сколько байт записи-шага уже ушло приёмнику (для сверки длины шага в конце; без буфера).
    record_bytes_sent: u64,
}

impl RecordWriter {
    /// `frame_record_bytes` — шаг записи кадра: ёмкость собственного буфера для `Block`.
    pub(crate) fn new(alignment: WriteAlignment, frame_record_bytes: u64) -> Self {
        let staging = match alignment {
            WriteAlignment::Unaligned => None,
            WriteAlignment::Block(block) => Some(StagingBuffer::new(block.get(), frame_record_bytes)),
        };
        Self {
            staging,
            record_bytes_sent: 0,
        }
    }

    /// Начинает новый кадр. Остатки неудачного прошлого кадра (писатель после ошибки отравлен, но
    /// на всякий случай) выбрасываются.
    pub(crate) fn begin_record(&mut self) {
        if let Some(staging) = &mut self.staging {
            staging.clear();
        }
        self.record_bytes_sent = 0;
    }

    /// Принимает следующий кусок кадра (в порядке областей манифеста).
    pub(crate) fn push(&mut self, sink: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
        match &mut self.staging {
            // Приёмник без требований: прямо из буфера источника.
            None => {
                sink.write_all(bytes)?;
                self.record_bytes_sent += bytes.len() as u64;
                Ok(())
            }
            // Выровненный приёмник: только копия; отправка — один раз в `finish_record`.
            Some(staging) => {
                if staging.append(bytes) {
                    Ok(())
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "кадр не помещается в шаг записи {} Б: смещения кадров разошлись бы с журналом",
                            staging.capacity
                        ),
                    ))
                }
            }
        }
    }

    /// Отправляет кадр приёмнику (для `Block` — одной записью, добитой нулями) и проверяет, что шаг
    /// вышел ровно `expected_record_bytes`: иначе смещения следующих кадров разъехались бы с журналом.
    pub(crate) fn finish_record(
        &mut self,
        sink: &mut impl Write,
        expected_record_bytes: u64,
    ) -> io::Result<RecordRoute> {
        let route = match &mut self.staging {
            Some(staging) => {
                let record = staging.padded_for_write();
                sink.write_all(record)?;
                self.record_bytes_sent = record.len() as u64;
                staging.clear();
                RecordRoute::ViaCopy
            }
            None => RecordRoute::Direct,
        };
        if self.record_bytes_sent != expected_record_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "шаг записи кадра вышел {} Б вместо {expected_record_bytes} Б: смещения кадров разошлись бы с журналом",
                    self.record_bytes_sent
                ),
            ));
        }
        Ok(route)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use super::*;

    const BLOCK: usize = 4096;

    fn block_alignment() -> WriteAlignment {
        WriteAlignment::Block(NonZeroUsize::new(BLOCK).expect("блок"))
    }

    #[test]
    fn staging_area_start_is_aligned_to_the_block() {
        let staging = StagingBuffer::new(BLOCK, 3 * BLOCK as u64);
        let address = staging.storage[staging.start..].as_ptr() as usize;
        assert_eq!(address % BLOCK, 0);
        assert_eq!(staging.capacity, 3 * BLOCK);
    }

    #[test]
    fn refit_keeps_the_same_memory_while_the_new_step_fits_and_stays_aligned() {
        let staging = StagingBuffer::with_headroom(BLOCK, 3 * BLOCK as u64, BLOCK);
        let memory = staging.storage.as_ptr();

        let smaller = staging.refit(BLOCK, 2 * BLOCK as u64).expect("меньший шаг помещается");
        assert_eq!((smaller.storage.as_ptr(), smaller.capacity()), (memory, 2 * BLOCK));
        let larger = smaller
            .refit(BLOCK, 4 * BLOCK as u64)
            .expect("запас принял шаг крупнее");
        assert_eq!((larger.storage.as_ptr(), larger.capacity()), (memory, 4 * BLOCK));
        assert_eq!(
            larger.storage[larger.start..].as_ptr() as usize % BLOCK,
            0,
            "начало кратно блоку"
        );
        assert!(
            larger.record().is_empty(),
            "кадр прежней раскладки не выдаётся за новый"
        );

        let too_small = larger
            .refit(BLOCK, 5 * BLOCK as u64)
            .expect_err("шаг больше памяти с запасом");
        assert_eq!(
            too_small.storage.as_ptr(),
            memory,
            "негодный буфер возвращён нетронутым"
        );
    }

    #[test]
    fn padding_is_zero_even_when_the_buffer_holds_stale_bytes_of_a_previous_frame() {
        let mut staging = StagingBuffer::new(BLOCK, BLOCK as u64);
        assert!(staging.append(&vec![0xFF; 3000]));
        staging.clear();
        assert!(staging.append(&[1, 2, 3]));
        let padded = staging.padded_for_write();
        assert_eq!(padded.len(), BLOCK);
        assert_eq!(&padded[..3], &[1, 2, 3]);
        assert!(
            padded[3..].iter().all(|byte| *byte == 0),
            "чужие байты прошлого кадра не должны попасть в добивку"
        );
    }

    #[test]
    fn record_with_wrong_length_is_an_error_not_a_silent_misalignment() {
        let mut writer = RecordWriter::new(block_alignment(), BLOCK as u64);
        let mut sink = Vec::new();
        writer.begin_record();
        writer.push(&mut sink, &[7u8; 100]).expect("копится в буфере");
        let error = writer
            .finish_record(&mut sink, 2 * BLOCK as u64)
            .expect_err("ждали два блока, вышел один");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn oversized_frame_is_an_error_and_nothing_reaches_the_sink() {
        let mut writer = RecordWriter::new(block_alignment(), BLOCK as u64);
        let mut sink = Vec::new();
        writer.begin_record();
        let error = writer
            .push(&mut sink, &vec![1u8; BLOCK + 1])
            .expect_err("кадр больше шага записи");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(sink.is_empty());
    }

    #[test]
    fn aligned_frame_reaches_the_sink_in_one_padded_write() {
        let mut writer = RecordWriter::new(block_alignment(), 2 * BLOCK as u64);
        let mut sink = Vec::new();
        writer.begin_record();
        writer.push(&mut sink, &[5u8; 5000]).expect("первый кусок");
        writer.push(&mut sink, &[6u8; 100]).expect("второй кусок");
        assert!(sink.is_empty(), "до конца кадра приёмник ничего не получает");
        let route = writer.finish_record(&mut sink, 2 * BLOCK as u64).expect("шаг");
        assert_eq!(route, RecordRoute::ViaCopy);
        assert_eq!(sink.len(), 2 * BLOCK);
        assert!(sink[..5000].iter().all(|byte| *byte == 5));
        assert!(sink[5000..5100].iter().all(|byte| *byte == 6));
        assert!(sink[5100..].iter().all(|byte| *byte == 0));
    }
}
