//! Поле обработки видео: сколько сенсора нужно обработать (шумодав + передний проход ISP), чтобы файл
//! выглядел так же, как при обработке всего сенсора (сессия `11a`, пакет `P1`).
//!
//! # Откуда берётся поле
//! Кадр файла — это **окно**: вписанный в полезную область прямоугольник нужного соотношения сторон, делённый на
//! базовый кроп режима ([`StabilizerConfig::base_crop_scale`]; окно считает `warp_grid`, формулы здесь те же:
//! [`resolve_horizon_crop`]). Окно двигает и кренит стабилизатор, а [`crate::BoundsLimiter`] гарантирует, что оно
//! не выйдет за область, которую стабилизатору разрешили (`VideoStabilizer::set_active_source_rect`). Значит, всё
//! сверх «окно + то, куда окну разрешено сдвинуться» обрабатывать незачем, и поле режима такое:
//!
//! * **без стабилизации** — само окно 1.0× (поле и есть окно) плюс защитная кайма;
//! * **`Standard` / `Action`** — окно плюс запас, который даёт кроп режима: сколько сенсорных пикселей кроп
//!   отнимает с каждой стороны окна по ширине (`(вписанное − окно) / 2`), столько же окну разрешено ходить и
//!   по высоте. Ширина поля у 4:3-сенсора и так равна ширине сенсора; сокращается только высота;
//! * **`Horizon` с `Leveling`** (4K) — весь сенсор: окно должно крениться на десятки градусов и при этом сдвигаться;
//! * **`Horizon` с `Full360Lock`** (1080p/720p) — квадрат со стороной в короткую сторону сенсора: окно крутится на
//!   любой угол, а описанная окружность его диагонали вписана ровно в такой квадрат.
//!
//! Защитная кайма ([`WINDOW_GUARD_CELLS`]) — это сдвиг окна у калиброванной оптической оси объектива при зуме
//! (у основной камеры до `22` px по вертикали) и опорные точки фильтров у края окна.
//!
//! # Зачем ещё размер окна
//! В `1080p`/`720p` поле уменьшается **до шумодава**: во сколько раз — это «сколько пикселей сенсора приходится на
//! один пиксель файла в окне» ([`ProcessingField::sensor_px_per_file_px`]). Так окно после уменьшения лежит ровно
//! 1:1 к файлу: апскейла там, где его не было, не появляется.

use camera_contract::geometry::{PixelRect, PixelSize};
use video_contract::{HorizonBehavior, StabilizationMode, StabilizationSettings};

use crate::config::{HorizonLevelingCropPolicy, StabilizationConfigError, StabilizerConfig, StabilizerConfigSpec};
use crate::framing::FramingPolicy;
use crate::stabilizer::frame_policy::{effective_horizon_behavior_of, resolve_horizon_crop};

/// Защитная кайма вокруг окна, ячеек `2×2` с каждой стороны (`16` ячеек = `32` px).
///
/// Окно при цифровом зуме сдвигается к оптической оси объектива: у основной камеры OnePlus 11 ось выше центра
/// на `≈ 21` px, у ширика — на `≈ 5` px по вертикали (по горизонтали окно и так занимает всю ширину поля).
/// Кайма покрывает этот сдвиг с двукратным запасом и оставляет опорным точкам фильтров ISP настоящие данные
/// вместо «растянутого» края.
pub const WINDOW_GUARD_CELLS: u32 = 16;

/// Какой режим стабилизации задаёт поле: ровно то, что нужно знать о нём без живого стабилизатора.
///
/// Поле считается ДО запуска стабилизатора (цепочку взводят раньше), поэтому запрос — отдельный маленький тип, а
/// не конфигурация стабилизатора. Он обязан совпадать с тем, что подаётся в стабилизатор (режим, горизонт,
/// политика кропа); всё остальное (кропы режимов, запас у края сенсора) в продукте — умолчания.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessingFieldRequest {
    /// Режим стабилизации ролика.
    pub mode: StabilizationMode,
    /// Удержание горизонта (`Disabled` для всех режимов, кроме `Horizon`).
    pub horizon_behavior: HorizonBehavior,
    /// Политика кропа 4K Leveling.
    pub leveling_crop_policy: HorizonLevelingCropPolicy,
    /// Кадрировка окна `1.0×`: полный угол обзора или «точка в точку» (`4K` на `50/60 к/с`).
    pub framing: FramingPolicy,
}

impl ProcessingFieldRequest {
    /// Без стабилизации: поле — окно 1.0×.
    pub const UNSTABILIZED: Self = Self {
        mode: StabilizationMode::Off,
        horizon_behavior: HorizonBehavior::Disabled,
        leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        framing: FramingPolicy::FullFieldOfView,
    };

    /// Поле обработки для полезной области `valid_size` и кадра цепочки `output_extent`.
    ///
    /// # Errors
    /// Возвращает ошибку конфигурации стабилизатора, если запрос не собирается в корректную конфигурацию
    /// (для режимов продукта этого не бывает; ошибка значит дефект запроса, а не сенсора).
    pub fn resolve(
        self,
        valid_size: PixelSize,
        output_extent: PixelSize,
    ) -> Result<ProcessingField, StabilizationConfigError> {
        let config = StabilizerConfig::new(StabilizerConfigSpec {
            settings: StabilizationSettings {
                mode: self.mode,
                ..StabilizationSettings::default()
            },
            horizon_behavior: self.horizon_behavior,
            horizon_leveling_crop_policy: self.leveling_crop_policy,
            framing: self.framing,
            ..StabilizerConfigSpec::default()
        })?;
        Ok(config.processing_field(valid_size, output_extent))
    }

    /// Поле обработки для окна, приближенного цифровым зумом в `zoom` раз (`>= 1.0`): окно `zoom` раз уже, запас режима
    /// (ход окна стабилизатора) остаётся прежним в пикселях сенсора. Поле НЕ шире поля при `1.0×` ([`Self::resolve`]).
    ///
    /// Нужно «чёткому» плану зума (сессия `11a`, пакет `P1b`): на покое зума обрабатывается только область вокруг
    /// приближенного окна, и её можно читать почти 1:1 к файлу вместо растянутого широкого поля.
    ///
    /// # Errors
    /// Те же, что у [`Self::resolve`].
    pub fn resolve_zoomed(
        self,
        valid_size: PixelSize,
        output_extent: PixelSize,
        zoom: f64,
    ) -> Result<ProcessingField, StabilizationConfigError> {
        let config = StabilizerConfig::new(StabilizerConfigSpec {
            settings: StabilizationSettings {
                mode: self.mode,
                ..StabilizationSettings::default()
            },
            horizon_behavior: self.horizon_behavior,
            horizon_leveling_crop_policy: self.leveling_crop_policy,
            framing: self.framing,
            ..StabilizerConfigSpec::default()
        })?;
        Ok(config.processing_field_zoomed(valid_size, output_extent, zoom))
    }
}

/// Поле обработки: центрированный прямоугольник сенсора, который нужно обработать, и размер окна внутри него.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessingField {
    /// Размер поля в пикселях сенсора (чётный, не больше полезной области). Центр совпадает с центром области.
    size: PixelSize,
    /// Ширина окна файла (1.0×, без авто-зума) в пикселях сенсора.
    window_width_px: u32,
}

impl ProcessingField {
    /// Всё поле — вся полезная область (безопасный запасной вариант, когда запрос не удалось разрешить).
    #[must_use]
    pub fn whole_area(valid_size: PixelSize, output_extent: PixelSize) -> Self {
        let (window_width, _) = inscribed_window_px(valid_size, output_extent);
        Self {
            size: even_down(valid_size),
            window_width_px: round_px(window_width),
        }
    }

    /// Размер поля в пикселях сенсора.
    #[must_use]
    pub const fn size(self) -> PixelSize {
        self.size
    }

    /// Ширина окна файла (1.0×) в пикселях сенсора.
    #[must_use]
    pub const fn window_width_px(self) -> u32 {
        self.window_width_px
    }

    /// Во сколько раз окно файла крупнее файла: пикселей сенсора на один пиксель файла (`> 1` — окно надо уменьшать).
    #[must_use]
    pub fn sensor_px_per_file_px(self, output_extent: PixelSize) -> f64 {
        f64::from(self.window_width_px) / f64::from(output_extent.width.max(1))
    }

    /// Поле, расширенное на `extra_cells` ячеек `2×2` с каждой стороны, но не больше `valid_size`.
    ///
    /// Нужно ручке пробы (`video_probe.stab_margin_cells`): продуктовое поле она только увеличивает.
    #[must_use]
    pub fn grown_by_cells(self, extra_cells: (u32, u32), valid_size: PixelSize) -> Self {
        let width = self.size.width.saturating_add(extra_cells.0.saturating_mul(4));
        let height = self.size.height.saturating_add(extra_cells.1.saturating_mul(4));
        Self {
            size: even_down(PixelSize::new(
                width.min(valid_size.width),
                height.min(valid_size.height),
            )),
            window_width_px: self.window_width_px,
        }
    }

    /// Прямоугольник поля в координатах буфера: по центру полезной области, края выровнены по ячейке `2×2`.
    #[must_use]
    pub fn centered_rect_in(self, valid_area: PixelRect) -> PixelRect {
        let width = self.size.width.min(valid_area.size.width);
        let height = self.size.height.min(valid_area.size.height);
        PixelRect {
            left: valid_area.left + (((valid_area.size.width - width) / 2) & !1),
            top: valid_area.top + (((valid_area.size.height - height) / 2) & !1),
            size: PixelSize::new(width, height),
        }
    }
}

impl StabilizerConfig {
    /// Поле обработки, которое нужно этой конфигурации стабилизатора при полезной области `valid_size` и кадре
    /// цепочки `output_extent` (см. описание модуля).
    #[must_use]
    pub fn processing_field(&self, valid_size: PixelSize, output_extent: PixelSize) -> ProcessingField {
        self.processing_field_zoomed(valid_size, output_extent, 1.0)
    }

    /// То же при окне, приближенном цифровым зумом в `zoom` раз (`< 1.0` считается как `1.0`): окно уже в `zoom` раз,
    /// запас хода окна режима остаётся прежним в пикселях сенсора, каймы — прежние.
    #[must_use]
    pub fn processing_field_zoomed(
        &self,
        valid_size: PixelSize,
        output_extent: PixelSize,
        zoom: f64,
    ) -> ProcessingField {
        let zoom = if zoom.is_finite() { zoom.max(1.0) } else { 1.0 };
        let (inscribed_width, inscribed_height) = inscribed_window_px(valid_size, output_extent);
        let guard_px = f64::from(WINDOW_GUARD_CELLS) * 2.0;
        let unstabilized_guard_px = f64::from(self.framing().unstabilized_guard_cells(valid_size, output_extent)) * 2.0;
        let mode = self.settings().mode;
        let (behavior, crop_scale, _) =
            resolve_horizon_crop(self, effective_horizon_behavior_of(self), valid_size, output_extent);
        // Окно режима при 1.0× (пиксели сенсора) и при зуме.
        let unit_window_width = inscribed_width / crop_scale.max(1.0);
        let window_width = unit_window_width / zoom;
        let window_height = inscribed_height / crop_scale.max(1.0) / zoom;

        let (field_width, field_height) = if mode == StabilizationMode::Off {
            // Без стабилизации поле — окно (его размер уже учитывает кадрировку и зум) плюс кайма.
            (
                window_width + 2.0 * unstabilized_guard_px,
                window_height + 2.0 * unstabilized_guard_px,
            )
        } else {
            match behavior {
                // Крен на десятки градусов вместе со сдвигом: нужен весь сенсор.
                HorizonBehavior::Leveling => (f64::from(valid_size.width), f64::from(valid_size.height)),
                // Полный оборот окна: окружность его диагонали вписана в квадрат; не больше квадрата при 1.0×.
                HorizonBehavior::Full360Lock => {
                    let wide_side = f64::from(valid_size.width.min(valid_size.height));
                    let side = window_width.hypot(window_height) + 2.0 * guard_px;
                    let side = if zoom > 1.0 { side.min(wide_side) } else { wide_side };
                    (side, side)
                }
                HorizonBehavior::Disabled => {
                    // Запас по ширине, который даёт кроп: столько же окно ходит по каждой оси (не зависит от зума).
                    let room_px = (inscribed_width - unit_window_width) / 2.0;
                    (
                        window_width + 2.0 * (room_px + guard_px),
                        window_height + 2.0 * (room_px + guard_px),
                    )
                }
            }
        };

        let width = ceil_even(field_width).min(even_down_value(valid_size.width));
        let height = ceil_even(field_height).min(even_down_value(valid_size.height));
        ProcessingField {
            size: PixelSize::new(width.max(2), height.max(2)),
            window_width_px: round_px(window_width),
        }
    }
}

/// Вписанное в `valid_size` окно соотношения `output_extent` (пиксели сенсора, без кропа режима).
pub(crate) fn inscribed_window_px(valid_size: PixelSize, output_extent: PixelSize) -> (f64, f64) {
    let valid_width = f64::from(valid_size.width.max(1));
    let valid_height = f64::from(valid_size.height.max(1));
    let aspect = f64::from(output_extent.width.max(2)) / f64::from(output_extent.height.max(2));
    let width = valid_width.min(valid_height * aspect);
    (width, width / aspect)
}

/// Округление вверх до чётного целого: поле не должно оказаться меньше окна.
fn ceil_even(value: f64) -> u32 {
    let rounded = value.ceil().max(2.0) as u32;
    rounded + (rounded & 1)
}

/// Округление размера окна до целого пикселя.
fn round_px(value: f64) -> u32 {
    value.round().max(1.0) as u32
}

/// Чётное значение не больше `value`.
const fn even_down_value(value: u32) -> u32 {
    value & !1
}

/// Размер, округлённый вниз до чётных сторон (ячейка `2×2`).
fn even_down(size: PixelSize) -> PixelSize {
    PixelSize::new(even_down_value(size.width).max(2), even_down_value(size.height).max(2))
}

#[cfg(test)]
#[path = "processing_field_tests.rs"]
mod tests;
