//! `denoise_align`: что встроенное совмещение шумодава решило на GPU (слой `denoise`, сессия 04, FR33).
//!
//! Пишется ПОСЛЕ забега (когда слот шага собран) на каждый шаг, где совмещение работало. Результат плиток отдаётся
//! как есть, без сводки по зонам: на кадр их 24 (сетка 6×4).

use std::fmt;

use serde::Serialize;
use serde::ser::{SerializeSeq, Serializer};

use super::vocab::{DenoiseAlignModel, DenoiseAlignStatus, DenoiseTileStatus};
use crate::record::CapacityExceeded;

/// Сколько плиток помещается в запись: сетка 6×4. Больше — явная ошибка сборки, а не обрезка.
pub const DENOISE_ALIGN_TILE_CAPACITY: usize = 24;

/// Результат одной плитки совмещения.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DenoiseAlignTile {
    pub status: DenoiseTileStatus,
    /// Сдвиг плитки `[x, y]`, пиксели плоскости.
    pub offset_px: [f32; 2],
    /// Коэффициент яркости плитки.
    pub gain: f32,
    /// Смещение яркости плитки.
    pub bias: f32,
}

impl DenoiseAlignTile {
    /// Пустая плитка для заполнения массива (в JSON не попадает: пишется только занятая часть).
    const EMPTY: Self = Self {
        status: DenoiseTileStatus::NoTextureTarget,
        offset_px: [0.0; 2],
        gain: 0.0,
        bias: 0.0,
    };
}

/// Плитки записи: ёмкость [`DENOISE_ALIGN_TILE_CAPACITY`] и занятая длина. Пишется как JSON-массив занятой части.
#[derive(Clone, Copy)]
pub struct DenoiseAlignTiles {
    len: usize,
    items: [DenoiseAlignTile; DENOISE_ALIGN_TILE_CAPACITY],
}

impl DenoiseAlignTiles {
    /// Копирует плитки; больше ёмкости — [`CapacityExceeded`] (обрезки нет).
    pub fn new(tiles: &[DenoiseAlignTile]) -> Result<Self, CapacityExceeded> {
        if tiles.len() > DENOISE_ALIGN_TILE_CAPACITY {
            return Err(CapacityExceeded {
                capacity: DENOISE_ALIGN_TILE_CAPACITY,
                requested: tiles.len(),
            });
        }
        let mut items = [DenoiseAlignTile::EMPTY; DENOISE_ALIGN_TILE_CAPACITY];
        items[..tiles.len()].copy_from_slice(tiles);
        Ok(Self {
            len: tiles.len(),
            items,
        })
    }

    /// Собирает плитки из итератора прямо в массив записи, без промежуточной кучи (горячий путь журнала: запись
    /// строится на каждом кадре). Больше ёмкости — [`CapacityExceeded`] (обрезки нет), `requested` — сколько плиток
    /// отдал итератор.
    pub fn from_tiles(tiles: impl IntoIterator<Item = DenoiseAlignTile>) -> Result<Self, CapacityExceeded> {
        let mut items = [DenoiseAlignTile::EMPTY; DENOISE_ALIGN_TILE_CAPACITY];
        let mut len = 0;
        let mut requested = 0;
        for tile in tiles {
            if let Some(slot) = items.get_mut(len) {
                *slot = tile;
                len += 1;
            }
            requested += 1;
        }
        if requested > DENOISE_ALIGN_TILE_CAPACITY {
            return Err(CapacityExceeded {
                capacity: DENOISE_ALIGN_TILE_CAPACITY,
                requested,
            });
        }
        Ok(Self { len, items })
    }

    /// Занятая часть.
    pub fn as_slice(&self) -> &[DenoiseAlignTile] {
        &self.items[..self.len]
    }
}

/// Равенство по занятой части: хвост за длиной значения не имеет.
impl PartialEq for DenoiseAlignTiles {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl fmt::Debug for DenoiseAlignTiles {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_list().entries(self.as_slice()).finish()
    }
}

impl Serialize for DenoiseAlignTiles {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.len))?;
        for tile in self.as_slice() {
            sequence.serialize_element(tile)?;
        }
        sequence.end()
    }
}

/// Запись `denoise_align`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DenoiseAlignRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Слот кольца шагов.
    pub slot: u32,
    pub status: DenoiseAlignStatus,
    pub model: DenoiseAlignModel,
    /// Плиток, годных для решения.
    pub usable_tiles: u32,
    /// Плиток, согласных с принятым решением.
    pub inlier_tiles: u32,
    /// Плиток, на которых пробовали совмещение.
    pub attempted_tiles: u32,
    /// Сколько согласных плиток требовалось.
    pub required_inliers: u32,
    /// Разброс согласных плиток вокруг общего переноса, пиксели плоскости.
    pub residual_px: f32,
    /// Ожидаемая ошибка ответа у оптической оси, пиксели плоскости.
    pub expected_error_px: f32,
    /// Мягкая пересборка опоры на этом кадре.
    pub soft_rebase: bool,
    /// Кадр повышен до ключевого.
    pub promoted_keyframe: bool,
    /// F-отношение, по которому решатель в последнем раунде выбрал между аффинной моделью и гомографией (порог — в
    /// `header.settings.denoise_model_f_threshold`); `null` — не считалось. Это разбор решения, а не вход.
    pub model_f_ratio: Option<f32>,
    /// Невзвешенная сумма квадратов остатков гомографии по согласным плиткам, px²; `null` вместе с `model_f_ratio`.
    pub model_rss_perspective: Option<f32>,
    /// Матрица 3×3 перевода кадра в опорный (по строкам).
    pub frame_to_anchor: [[f32; 3]; 3],
    /// Сетка плиток `[колонки, строки]`.
    pub tile_grid: [u32; 2],
    /// Результаты плиток; поля нет, если копию плиток не снимали.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tiles: Option<DenoiseAlignTiles>,
}
