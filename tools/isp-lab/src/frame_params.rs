//! Параметры ISP для кадров серии: из паспорта потока в `series.json` и паспорта кадра — тем же путём, что у
//! продукта. Своей математики ISP здесь нет: описание сенсора даёт `isp-model`, рецепт параметров —
//! `isp_vulkan::saturation::ProductParamsRecipe` (то же, что берёт стенд насыщения), белое кадра —
//! `scene_estimation::white_source::phone::phone_neutral` (то же, что источник белого «телефон» продукта).
//!
//! # Отличия от телефона (названы, а не спрятаны)
//! * Охват экрана — sRGB монитора ПК; на телефоне продукт рисует в Display P3.
//! * Вырезка (не весь кадр): карта виньетирования цепочки растянулась бы на вырезку, поэтому у вырезок коррекция
//!   виньетирования выключена ([`ShadingPolicy::OffForCrop`]); окно это подписывает.
//! * Белое — подсказка телефона на каждом кадре, без правил свежести источника продукта: серия уже снята, а
//!   правила свежести решают, когда ответ телефона стал измерением, а не каким он был.

use camera_contract::frame_passport::RawFramePassport;
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use isp_model::color::dng::CameraNeutral;
use isp_model::color::temperature::Kelvin;
use isp_model::color::white_point::{CctDuv, Duv, chromaticity_from_cct_duv};
use isp_model::image::DisplayGamut;
use isp_model::lens_shading::LensShadingControl;
use isp_model::params::IspParams;
use isp_model::sensor::SensorDescription;
use isp_vulkan::saturation::ProductParamsRecipe;
use raw_series::layout::RegionKind;
use raw_series::manifest::SeriesManifest;
use scene_estimation::white_source::phone::phone_neutral;

use crate::engine::api::NeutralSource;
use crate::view::PixelExtent;

/// Охват экрана стенда: монитор ПК.
const LAB_DISPLAY_GAMUT: DisplayGamut = DisplayGamut::Srgb;
/// Температура запасного белого, когда подсказок телефона нет ни у одного кадра (D50 ≈ 5000 К на оси Планка).
const FALLBACK_WHITE_KELVIN: f64 = 5000.0;

/// Как стенд обходится с виньетированием серии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadingPolicy {
    /// Весь кадр: коррекция как у продукта.
    AsProduct,
    /// Вырезка: коррекция выключена (см. модуль).
    OffForCrop,
}

/// Где в записанном кадре лежит то, что подаётся в ISP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameLayout {
    /// Имя области кадра в серии (`full` или имя вырезки).
    pub region: String,
    /// Ширина буфера, который получает GPU.
    pub width: u32,
    /// Высота буфера.
    pub height: u32,
    /// Полезная область внутри буфера (для ISP).
    pub valid_area: ValidArea,
}

impl FrameLayout {
    /// Размер полезной области (то, что выдаёт ISP).
    pub fn output_extent(&self) -> PixelExtent {
        PixelExtent {
            width: self.valid_area.width,
            height: self.valid_area.height,
        }
    }
}

/// Ошибка подготовки параметров серии.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParamsError {
    /// Паспорт потока в манифесте не превращается в паспорт (битая сетка виньетирования).
    #[error("паспорт потока серии: {0}")]
    Passport(String),
    /// Описание сенсора не строится (уровни, калибровка цвета).
    #[error("описание сенсора: {0}")]
    Sensor(String),
    /// В серии нет области, которую можно подать в ISP.
    #[error("в серии нет ни всего кадра, ни вырезки")]
    NoRegion,
    /// Вырезка начинается с нечётного пикселя: раскладка фильтров сдвинулась бы.
    #[error("вырезка `{region}` начинается с нечётного пикселя ({left}, {top}): раскладка CFA не та")]
    OddCropOrigin {
        /// Имя вырезки.
        region: String,
        /// Левый край.
        left: u32,
        /// Верхний край.
        top: u32,
    },
    /// Параметры ISP не разрешились.
    #[error("параметры ISP: {0}")]
    Resolve(String),
}

/// Всё, что нужно для параметров кадров одной серии.
#[derive(Debug, Clone)]
pub struct SeriesIsp {
    sensor: SensorDescription,
    layout: FrameLayout,
    shading: ShadingPolicy,
}

impl SeriesIsp {
    /// Готовит описание сенсора и раскладку кадра по манифесту серии. Если в серии есть весь кадр, берётся он;
    /// иначе первая вырезка.
    pub fn from_manifest(manifest: &SeriesManifest) -> Result<Self, ParamsError> {
        let passport = manifest
            .stream
            .clone()
            .into_passport()
            .map_err(|error| ParamsError::Passport(error.to_string()))?;
        let sensor = SensorDescription::from_stream_passport(&passport, &passport.color_calibration)
            .map_err(|error| ParamsError::Sensor(error.to_string()))?;
        let whole = manifest
            .regions
            .iter()
            .find(|region| region.kind == RegionKind::WholeBuffer);
        let (layout, shading) = match whole {
            Some(region) => {
                let valid = passport.valid_area;
                (
                    FrameLayout {
                        region: region.name.clone(),
                        width: region.rect.size.width,
                        height: region.rect.size.height,
                        valid_area: ValidArea {
                            left: valid.left,
                            top: valid.top,
                            width: valid.size.width,
                            height: valid.size.height,
                        },
                    },
                    ShadingPolicy::AsProduct,
                )
            }
            None => {
                let region = manifest.regions.first().ok_or(ParamsError::NoRegion)?;
                if !region.rect.left.is_multiple_of(2) || !region.rect.top.is_multiple_of(2) {
                    return Err(ParamsError::OddCropOrigin {
                        region: region.name.clone(),
                        left: region.rect.left,
                        top: region.rect.top,
                    });
                }
                let size = region.rect.size;
                (
                    FrameLayout {
                        region: region.name.clone(),
                        width: size.width,
                        height: size.height,
                        valid_area: ValidArea {
                            left: 0,
                            top: 0,
                            width: size.width,
                            height: size.height,
                        },
                    },
                    ShadingPolicy::OffForCrop,
                )
            }
        };
        Ok(Self {
            sensor,
            layout,
            shading,
        })
    }

    /// Раскладка кадра.
    pub fn layout(&self) -> &FrameLayout {
        &self.layout
    }

    /// Раскладка фильтров Bayer от левого верхнего угла полезной области.
    pub fn pattern(&self) -> isp_model::cfa::BayerPattern {
        self.sensor.pattern()
    }

    /// Виньетирование.
    pub fn shading(&self) -> ShadingPolicy {
        self.shading
    }

    /// Белое по профилю камеры, когда подсказок телефона нет (D50).
    pub fn fallback_neutral(&self) -> Result<CameraNeutral, ParamsError> {
        let white = chromaticity_from_cct_duv(CctDuv {
            temperature: Kelvin(FALLBACK_WHITE_KELVIN),
            duv: Duv(0.0),
        })
        .map_err(|error| ParamsError::Resolve(error.to_string()))?;
        self.sensor
            .color_profile()
            .neutral_for_white(white)
            .map_err(|error| ParamsError::Resolve(error.to_string()))
    }

    /// Параметры качественного пути (цепочка V4, демозаик Menon).
    pub fn quality_params(&self, neutral: CameraNeutral) -> Result<IspParams, ParamsError> {
        self.resolve(ProductParamsRecipe::quality(LAB_DISPLAY_GAMUT), neutral)
    }

    /// Параметры слитого прохода видоискателя.
    pub fn viewfinder_params(&self, neutral: CameraNeutral) -> Result<IspParams, ParamsError> {
        let recipe = ProductParamsRecipe {
            gamut: LAB_DISPLAY_GAMUT,
            ..ProductParamsRecipe::viewfinder()
        };
        self.resolve(recipe, neutral)
    }

    fn resolve(&self, recipe: ProductParamsRecipe, neutral: CameraNeutral) -> Result<IspParams, ParamsError> {
        let recipe = match self.shading {
            ShadingPolicy::AsProduct => recipe,
            ShadingPolicy::OffForCrop => ProductParamsRecipe {
                lens_shading: LensShadingControl::Disabled,
                ..recipe
            },
        };
        recipe
            .resolve(&self.sensor, neutral)
            .map_err(|error| ParamsError::Resolve(error.to_string()))
    }
}

/// Белое кадров по порядку игры: подсказка этого кадра, иначе последнего кадра с подсказкой, иначе запасное.
#[derive(Debug, Clone)]
pub struct NeutralTracker {
    last_known: Option<(u64, CameraNeutral)>,
    fallback: CameraNeutral,
}

impl NeutralTracker {
    /// Трекер с запасным белым.
    pub fn new(fallback: CameraNeutral) -> Self {
        Self {
            last_known: None,
            fallback,
        }
    }

    /// Белое кадра `index` и откуда оно. Белое «прошлого кадра» берётся только с кадра РАНЬШЕ этого: после
    /// перемотки назад запомненное белое может быть с кадра позже — оно не годится, и белое кадра зависит только
    /// от кадров до него (на паузе и при игре одинаково: разбег на паузе проходит те же кадры).
    pub fn neutral_for(&mut self, index: u64, passport: &RawFramePassport) -> (CameraNeutral, NeutralSource) {
        let from_frame = passport
            .capture
            .details()
            .and_then(|details| phone_neutral(&details.color));
        let earlier = self.last_known.filter(|(from_index, _)| *from_index < index);
        match (from_frame, earlier) {
            (Some(neutral), _) => {
                self.last_known = Some((index, neutral));
                (neutral, NeutralSource::PhoneThisFrame)
            }
            (None, Some((from_index, neutral))) => (neutral, NeutralSource::PhonePreviousFrame { from_index }),
            (None, None) => (self.fallback, NeutralSource::ProfileFallback),
        }
    }
}
