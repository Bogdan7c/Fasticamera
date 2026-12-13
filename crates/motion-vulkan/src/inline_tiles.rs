//! Результат КАЖДОЙ плитки Лукаса–Канаде встроенного совмещения «как есть» (flight-recorder 04, решение владельца FR33):
//! статус, сдвиг, усиление и смещение яркости плитки — то, что `tile_align_lk.comp` записал в `TileGpuResult`, до того как
//! GPU-решатель сложил плитки в одну гомографию (её итог — [`InlineAlignDiagnostics`](crate::InlineAlignDiagnostics)).
//!
//! # Только для журнала
//! Копия результатов плиток в буфер, который читает CPU, — РАБОТА ТОЛЬКО ДЛЯ ЖУРНАЛА: буферы выделяет взвод слоя
//! ([`InlineAlignmentSession::prepare_tile_results`](crate::InlineAlignmentSession)), копия записывается в командный
//! буфер лишь по просьбе слота ([`InlineAlignmentSession::request_tile_results`](crate::InlineAlignmentSession)); без
//! просьбы — ни команды, ни чтения. Алгоритм совмещения от неё не зависит и от её отказа не страдает (E10).
//!
//! # Координаты
//! Сдвиг плитки — ДОБАВКА К ПРЕДСКАЗАНИЮ гироскопа (`seed`, гомография, с которой стартует спуск), а не абсолютный
//! сдвиг: итоговое движение плитки = предсказание + `offset_px`. Единицы — пиксели уровня 0 пирамиды (мозаика превью
//! `cw*2 × ch*2`); знак — как у гомографии «кадр → опора». Для плиток без результата (нет текстуры, вышла за кадр и
//! подобных) значения сдвига/усиления — то, что шейдер успел записать до отказа: смотреть на них стоит только у
//! статусов [`InlineTileStatus::Converged`] и [`InlineTileStatus::NotConverged`].

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};

use crate::error::MotionVulkanError;
use crate::inline_uniforms::INLINE_MAX_TILES;
use crate::uniforms::{
    STATUS_CONVERGED, STATUS_DEGENERATE, STATUS_DIVERGED, STATUS_LEFT_THE_FRAME, STATUS_NO_TEXTURE_REFERENCE,
    STATUS_NO_TEXTURE_TARGET, STATUS_NOT_CONVERGED, TILE_RESULT_BYTES,
};

/// Итог спуска Лукаса–Канаде одной плитки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InlineTileStatus {
    /// Спуск сошёлся: сдвиг плитки надёжен.
    Converged,
    /// Не сошёлся за отведённые итерации.
    NotConverged,
    /// Вырожденная система (нет градиента по одной из осей).
    Degenerate,
    /// Спуск разошёлся.
    Diverged,
    /// Плитка вышла за кадр при сдвиге.
    LeftTheFrame,
    /// В кадре (цели) плитка без текстуры.
    NoTextureTarget,
    /// В опоре (референсе) плитка без текстуры.
    NoTextureReference,
}

impl InlineTileStatus {
    /// Код шейдера → статус. Неизвестный код — `Diverged`, как у декодера CPU-пути (плитка не принимается).
    pub(crate) const fn from_gpu_code(code: u32) -> Self {
        match code {
            STATUS_CONVERGED => Self::Converged,
            STATUS_NOT_CONVERGED => Self::NotConverged,
            STATUS_DEGENERATE => Self::Degenerate,
            STATUS_LEFT_THE_FRAME => Self::LeftTheFrame,
            STATUS_NO_TEXTURE_TARGET => Self::NoTextureTarget,
            STATUS_NO_TEXTURE_REFERENCE => Self::NoTextureReference,
            STATUS_DIVERGED => Self::Diverged,
            _ => Self::Diverged,
        }
    }

    /// Имя в журнале (`snake_case`).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Converged => "converged",
            Self::NotConverged => "not_converged",
            Self::Degenerate => "degenerate",
            Self::Diverged => "diverged",
            Self::LeftTheFrame => "left_the_frame",
            Self::NoTextureTarget => "no_texture_target",
            Self::NoTextureReference => "no_texture_reference",
        }
    }
}

/// Результат одной плитки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InlineTileResult {
    /// Итог спуска.
    pub status: InlineTileStatus,
    /// Добавка к предсказанию гироскопа `[x, y]`, пиксели уровня 0 пирамиды.
    pub offset_px: [f32; 2],
    /// Усиление яркости плитки (1 — яркость не менялась).
    pub gain: f32,
    /// Смещение яркости плитки.
    pub bias: f32,
}

impl InlineTileResult {
    const EMPTY: Self = Self {
        status: InlineTileStatus::Diverged,
        offset_px: [0.0; 2],
        gain: 0.0,
        bias: 0.0,
    };
}

/// Результаты всех плиток кадра: сетка плиток и записи по строкам (`row * columns + column`). Фиксированный размер без
/// выделения памяти (`Copy`): годится для записи журнала.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InlineTileResults {
    columns: u32,
    rows: u32,
    tiles: [InlineTileResult; INLINE_MAX_TILES],
}

impl InlineTileResults {
    /// Сетка плиток `(колонок, строк)`.
    pub const fn grid(&self) -> (u32, u32) {
        (self.columns, self.rows)
    }

    /// Результаты плиток по строкам; длина — `колонок × строк`.
    pub fn tiles(&self) -> &[InlineTileResult] {
        &self.tiles[..(self.columns * self.rows) as usize]
    }

    /// Декодирует `columns × rows` записей `TileGpuResult` из сырых байт (std430, 32 байта на плитку).
    pub(crate) fn decode(bytes: &[u8], columns: u32, rows: u32) -> Result<Self, MotionVulkanError> {
        let count = (columns as usize) * (rows as usize);
        if count == 0 || count > INLINE_MAX_TILES || bytes.len() < count * TILE_RESULT_BYTES {
            return Err(MotionVulkanError::InvalidInputLayout {
                what: format!(
                    "результаты плиток: сетка {columns}×{rows} при {} байтах (нужно ≤ {INLINE_MAX_TILES} плиток, {} байт)",
                    bytes.len(),
                    count * TILE_RESULT_BYTES
                ),
            });
        }
        let word = |tile: usize, offset: usize| -> [u8; 4] {
            let start = tile * TILE_RESULT_BYTES + offset;
            bytes[start..start + 4].try_into().unwrap_or([0; 4])
        };
        let mut tiles = [InlineTileResult::EMPTY; INLINE_MAX_TILES];
        for (index, entry) in tiles.iter_mut().enumerate().take(count) {
            // Раскладка `TileGpuResult`: offset_x, offset_y, gain, bias, ramp_x, ramp_y, target_info, status.
            *entry = InlineTileResult {
                status: InlineTileStatus::from_gpu_code(u32::from_le_bytes(word(index, 28))),
                offset_px: [f32::from_le_bytes(word(index, 0)), f32::from_le_bytes(word(index, 4))],
                gain: f32::from_le_bytes(word(index, 8)),
                bias: f32::from_le_bytes(word(index, 12)),
            };
        }
        Ok(Self { columns, rows, tiles })
    }
}

/// Состояние копии результатов плиток ОДНОГО слота кадра: просьба, заранее выделенный буфер для чтения хостом, сетка
/// записанной, ещё не прочитанной копии и отказ последней записи.
///
/// Жизнь: [`Self::prepare`] (при взводе слоя журнала, НЕ внутри записи кадра) → [`Self::request`] → ближайшая запись
/// совмещения слота забирает просьбу ([`Self::take_request`]) и дописывает копию ([`Self::record_copy`]) → после fence
/// [`Self::take`] отдаёт плитки один раз. Просьба одноразовая: следующая запись без новой просьбы копии не делает.
///
/// Копия — работа ТОЛЬКО для журнала (E10): её отказ не отказ совмещения. [`Self::record_copy`] не возвращает ошибку
/// записи наверх, а сохраняет её ([`Self::take_failure`]): кадр остаётся совмещённым, просто без плиток.
#[derive(Default)]
pub(crate) struct SlotTileCopy {
    requested: bool,
    buffer: Option<HostBuffer>,
    pending_grid: Option<(u32, u32)>,
    /// Отказ последней записи копии (ждёт, пока журнал его заберёт).
    failure: Option<MotionVulkanError>,
}

impl SlotTileCopy {
    /// Выделяет буфер копии (идемпотентно). Вызывается при взводе слоя журнала, а не из записи кадра.
    pub(crate) fn prepare(&mut self, context: &GpuContext) -> Result<(), MotionVulkanError> {
        if self.buffer.is_none() {
            self.buffer = Some(HostBuffer::new(
                context,
                (INLINE_MAX_TILES * TILE_RESULT_BYTES) as u64,
                HostBufferUsage::ReadWriteStorage,
            )?);
        }
        Ok(())
    }

    /// Просит скопировать результаты плиток на ближайшей записи совмещения этого слота.
    pub(crate) fn request(&mut self) {
        self.requested = true;
    }

    /// Начало записи совмещения: забирает просьбу (одноразовую) и снимает несобранную копию и отказ прошлого кадра слота.
    pub(crate) fn take_request(&mut self) -> bool {
        self.pending_grid = None;
        self.failure = None;
        std::mem::take(&mut self.requested)
    }

    /// Дописывает в командный буфер копию первых `columns × rows` результатов плиток в подготовленный буфер. Вызывать
    /// только если [`Self::take_request`] вернул `true`. Отказ (буфер не подготовлен, проверка границ, Vulkan) НЕ
    /// возвращается: он сохраняется для [`Self::take_failure`], а копия считается не снятой. Все проверки идут ДО записи
    /// команд (`record_copy_prefix_to_host`), поэтому при отказе командный буфер не тронут. Ожидание чтения
    /// ([`Self::take`]) появляется только после того, как копия записана.
    pub(crate) fn record_copy(
        &mut self,
        command_buffer: vk::CommandBuffer,
        tile_results: &DeviceBuffer,
        grid: (u32, u32),
        slot: usize,
    ) {
        let recorded = match self.buffer.as_ref() {
            None => Err(MotionVulkanError::TileCopyNotPrepared { slot }),
            Some(buffer) => {
                let bytes = (grid.0 as usize) * (grid.1 as usize) * TILE_RESULT_BYTES;
                tile_results
                    .record_copy_prefix_to_host(command_buffer, buffer, bytes as u64)
                    .map_err(MotionVulkanError::from)
            }
        };
        match recorded {
            Ok(()) => self.pending_grid = Some(grid),
            Err(error) => self.failure = Some(error),
        }
    }

    /// Отказ последней записи копии (отдаётся один раз); `None` — отказа не было.
    pub(crate) fn take_failure(&mut self) -> Option<MotionVulkanError> {
        self.failure.take()
    }

    /// Записана ли копия, которую ещё не прочитали.
    pub(crate) fn is_pending(&self) -> bool {
        self.pending_grid.is_some()
    }

    /// Результаты плиток записанной копии (ПОСЛЕ fence слота); копия отдаётся один раз. `None` — копии не было: её не
    /// просили, запись не дошла до плиток (нет опоры, кадр-опора), копия не снялась или откат отправки её снял.
    pub(crate) fn take(&mut self) -> Result<Option<InlineTileResults>, MotionVulkanError> {
        let (Some((columns, rows)), Some(buffer)) = (self.pending_grid, self.buffer.as_ref()) else {
            return Ok(None);
        };
        let bytes = buffer.read_bytes(0, (columns as usize) * (rows as usize) * TILE_RESULT_BYTES)?;
        let results = InlineTileResults::decode(&bytes, columns, rows)?;
        self.pending_grid = None;
        Ok(Some(results))
    }

    /// Копия, просьба и отказ сняты (откат отправки, кадр-опора): ничего не будет прочитано.
    pub(crate) fn clear(&mut self) {
        self.requested = false;
        self.pending_grid = None;
        self.failure = None;
    }

    /// Выделенный буфер копии (0 — копию ещё не готовили).
    pub(crate) fn memory_bytes(&self) -> u64 {
        self.buffer.as_ref().map_or(0, HostBuffer::size_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Запись `TileGpuResult`: сдвиг, усиление, смещение, статус (остальные поля — признаки, которые журнал не берёт).
    fn raw_tile(offset: (f32, f32), gain: f32, bias: f32, status: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        for value in [offset.0, offset.1, gain, bias, 0.5, 0.25, 7.0] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&status.to_le_bytes());
        bytes
    }

    #[test]
    fn every_shader_status_code_decodes_to_its_own_status_and_unknown_codes_count_as_diverged() {
        let expected = [
            (0, InlineTileStatus::Converged),
            (1, InlineTileStatus::NotConverged),
            (2, InlineTileStatus::Degenerate),
            (3, InlineTileStatus::Diverged),
            (4, InlineTileStatus::LeftTheFrame),
            (5, InlineTileStatus::NoTextureTarget),
            (6, InlineTileStatus::NoTextureReference),
            (7, InlineTileStatus::Diverged),
            (u32::MAX, InlineTileStatus::Diverged),
        ];
        for (code, status) in expected {
            assert_eq!(InlineTileStatus::from_gpu_code(code), status, "код {code}");
        }
        let names: Vec<_> = expected[..7].iter().map(|(_, status)| status.name()).collect();
        assert_eq!(
            names,
            [
                "converged",
                "not_converged",
                "degenerate",
                "diverged",
                "left_the_frame",
                "no_texture_target",
                "no_texture_reference"
            ]
        );
    }

    #[test]
    fn decoding_reads_offset_gain_bias_and_status_of_each_tile_in_row_major_order() {
        let mut bytes = Vec::new();
        bytes.extend(raw_tile((1.5, -2.25), 1.1, 0.03, 0));
        bytes.extend(raw_tile((0.0, 0.0), 0.0, 0.0, 5));
        bytes.extend(raw_tile((-4.0, 8.0), 0.9, -0.5, 1));
        bytes.extend(raw_tile((0.125, 0.25), 1.0, 0.0, 4));
        bytes.extend(raw_tile((9.0, 9.0), 9.0, 9.0, 0)); // лишняя плитка за сеткой 2×2 не читается
        let results = InlineTileResults::decode(&bytes, 2, 2).unwrap();
        assert_eq!(results.grid(), (2, 2));
        assert_eq!(results.tiles().len(), 4);
        assert_eq!(
            results.tiles()[0],
            InlineTileResult {
                status: InlineTileStatus::Converged,
                offset_px: [1.5, -2.25],
                gain: 1.1,
                bias: 0.03
            }
        );
        assert_eq!(results.tiles()[1].status, InlineTileStatus::NoTextureTarget);
        assert_eq!(results.tiles()[2].status, InlineTileStatus::NotConverged);
        assert_eq!(results.tiles()[2].offset_px, [-4.0, 8.0]);
        assert_eq!(results.tiles()[3].status, InlineTileStatus::LeftTheFrame);
    }

    #[test]
    fn decoding_rejects_empty_oversized_or_truncated_grids() {
        let bytes = vec![0_u8; 64 * TILE_RESULT_BYTES];
        assert!(InlineTileResults::decode(&bytes, 0, 4).is_err(), "пустая сетка");
        assert!(
            InlineTileResults::decode(&bytes, 9, 8).is_err(),
            "72 плитки больше предела"
        );
        assert!(
            InlineTileResults::decode(&bytes[..10 * TILE_RESULT_BYTES], 6, 4).is_err(),
            "данных меньше сетки"
        );
        assert_eq!(
            InlineTileResults::decode(&bytes, 8, 8).unwrap().tiles().len(),
            64,
            "предел принимается"
        );
    }
}
