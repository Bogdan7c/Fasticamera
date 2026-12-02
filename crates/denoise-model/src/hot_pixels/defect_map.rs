//! Статическая карта дефектных пикселей сенсора (по замеру закрытого объектива в сессии 03).
//!
//! Хранит список координат `(x, y)` в координатах полезной области кадра и упаковывает их в
//! плотную битовую маску (`1 бит на пиксель`, 32 пикселя в слове `u32`) для быстрого чтения в GPU.

use camera_contract::geometry::PixelSize;
use serde::{Deserialize, Serialize};

/// Схема JSON-файла карты дефектных пикселей.
pub const DEFECT_MAP_SCHEMA: &str = "fasticamera.defect-map/1";

/// Ошибка чтения, сборки или упаковки карты дефектов.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DefectMapError {
    #[error("неподдерживаемая схема карты дефектов: `{found}`, ожидалась `{DEFECT_MAP_SCHEMA}`")]
    WrongSchema { found: String },
    #[error("недопустимый размер кадра карты дефектов: {width}×{height}")]
    InvalidFrameSize { width: u32, height: u32 },
    #[error("координата дефектного пикселя ({x}, {y}) выходит за пределы {width}×{height}")]
    CoordinateOutOfBounds { x: u32, y: u32, width: u32, height: u32 },
    #[error("карта дефектов снята для {expected_w}×{expected_h}, а кадр {actual_w}×{actual_h}")]
    ExtentMismatch {
        expected_w: u32,
        expected_h: u32,
        actual_w: u32,
        actual_h: u32,
    },
    #[error("разбор JSON карты дефектов: {0}")]
    Json(String),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DefectMapFile {
    schema: String,
    camera_id: String,
    width: u32,
    height: u32,
    defects: Vec<[u32; 2]>,
}

/// Статическая карта дефектных пикселей одной камеры и размера полезной области.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticDefectMap {
    camera_id: String,
    frame_size: PixelSize,
    /// Отсортированные по `(y, x)` уникальные координаты дефектных пикселей.
    defects: Vec<(u32, u32)>,
}

impl StaticDefectMap {
    /// Собрать карту с проверкой границ, сортировкой и удалением дубликатов.
    pub fn new(
        camera_id: impl Into<String>,
        frame_size: PixelSize,
        coords: impl IntoIterator<Item = (u32, u32)>,
    ) -> Result<Self, DefectMapError> {
        if frame_size.width == 0 || frame_size.height == 0 {
            return Err(DefectMapError::InvalidFrameSize {
                width: frame_size.width,
                height: frame_size.height,
            });
        }
        let mut defects = Vec::new();
        for (x, y) in coords {
            if x >= frame_size.width || y >= frame_size.height {
                return Err(DefectMapError::CoordinateOutOfBounds {
                    x,
                    y,
                    width: frame_size.width,
                    height: frame_size.height,
                });
            }
            defects.push((x, y));
        }
        defects.sort_unstable_by_key(|&(x, y)| (y, x));
        defects.dedup();
        Ok(Self {
            camera_id: camera_id.into(),
            frame_size,
            defects,
        })
    }

    /// Пустая карта заданного размера (дефектов нет).
    pub fn empty(camera_id: impl Into<String>, frame_size: PixelSize) -> Result<Self, DefectMapError> {
        Self::new(camera_id, frame_size, [])
    }

    /// Разобрать JSON формата `fasticamera.defect-map/1`.
    pub fn parse(json: &str) -> Result<Self, DefectMapError> {
        let file: DefectMapFile = serde_json::from_str(json).map_err(|err| DefectMapError::Json(err.to_string()))?;
        if file.schema != DEFECT_MAP_SCHEMA {
            return Err(DefectMapError::WrongSchema { found: file.schema });
        }
        Self::new(
            file.camera_id,
            PixelSize::new(file.width, file.height),
            file.defects.into_iter().map(|[x, y]| (x, y)),
        )
    }

    /// Сериализовать в JSON формата `fasticamera.defect-map/1`.
    pub fn to_json(&self) -> Result<String, DefectMapError> {
        let file = DefectMapFile {
            schema: DEFECT_MAP_SCHEMA.to_owned(),
            camera_id: self.camera_id.clone(),
            width: self.frame_size.width,
            height: self.frame_size.height,
            defects: self.defects.iter().map(|&(x, y)| [x, y]).collect(),
        };
        serde_json::to_string_pretty(&file).map_err(|err| DefectMapError::Json(err.to_string()))
    }

    pub fn camera_id(&self) -> &str {
        &self.camera_id
    }

    pub const fn frame_size(&self) -> PixelSize {
        self.frame_size
    }

    pub fn defects(&self) -> &[(u32, u32)] {
        &self.defects
    }

    pub fn is_empty(&self) -> bool {
        self.defects.is_empty()
    }

    /// Проверка, помечен ли пиксель `(x, y)` в карте (бинарным поиском по `(y, x)`).
    pub fn contains(&self, x: u32, y: u32) -> bool {
        self.defects.binary_search_by_key(&(y, x), |&(dx, dy)| (dy, dx)).is_ok()
    }

    /// Упаковать в плотную битовую маску `u32` (1 бит на пиксель, `idx = y * width + x`).
    /// Для пустой карты возвращает пустой вектор; при несовпадении размера — ошибку.
    pub fn pack_bitmask(&self, extent: PixelSize) -> Result<Vec<u32>, DefectMapError> {
        if extent != self.frame_size {
            return Err(DefectMapError::ExtentMismatch {
                expected_w: self.frame_size.width,
                expected_h: self.frame_size.height,
                actual_w: extent.width,
                actual_h: extent.height,
            });
        }
        if self.defects.is_empty() {
            return Ok(Vec::new());
        }
        let total = extent.pixel_count() as usize;
        let words = total.div_ceil(32);
        let mut mask = vec![0u32; words];
        let width = extent.width as usize;
        for &(x, y) in &self.defects {
            let idx = y as usize * width + x as usize;
            mask[idx >> 5] |= 1u32 << (idx & 31);
        }
        Ok(mask)
    }
}
