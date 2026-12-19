//! Подготовка кадра к записи отдельно от самой записи: ячейка [`StagedFrame`] и её владелец знаний
//! [`FrameStager`].
//!
//! # Зачем разделение
//! Запись кадра = «байты области буфера камеры → выровненная память + CRC» (десятки процентов времени
//! кадра, нужен маппинг буфера камеры) и «одна запись во флеш» (самая долгая часть). Если делать их подряд
//! в одном потоке, скорость = сумма. Разделение позволяет вести их конвейером: один поток готовит
//! ячейки и сразу отдаёт буфер камеры, другой пишет ячейки во флеш; скорость = максимум из двух.
//!
//! # Кто за что отвечает
//! * [`FrameStager`] знает, как области кадра ложатся на байты буфера (владелец этого знания остаётся
//!   `raw-series`). Он без изменяемого состояния, клонируется и отдаётся другому потоку.
//! * [`StagedFrame`] — переиспользуемая ячейка (`Send`): выровненный по блоку приёмника буфер на один
//!   шаг записи, добитый нулями хвост, CRC32C полезных байт.
//! * `SeriesWriter::write_staged_frame` пишет ячейку одной записью и ТОЛЬКО потом строку `written`.
//!   Ячейка, не подходящая серии (другой размер, слабее выравнивание, не подготовленная), отвергается
//!   ошибкой [`SeriesWriteError::StagedFrameRejected`], а не записывается мусором.

use crate::crc32c::Crc32c;
use crate::error::SeriesWriteError;
use crate::layout::{BufferLayout, FrameRegion};
use crate::record_writer::StagingBuffer;

/// Что известно о подготовленном кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StagedFrameFacts {
    /// CRC32C полезных байт кадра (после вырезки областей, без добивки).
    pub crc32c: u32,
    /// Полезные байты кадра (без добивки до блока).
    pub useful_bytes: u64,
}

/// Переиспользуемая ячейка под один кадр-шаг записи. Создаётся [`FrameStager::new_cell`].
#[derive(Debug)]
pub struct StagedFrame {
    staging: StagingBuffer,
    /// Область под вырезки, не лежащие одним куском в буфере камеры; живёт вместе с ячейкой.
    gather_scratch: Vec<u8>,
    /// `Some`, только пока в ячейке целый подготовленный кадр.
    facts: Option<StagedFrameFacts>,
}

impl StagedFrame {
    /// Факты подготовленного кадра; `None` — ячейка пуста или подготовка не удалась.
    pub fn facts(&self) -> Option<StagedFrameFacts> {
        self.facts
    }

    /// Байты записи-шага (полезные + нули до блока), готовые к одной записи приёмнику.
    pub(crate) fn record_bytes(&self) -> &[u8] {
        self.staging.record()
    }

    pub(crate) fn block_bytes(&self) -> u64 {
        self.staging.block_bytes() as u64
    }

    /// Ёмкость ячейки (шаг записи), байты.
    pub fn capacity_bytes(&self) -> u64 {
        self.staging.capacity() as u64
    }
}

/// Знает раскладку серии и готовит кадры в ячейки. Получается у писателя: `SeriesWriter::frame_stager`.
#[derive(Debug, Clone)]
pub struct FrameStager {
    layout: BufferLayout,
    regions: Vec<FrameRegion>,
    frame_bytes: u64,
    frame_record_bytes: u64,
    block_bytes: u64,
}

impl FrameStager {
    pub(crate) fn new(
        layout: BufferLayout,
        regions: Vec<FrameRegion>,
        frame_bytes: u64,
        frame_record_bytes: u64,
        block_bytes: u64,
    ) -> Self {
        Self {
            layout,
            regions,
            frame_bytes,
            frame_record_bytes,
            block_bytes,
        }
    }

    /// Новая пустая ячейка под шаг записи этой серии с выравниванием приёмника.
    pub fn new_cell(&self) -> StagedFrame {
        self.new_cell_with_headroom(0)
    }

    /// Новая ячейка с запасом памяти сверх шага записи: чтобы позже принять кадр крупнее ([`Self::adopt_cell`]).
    pub fn new_cell_with_headroom(&self, headroom_bytes: usize) -> StagedFrame {
        StagedFrame {
            staging: StagingBuffer::with_headroom(self.block(), self.frame_record_bytes, headroom_bytes),
            gather_scratch: Vec::new(),
            facts: None,
        }
    }

    /// Отдаёт ячейку прежней раскладки под кадры этой. Память не меняется, если новый шаг в неё помещается: первая
    /// запись в новую память стоит десятки миллисекунд на кадр, и посреди сцены этого времени нет. Не помещается —
    /// `Err` с той же ячейкой: выделять ли новую, решает владелец ячеек.
    pub fn adopt_cell(&self, cell: StagedFrame) -> Result<StagedFrame, StagedFrame> {
        let StagedFrame {
            staging,
            gather_scratch,
            facts,
        } = cell;
        match staging.refit(self.block(), self.frame_record_bytes) {
            Ok(staging) => Ok(StagedFrame {
                staging,
                gather_scratch,
                facts: None,
            }),
            Err(staging) => Err(StagedFrame {
                staging,
                gather_scratch,
                facts,
            }),
        }
    }

    /// Шаг записи кадра этой серии, байты.
    pub fn record_bytes(&self) -> u64 {
        self.frame_record_bytes
    }

    /// Выравнивание приёмника, байты.
    fn block(&self) -> usize {
        usize::try_from(self.block_bytes).unwrap_or(usize::MAX).max(1)
    }

    /// Вырезает области из ВСЕГО буфера камеры, копирует в ячейку, добивает нулями и считает CRC.
    /// При ошибке ячейка остаётся «не подготовлена» и годится для повторного использования.
    pub fn stage_frame(&self, buffer: &[u8], cell: &mut StagedFrame) -> Result<StagedFrameFacts, SeriesWriteError> {
        cell.facts = None;
        cell.staging.clear();
        if u64::try_from(buffer.len()).ok() != Some(self.layout.buffer_bytes) {
            return Err(SeriesWriteError::BufferLengthMismatch {
                expected_bytes: self.layout.buffer_bytes,
                actual_bytes: buffer.len(),
            });
        }
        if cell.capacity_bytes() != self.frame_record_bytes || cell.block_bytes() != self.block_bytes.max(1) {
            return Err(SeriesWriteError::StagedFrameRejected {
                reason: format!(
                    "ячейка {} Б / блок {} Б, а серии нужно {} Б / блок {} Б",
                    cell.capacity_bytes(),
                    cell.block_bytes(),
                    self.frame_record_bytes,
                    self.block_bytes
                ),
            });
        }
        let mut crc = Crc32c::new();
        for region in &self.regions {
            let chunk: &[u8] = match region.contiguous_source_range(&self.layout) {
                Some(range) => &buffer[range],
                None => {
                    region.gather_rows_into(&self.layout, buffer, &mut cell.gather_scratch);
                    &cell.gather_scratch
                }
            };
            crc.update(chunk);
            if !cell.staging.append(chunk) {
                cell.staging.clear();
                return Err(SeriesWriteError::StagedFrameRejected {
                    reason: "области кадра не помещаются в шаг записи".to_owned(),
                });
            }
        }
        if cell.staging.filled() as u64 != self.frame_bytes {
            cell.staging.clear();
            return Err(SeriesWriteError::StagedFrameRejected {
                reason: format!(
                    "подготовлено {} Б полезных байт, а кадр серии {} Б",
                    cell.staging.filled(),
                    self.frame_bytes
                ),
            });
        }
        // Добивка нулями до блока: чужие байты прошлого кадра в хвост не попадут.
        cell.staging.padded_for_write();
        let facts = StagedFrameFacts {
            crc32c: crc.finalize(),
            useful_bytes: self.frame_bytes,
        };
        cell.facts = Some(facts);
        Ok(facts)
    }
}
