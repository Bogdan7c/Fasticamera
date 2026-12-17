//! Запись байтов кадров в один файл: вырезка областей, выравнивание, контрольная сумма.
//!
//! [`FrameBytesWriter`] — общая часть писателя серии (версия 1) и писателя сцены (версия 2). Он знает
//! раскладку буфера и приёмник байт и ничего не знает о журналах, индексах и манифестах: их ведёт
//! вызывающий и подтверждает каждую запись [`FrameBytesWriter::commit_record`].

use std::io;

use crate::crc32c::Crc32c;
use crate::durable::{DurableWrite, flush_and_sync};
use crate::frames_io::WriteAlignment;
use crate::layout::{BufferLayout, FrameRegion, frame_bytes};
use crate::record_writer::{RecordRoute, RecordWriter};
use crate::staged_frame::{FrameStager, StagedFrame};

/// Кадр ушёл приёмнику.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecordedFrameBytes {
    /// CRC32C полезных байт (без добивки до блока).
    pub crc32c: u32,
    pub route: RecordRoute,
}

/// Почему кадр не записан.
#[derive(Debug)]
pub(crate) enum FrameBytesWriteError {
    /// Приёмник не принял байты: в файле мог остаться обрывок кадра.
    Io(io::Error),
    /// Буфер не той длины: в файл ничего не ушло.
    BufferLengthMismatch { expected_bytes: u64, actual_bytes: usize },
    /// Ячейка не от этой раскладки: в файл ничего не ушло.
    CellRejected { reason: String },
}

/// Пишет кадры одной раскладки подряд в один приёмник.
#[derive(Debug)]
pub(crate) struct FrameBytesWriter<Sink: DurableWrite> {
    sink: Sink,
    layout: BufferLayout,
    regions: Vec<FrameRegion>,
    /// Полезные байты кадра: сумма областей.
    frame_bytes: u64,
    /// Шаг записи: полезные байты, округлённые до кратного `alignment`.
    record_bytes: u64,
    alignment: WriteAlignment,
    /// Место под вырезки, не лежащие одним куском; переиспользуется между кадрами.
    gather_scratch: Vec<u8>,
    record_writer: RecordWriter,
    committed_bytes: u64,
}

impl<Sink: DurableWrite> FrameBytesWriter<Sink> {
    /// `alignment` — кратность записей. Она не слабее требования приёмника: это обеспечивает вызывающий
    /// (сцена держит одну кратность на весь поток, даже если следующий файл открылся через кэш).
    pub(crate) fn new(sink: Sink, alignment: WriteAlignment, layout: BufferLayout, regions: Vec<FrameRegion>) -> Self {
        let frame_bytes = frame_bytes(&regions);
        let record_bytes = alignment.round_up(frame_bytes);
        Self {
            sink,
            layout,
            regions,
            frame_bytes,
            record_bytes,
            alignment,
            gather_scratch: Vec::new(),
            record_writer: RecordWriter::new(alignment, record_bytes),
            committed_bytes: 0,
        }
    }

    pub(crate) fn frame_bytes(&self) -> u64 {
        self.frame_bytes
    }

    pub(crate) fn record_bytes(&self) -> u64 {
        self.record_bytes
    }

    /// Сколько байт занимают подтверждённые кадры; это же — смещение следующего кадра.
    pub(crate) fn committed_bytes(&self) -> u64 {
        self.committed_bytes
    }

    /// Подготовщик ячеек под эту раскладку (его отдают другому потоку).
    pub(crate) fn stager(&self) -> FrameStager {
        FrameStager::new(
            self.layout,
            self.regions.clone(),
            self.frame_bytes,
            self.record_bytes,
            self.alignment.block_bytes(),
        )
    }

    /// Вырезает области из ВСЕГО буфера камеры и отправляет их приёмнику. Сумма считается по кускам до
    /// выравнивания: добивка нулями в неё не входит.
    pub(crate) fn write_buffer(&mut self, buffer: &[u8]) -> Result<RecordedFrameBytes, FrameBytesWriteError> {
        if u64::try_from(buffer.len()).ok() != Some(self.layout.buffer_bytes) {
            return Err(FrameBytesWriteError::BufferLengthMismatch {
                expected_bytes: self.layout.buffer_bytes,
                actual_bytes: buffer.len(),
            });
        }
        let mut crc = Crc32c::new();
        self.record_writer.begin_record();
        for region in &self.regions {
            let chunk: &[u8] = match region.contiguous_source_range(&self.layout) {
                // Область лежит в буфере одним куском: отдаём прямо, без копии.
                Some(range) => &buffer[range],
                None => {
                    region.gather_rows_into(&self.layout, buffer, &mut self.gather_scratch);
                    &self.gather_scratch
                }
            };
            crc.update(chunk);
            self.record_writer
                .push(&mut self.sink, chunk)
                .map_err(FrameBytesWriteError::Io)?;
        }
        let route = self
            .record_writer
            .finish_record(&mut self.sink, self.record_bytes)
            .map_err(FrameBytesWriteError::Io)?;
        Ok(RecordedFrameBytes {
            crc32c: crc.finalize(),
            route,
        })
    }

    /// Пишет заранее подготовленную ячейку одной записью.
    pub(crate) fn write_cell(&mut self, cell: &StagedFrame) -> Result<RecordedFrameBytes, FrameBytesWriteError> {
        let crc32c = self.check_cell_fits(cell)?;
        self.sink
            .write_all(cell.record_bytes())
            .map_err(FrameBytesWriteError::Io)?;
        Ok(RecordedFrameBytes {
            crc32c,
            route: RecordRoute::ViaCopy,
        })
    }

    /// Ячейка обязана быть подготовлена и совпадать с шагом, выравниванием и размером кадра.
    fn check_cell_fits(&self, cell: &StagedFrame) -> Result<u32, FrameBytesWriteError> {
        let reject = |reason: String| Err(FrameBytesWriteError::CellRejected { reason });
        let Some(facts) = cell.facts() else {
            return reject("ячейка не подготовлена (пуста или подготовка не удалась)".to_owned());
        };
        if facts.useful_bytes != self.frame_bytes || cell.record_bytes().len() as u64 != self.record_bytes {
            return reject(format!(
                "в ячейке {} полезных / {} Б шаг, серии нужно {} / {}",
                facts.useful_bytes,
                cell.record_bytes().len(),
                self.frame_bytes,
                self.record_bytes
            ));
        }
        if !cell.block_bytes().is_multiple_of(self.alignment.block_bytes()) {
            return reject(format!(
                "выравнивание ячейки {} Б слабее требования приёмника {} Б",
                cell.block_bytes(),
                self.alignment.block_bytes()
            ));
        }
        Ok(facts.crc32c)
    }

    /// Кадр записан И учтён вызывающим: только теперь он занимает место в файле.
    pub(crate) fn commit_record(&mut self) {
        self.committed_bytes += self.record_bytes;
    }

    /// Сбрасывает записанное на носитель.
    pub(crate) fn sync(&mut self) -> io::Result<()> {
        flush_and_sync(&mut self.sink)
    }
}
