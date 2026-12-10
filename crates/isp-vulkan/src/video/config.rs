//! Конфигурация, окно кадрирования и диагностика видео-ISP [`super::VideoFastIsp`] (`16b`).

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::storage_image::StorageFormatPolicy;

use super::placement::DirectEncoderWrite;
use crate::lens_shading_map::LensShadingMapLimits;
use crate::look::LookLutLimits;
use crate::normalized_plane::CleanedCellImage;
use crate::quality::QualityError;

/// Режим цветового хвоста видео-ISP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoTailColorMode {
    /// Продуктовый путь `16b`: слитый `Hamilton–Adams 5×5 + LogShaper 3D-LUT 65³ DualCenterCorner`.
    #[default]
    DualLut65,
    /// Точный попиксельный хвост (для паритетных проверок `video_lut_parity` на `BenchScene::Probe`).
    Exact,
}

/// Умеет ли видео-ISP писать готовый кадр прямо в картинку кодера (собираются ли для этого отдельные пайплайны).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoEncoderWriteSupport {
    /// Только выходная картинка цепочки (перенос в кодер делает растровый проход). Работает на любом устройстве.
    #[default]
    PreviewOnly,
    /// Дополнительно собираются пайплайны с записью без формата в картинку кодера. Требует
    /// `shaderStorageImageWriteWithoutFormat` на устройстве: вызывающий включает вариант только при ней.
    Direct,
    /// Как [`Self::Direct`], но превью для экрана вдвое меньше по каждой стороне (среднее ячейки 2×2), а собственная
    /// полноразмерная картинка при прямой записи обычно НЕ пишется. Читатели полного кадра (фото во время записи)
    /// заказывают её у шага заранее ([`super::FullPictureRequest::Requested`]): для этого собирается ВТОРОЙ набор прямых
    /// пайплайнов с полной картинкой, и шаг с фото остаётся прямой записью без прохода переноса.
    DirectWithHalfPreview,
}

impl VideoEncoderWriteSupport {
    /// Собираются ли пайплайны прямой записи.
    pub const fn builds_direct_pipelines(self) -> bool {
        !matches!(self, Self::PreviewOnly)
    }

    /// Размер превью, которое пишет прямой шаг (`None` — прямых шагов нет).
    pub const fn direct_preview(self) -> Option<VideoPreviewScale> {
        match self {
            Self::PreviewOnly => None,
            Self::Direct => Some(VideoPreviewScale::Full),
            Self::DirectWithHalfPreview => Some(VideoPreviewScale::Half),
        }
    }
}

/// Размер превью («картинки для показа»), которое пишет прямой шаг, относительно кадра файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoPreviewScale {
    /// Размер кадра файла: превью совпадает с собственной картинкой цепочки (читают и экран, и фото/дубль).
    #[default]
    Full,
    /// Вдвое меньше по каждой стороне: одно значение на ячейку 2×2.
    Half,
}

/// Какую картинку цепочки записал кадр (по ней владелец цепочки знает, что показывать и какой кадр лежит полностью).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPictureWritten {
    /// Записана собственная полноразмерная картинка (обычный шаг или прямой с полным превью): она же — «для показа».
    FullOutput,
    /// Записано только вдвое меньшее превью; полноразмерная картинка осталась с прошлого кадра.
    HalfPreviewOnly,
}

/// Настройки создания [`super::VideoFastIsp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFastIspConfig {
    /// Число слотов кадров в полёте (`>= 1`).
    pub frame_slots: usize,
    /// Целевой размер выходного кадра (чётный, >= 4×4; например `3840×2160` или `1920×1080`).
    pub target_extent: vk::Extent2D,
    /// Цветовой хвост (продуктовый `DualLut65` или эталонный `Exact`).
    pub color_mode: VideoTailColorMode,
    /// Политика формата выходной картинки (по умолчанию 10 бит `A2B10G10R10_UNORM`).
    pub format_policy: StorageFormatPolicy,
    /// Ограничения буфера карты виньетирования.
    pub lens_shading_limits: LensShadingMapLimits,
    /// Ограничения таблицы вида.
    pub look_lut_limits: LookLutLimits,
    /// Собирать ли пайплайны прямой записи в картинку кодера (по умолчанию нет).
    pub encoder_write: VideoEncoderWriteSupport,
}

impl VideoFastIspConfig {
    /// Настройки продуктового видео-ISP для целевого размера `target_extent`.
    pub fn product(frame_slots: usize, target_extent: vk::Extent2D) -> Self {
        Self {
            frame_slots,
            target_extent,
            color_mode: VideoTailColorMode::DualLut65,
            format_policy: StorageFormatPolicy::PreferTenBitUnorm,
            lens_shading_limits: LensShadingMapLimits::default(),
            look_lut_limits: LookLutLimits::default(),
            encoder_write: VideoEncoderWriteSupport::PreviewOnly,
        }
    }

    /// Та же настройка с выбранной поддержкой прямой записи в картинку кодера.
    #[must_use]
    pub fn with_encoder_write(mut self, encoder_write: VideoEncoderWriteSupport) -> Self {
        self.encoder_write = encoder_write;
        self
    }

    /// Проверяет корректность конфигурации до выделения ресурсов GPU.
    pub fn validate(&self) -> Result<(), QualityError> {
        if self.frame_slots == 0 {
            return Err(QualityError::InvalidConfig {
                what: "video_fast_isp: frame_slots должно быть > 0".to_owned(),
            });
        }
        if self.target_extent.width < 4
            || self.target_extent.height < 4
            || !self.target_extent.width.is_multiple_of(2)
            || !self.target_extent.height.is_multiple_of(2)
        {
            return Err(QualityError::InvalidConfig {
                what: format!(
                    "video_fast_isp: target_extent должен быть чётным и >= 4×4, получено {}×{}",
                    self.target_extent.width, self.target_extent.height
                ),
            });
        }
        self.lens_shading_limits
            .validate()
            .map_err(|e| QualityError::InvalidConfig {
                what: format!("lens_shading_limits: {e}"),
            })?;
        self.look_lut_limits
            .validate()
            .map_err(|e| QualityError::InvalidConfig {
                what: format!("look_lut_limits: {e}"),
            })?;
        Ok(())
    }
}

/// Куда, кроме выходной картинки цепочки, записывается кадр этого прохода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoEncoderOutput {
    /// Только выходная картинка цепочки ([`super::VideoOutputImage`]): кадр в кодер идёт отдельным проходом переноса.
    NotRequested,
    /// Тот же проход пишет готовый кадр ещё и прямо в картинку swapchain кодера (`EncoderDirectImage`): переноса нет.
    /// Размер картинки равен окну кадра файла внутри выхода цепочки ([`DirectEncoderWrite::placement`]); барьеры
    /// раскладки записывает сам проход. Вторая картинка (`duplicate`) получает те же пиксели для дубля кадра.
    DirectImage(DirectEncoderWrite),
}

/// Геометрия вырезки выходного кадра внутри `CleanedCellImage` и виртуальной `valid_area` для карты виньетирования.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoRecordWindow {
    /// Размер `valid_area` (в пикселях мозаики), под который строится карта виньетирования.
    pub valid_area_size: PixelSize,
    /// Позиция левого верхнего выходного пикселя в `valid_area` (чётная `>= 0`).
    pub output_origin_in_valid: vk::Offset2D,
    /// Смещение левого верхнего угла выходного окна внутри `CleanedCellImage` в ячейках `2×2` (запас стабилизации).
    pub cell_crop_offset: vk::Offset2D,
}

/// Режим проверки окна видеозаписи: без варпа или с произвольной 2D-сеткой варпа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WarpWindowMode {
    Unwarped,
    Warped,
}

impl VideoRecordWindow {
    /// Проверяет согласованность координат с `target_extent` и входной `CleanedCellImage`.
    pub(crate) fn validate(
        &self,
        target_extent: vk::Extent2D,
        cell_image: CleanedCellImage<'_>,
        warp_mode: WarpWindowMode,
    ) -> Result<(), QualityError> {
        if self.output_origin_in_valid.x < 0
            || self.output_origin_in_valid.y < 0
            || self.output_origin_in_valid.x % 2 != 0
            || self.output_origin_in_valid.y % 2 != 0
        {
            return Err(QualityError::InvalidInput {
                what: format!(
                    "недопустимый output_origin_in_valid ({}, {})",
                    self.output_origin_in_valid.x, self.output_origin_in_valid.y
                ),
            });
        }
        if self.cell_crop_offset.x < 0 || self.cell_crop_offset.y < 0 {
            return Err(QualityError::InvalidInput {
                what: format!(
                    "отрицательный cell_crop_offset ({}, {})",
                    self.cell_crop_offset.x, self.cell_crop_offset.y
                ),
            });
        }
        let clean_cells = CleanedCellImage::cell_extent(cell_image.mosaic_extent());
        if clean_cells.width == 0 || clean_cells.height == 0 {
            return Err(QualityError::InvalidInput {
                what: "пустая CleanedCellImage".to_owned(),
            });
        }
        if warp_mode == WarpWindowMode::Unwarped {
            let out_cells = vk::Extent2D {
                width: target_extent.width / 2,
                height: target_extent.height / 2,
            };
            let crop_x = u32::try_from(self.cell_crop_offset.x).unwrap_or(u32::MAX);
            let crop_y = u32::try_from(self.cell_crop_offset.y).unwrap_or(u32::MAX);
            if crop_x.saturating_add(out_cells.width) > clean_cells.width
                || crop_y.saturating_add(out_cells.height) > clean_cells.height
            {
                return Err(QualityError::InvalidInput {
                    what: format!(
                        "выходная сетка {}×{} со смещением ({crop_x}, {crop_y}) выходит за CleanedCellImage {}×{}",
                        out_cells.width, out_cells.height, clean_cells.width, clean_cells.height
                    ),
                });
            }
            let ox = u32::try_from(self.output_origin_in_valid.x).unwrap_or(u32::MAX);
            let oy = u32::try_from(self.output_origin_in_valid.y).unwrap_or(u32::MAX);
            if ox.saturating_add(target_extent.width) > self.valid_area_size.width
                || oy.saturating_add(target_extent.height) > self.valid_area_size.height
            {
                return Err(QualityError::InvalidInput {
                    what: format!(
                        "окно {}×{} + ({ox}, {oy}) выходит за valid_area {}×{}",
                        target_extent.width,
                        target_extent.height,
                        self.valid_area_size.width,
                        self.valid_area_size.height
                    ),
                });
            }
        }
        Ok(())
    }
}

/// Итог записи одного кадра в [`super::VideoFastIsp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoRecordReport {
    /// Перепекалась ли 3D-LUT в этом кадре.
    pub baked_lut: bool,
    /// Какую картинку цепочки записал этот кадр.
    pub written: VideoPictureWritten,
}

/// Времена GPU одного записанного кадра видео-ISP, мс.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoPassTimes {
    /// Время выпечки 3D-LUT (`0.0`, если кэш сработал).
    pub lut_bake_ms: f64,
    /// Время слитого прохода `HA 5×5 + Dual 3D-LUT` (или точного хвоста).
    pub tail_ms: f64,
    /// Суммарное время GPU видео-ISP в этом слоте.
    pub total_ms: f64,
}

/// Результат чтения таймстемпов GPU после завершения fence слота.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VideoTimingCollect {
    /// В этот слот видеокадр ещё не записывался.
    NotRecorded,
    /// Запросы GPU ещё не готовы.
    NotReady,
    /// Прочитанные времена проходов.
    Ready(VideoPassTimes),
}
