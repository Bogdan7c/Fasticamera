//! Смысл нормированной плоскости мозаики: какие уровни, баланс, виньетирование и обрезка дали каждое её число
//! (план `denoise`, сессия 05, пакет B1; находка I3-02 аудита 01, пункт 21 бэклога плана).
//!
//! # Зачем
//! Плоскость мозаики ([`crate::normalized_plane`], мозаика цепочки V4) хранит
//! `v = min(linear · s · wb, clip)`, где `linear = max(raw − чёрный, 0) / (белый − чёрный)`, `s` — усиление
//! виньетирования отсчёта, `wb` — усиление баланса его цвета, `clip` — уровень обрезки. Шумодаву нужны и `g = s · wb`
//! (дисперсия шума в единицах плоскости `g·S·max(y,0) + g²·O`, перевод в линейные единицы сенсора `v / g`), и уровень
//! обрезки (обрезанный отсчёт нельзя усреднять как честный). Одних чисел плоскости для этого мало.
//!
//! # Кто владеет
//! Смысл принадлежит ПИСАТЕЛЮ плоскости (проход уровней цепочки V4, передний проход
//! [`crate::quality::NormalizedPlaneFrontPass`]): он строит [`PlaneMeaning`] из тех же `IspParams`, по которым писал
//! плоскость, и одалживает его стадии вместе с плоскостью
//! ([`MosaicStageFrame::meaning`](crate::quality::MosaicStageFrame)). Стадия смысл только читает.
//!
//! # Две половины
//! * CPU — [`PlaneMeaningFacts`]: чёрные по позициям 2×2, белый, баланс, политика обрезки ([`PlaneClipPolicy`]),
//!   виньетирование ([`PlaneLensShading`]: «не применялось» с причиной или «по отсчёту»), раскладка CFA. Отсутствие
//!   виньетирования выражено явно (`NotApplied`), а не молчаливым «усиление 1».
//! * GPU — [`PlaneMeaningBindings`]: маленький uniform-блок std140 (пишет писатель в своём слоте кадра) и буфер карты
//!   виньетирования, которым пользовался сам проход уровней. Функции над ними — общий заголовок
//!   `shaders/mosaic_plane_meaning.glsl` (`plane_sample_gain`, `plane_clip_level`, …): стадия включает его,
//!   а весь uniform кадра качественного конвейера ей не виден.
//!
//! # Координаты
//! Координаты отсчёта — координаты ПЛОСКОСТИ; плоскость покрывает всю полезную область кадра, поэтому `(0, 0)` —
//! левый верхний пиксель полезной области (её левый верхний угол на сенсоре чётный). Цвет фильтра — по раскладке
//! CFA от этого угла.
//!
//! # Слоты
//! Uniform смысла — по слотам кадра писателя, как его uniform параметров: переписывается только после fence слота.

use std::sync::Arc;

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::compute::{BindingKind, DescriptorResource};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use isp_model::cfa::{BayerPattern, RgbChannel};
use isp_model::lens_shading::{
    CropInValidArea, LensShadingGainMap, LensShadingSampling, LensShadingSkipReason, LensShadingStep,
};
use isp_model::params::IspParams;
use isp_model::tone::base::WhitePolicy;
use isp_model::white_balance::{SENSOR_CLIP_LEVEL, WhiteBalanceGains};
use isp_model::white_level::WhiteLevelField;

use crate::normalized_plane::MosaicPlaneFloor;
use crate::quality::{CfaCode, QualityError};
use crate::std140::Std140Writer;

/// Размер uniform-блока смысла плоскости (`PlaneMeaningParameters` в `mosaic_plane_meaning.glsl`), байт: 4 строки
/// `vec4`/`uvec4`.
pub const PLANE_MEANING_UNIFORM_BYTES: u64 = 64;

/// Слово политики обрезки для шейдера (`plane_meaning.layout_and_policy.y`).
const CLIP_POLICY_UNIFORM_WORD: u32 = 0;
/// Слово политики «свой белый точки».
const CLIP_POLICY_PER_POINT_WORD: u32 = 1;

/// Слово выборки карты виньетирования по отсчёту (`plane_meaning.layout_and_policy.z`).
const LENS_SAMPLING_PER_SAMPLE_WORD: u32 = 0;
/// Слово выборки карты виньетирования в центре ячейки 2×2 (`NormalizedPlaneFrontPass`, сессия 05c).
const LENS_SAMPLING_CELL_CENTRE_WORD: u32 = 1;

/// Слово политики нижней границы плоскости (`plane_meaning.layout_and_policy.w`): 0 — обрезка в 0, 1 — знаковые
/// значения ниже чёрного (сессия 08, DN87).
const FLOOR_CLAMPED_AT_ZERO_WORD: u32 = 0;
const FLOOR_SIGNED_BELOW_BLACK_WORD: u32 = 1;

/// Чем проход уровней обрезал отсчёт после баланса.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlaneClipPolicy {
    /// Один уровень на весь кадр (прежняя основа тона: `SENSOR_CLIP_LEVEL` = 1,0).
    UniformClip {
        /// Уровень обрезки в единицах плоскости.
        level: f32,
    },
    /// Свой белый точки `L = min_c(s_c · wb_c)` по четырём каналам карты в точке отсчёта (основы тона в рабочем
    /// пространстве, решение 177; `isp_model::white_level::WhiteLevelField`).
    PerPointWhiteLevel,
}

/// Применялось ли виньетирование к плоскости.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlaneLensShading<'a> {
    /// Не применялось (причина — от решения стадии): множитель виньетирования в плоскости отсутствует.
    NotApplied(LensShadingSkipReason),
    /// Применялось по карте В ТОЧКЕ КАЖДОГО ОТСЧЁТА (`LensShadingSampling::PerSample`, V4 и фото).
    PerSample(&'a Arc<LensShadingGainMap>),
    /// Применялось по карте В ЦЕНТРЕ ЯЧЕЙКИ 2×2 (`LensShadingSampling::CellCentre`, передний проход 05c).
    CellCentre(&'a Arc<LensShadingGainMap>),
}

/// CPU-половина смысла плоскости (см. модуль). Строится из тех же `IspParams`, что получил проход уровней.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaneMeaningFacts {
    pattern: BayerPattern,
    extent: vk::Extent2D,
    black_levels: [f32; 4],
    white_level: f32,
    white_balance: WhiteBalanceGains,
    clip: PlaneClipPolicy,
    /// Решение стадии виньетирования как есть: им же считаются усиления (одна формула с эталоном).
    lens_shading: LensShadingStep,
    /// Способ выборки карты (`PerSample` для V4/фото, `CellCentre` для переднего прохода 05c).
    lens_shading_sampling: LensShadingSampling,
    /// Политика нижней границы (обрезано в 0 или знаковые значения ниже чёрного).
    floor: MosaicPlaneFloor,
}

impl PlaneMeaningFacts {
    /// Смысл плоскости размера `plane_extent` (= полезная область), записанной проходом уровней V4 (`PerSample`).
    pub fn for_levels_pass(params: &IspParams, plane_extent: vk::Extent2D) -> Self {
        Self::with_sampling(
            params,
            plane_extent,
            LensShadingSampling::PerSample,
            MosaicPlaneFloor::ClampedAtZero,
        )
    }

    /// Смысл плоскости размера `plane_extent`, записанной передним проходом стенда по ячейкам 2×2 (`PerCellCentre`, бэклог 23).
    pub fn for_cell_centre_levels_pass(params: &IspParams, plane_extent: vk::Extent2D) -> Self {
        Self::with_sampling(
            params,
            plane_extent,
            LensShadingSampling::PerCellCentre,
            MosaicPlaneFloor::ClampedAtZero,
        )
    }

    /// Смысл плоскости размера `plane_extent`, записанной продуктовым передним проходом видоискателя
    /// (`PerCellCentre` + знаковые значения ниже чёрного, сессия 08, DN87).
    pub fn for_viewfinder_front_pass(params: &IspParams, plane_extent: vk::Extent2D) -> Self {
        Self::with_sampling(
            params,
            plane_extent,
            LensShadingSampling::PerCellCentre,
            MosaicPlaneFloor::SignedBelowBlack,
        )
    }

    fn with_sampling(
        params: &IspParams,
        plane_extent: vk::Extent2D,
        sampling: LensShadingSampling,
        floor: MosaicPlaneFloor,
    ) -> Self {
        let clip = match params.white_policy {
            WhitePolicy::SensorLevel => PlaneClipPolicy::UniformClip {
                level: SENSOR_CLIP_LEVEL,
            },
            WhitePolicy::PerPoint => PlaneClipPolicy::PerPointWhiteLevel,
        };
        Self {
            pattern: params.pattern,
            extent: plane_extent,
            black_levels: params.levels.black_pattern(),
            white_level: params.levels.white(),
            white_balance: params.white_balance,
            clip,
            lens_shading: params.lens_shading.clone(),
            lens_shading_sampling: sampling,
            floor,
        }
    }

    /// Раскладка CFA от левого верхнего угла плоскости.
    pub fn pattern(&self) -> BayerPattern {
        self.pattern
    }

    /// Размер плоскости (полезная область).
    pub fn extent(&self) -> vk::Extent2D {
        self.extent
    }

    /// Чёрные уровни по позициям квадрата 2×2 в порядке строк (сырые единицы сенсора).
    pub fn black_levels(&self) -> [f32; 4] {
        self.black_levels
    }

    /// Белый уровень сенсора (сырые единицы): `linear ≥ 1 ⇔ raw ≥ белый`.
    pub fn white_level(&self) -> f32 {
        self.white_level
    }

    /// Усиления баланса белого R, G, B.
    pub fn white_balance(&self) -> &WhiteBalanceGains {
        &self.white_balance
    }

    /// Политика обрезки.
    pub fn clip_policy(&self) -> PlaneClipPolicy {
        self.clip
    }

    /// Политика нижней границы (обрезано в 0 или знаковые значения ниже чёрного).
    pub fn floor_policy(&self) -> MosaicPlaneFloor {
        self.floor
    }

    /// Виньетирование плоскости.
    pub fn lens_shading(&self) -> PlaneLensShading<'_> {
        match (&self.lens_shading, self.lens_shading_sampling) {
            (LensShadingStep::Skip(reason), _) => PlaneLensShading::NotApplied(*reason),
            (LensShadingStep::Apply(map), LensShadingSampling::PerSample) => PlaneLensShading::PerSample(map),
            (LensShadingStep::Apply(map), LensShadingSampling::PerCellCentre) => PlaneLensShading::CellCentre(map),
        }
    }

    /// Цвет фильтра отсчёта `(x, y)` плоскости.
    pub fn sample_color(&self, x: u32, y: u32) -> RgbChannel {
        self.pattern.channel_at(x, y)
    }

    /// Усиление виньетирования отсчёта: ровно то число, на которое проход уровней умножил `linear` (1,0 — стадия
    /// не применялась, умножения не было).
    pub fn shading_gain(&self, x: u32, y: u32) -> f32 {
        self.lens_shading.gain_for_sample(
            (x, y),
            self.valid_area_size(),
            self.sample_color(x, y),
            self.lens_shading_sampling,
        )
    }

    /// Полное усиление отсчёта `g = s · wb` (одно умножение f32, как `plane_sample_gain` шейдера). Проход уровней
    /// умножал по очереди (`(linear · s) · wb`), поэтому `v / g` воспроизводит `linear` с точностью до пары ULP,
    /// а не бит в бит.
    pub fn sample_gain(&self, x: u32, y: u32) -> f32 {
        self.shading_gain(x, y) * self.white_balance.gain(self.sample_color(x, y))
    }

    /// Уровень, по которому проход уровней обрезал отсчёт `(x, y)`.
    pub fn clip_level(&self, x: u32, y: u32) -> f32 {
        match self.clip {
            PlaneClipPolicy::UniformClip { level } => level,
            PlaneClipPolicy::PerPointWhiteLevel => WhiteLevelField::new(
                &self.lens_shading,
                &self.white_balance,
                CropInValidArea::whole(self.valid_area_size()),
                self.lens_shading_sampling,
            )
            .level_at(x, y),
        }
    }

    /// Обрезан ли отсчёт со значением `value`: правда значения неизвестна (≥ `value`).
    pub fn is_clipped(&self, x: u32, y: u32, value: f32) -> bool {
        value >= self.clip_level(x, y)
    }

    /// Порог «насыщен или обрезан» в единицах плоскости: `min(g, clip)`. Отсчёт с `raw ≥ белый` (то есть
    /// `linear ≥ 1`) после уровней ≥ этого порога; отсчёт ниже порога — честный. Отсчёт на пороге — либо насыщен на
    /// сенсоре, либо обрезан уровнями. У нынешних писателей `g ≥ clip` всегда (карта ≥ 1, баланс `max(N)/N_c ≥ 1`,
    /// белый точки — наименьшее из `g_c`), поэтому порог равен `clip`: насыщение сенсора по плоскости от обрезки не
    /// отличить. `min` держит признак верным для будущего писателя с `g < clip`.
    pub fn saturation_threshold(&self, x: u32, y: u32) -> f32 {
        self.sample_gain(x, y).min(self.clip_level(x, y))
    }

    /// Нельзя доверять значению отсчёта: насыщен на сенсоре или обрезан (см. [`Self::saturation_threshold`]).
    pub fn is_saturated_or_clipped(&self, x: u32, y: u32, value: f32) -> bool {
        value >= self.saturation_threshold(x, y)
    }

    /// Байты uniform-блока смысла (`PlaneMeaningParameters`, std140; раскладка — в `mosaic_plane_meaning.glsl`).
    pub fn uniform_bytes(&self) -> [u8; PLANE_MEANING_UNIFORM_BYTES as usize] {
        let gains = self.white_balance.as_array();
        let (clip_word, uniform_level) = match self.clip {
            PlaneClipPolicy::UniformClip { level } => (CLIP_POLICY_UNIFORM_WORD, level),
            // Уровень по точке шейдер считает сам по карте; число строки не читается.
            PlaneClipPolicy::PerPointWhiteLevel => (CLIP_POLICY_PER_POINT_WORD, 0.0),
        };
        let sampling_word = match self.lens_shading_sampling {
            LensShadingSampling::PerSample => LENS_SAMPLING_PER_SAMPLE_WORD,
            LensShadingSampling::PerCellCentre => LENS_SAMPLING_CELL_CENTRE_WORD,
        };
        let floor_word = match self.floor {
            MosaicPlaneFloor::ClampedAtZero => FLOOR_CLAMPED_AT_ZERO_WORD,
            MosaicPlaneFloor::SignedBelowBlack => FLOOR_SIGNED_BELOW_BLACK_WORD,
        };
        let mut writer = Std140Writer::default();
        writer.vec4(self.black_levels);
        writer.vec4([self.white_level, gains[0], gains[1], gains[2]]);
        writer.uvec4([
            CfaCode::from_pattern(self.pattern).shader_value(),
            clip_word,
            sampling_word,
            floor_word,
        ]);
        writer.vec4([uniform_level, 0.0, 0.0, 0.0]);
        writer.finish()
    }

    fn valid_area_size(&self) -> PixelSize {
        PixelSize::new(self.extent.width, self.extent.height)
    }
}

/// GPU-половина смысла: привязки, которые стадия ставит в свой набор дескрипторов (set 0, номера — свои, их задают
/// `PLANE_MEANING_BINDING` и `LENS_SHADING_MAP_BINDING` до `#include "mosaic_plane_meaning.glsl"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneMeaningBindings {
    parameters: DescriptorResource,
    lens_shading_map: DescriptorResource,
}

impl PlaneMeaningBindings {
    /// Вид привязки uniform-блока смысла в раскладке пайплайна стадии.
    pub const PARAMETERS_KIND: BindingKind = BindingKind::UniformBuffer;
    /// Вид привязки буфера карты виньетирования.
    pub const LENS_SHADING_MAP_KIND: BindingKind = BindingKind::ReadOnlyStorageBuffer;

    /// Привязки писателя: uniform смысла его слота и буфер карты, которым пользовался его проход уровней. Ресурс не
    /// того вида — [`QualityError::InvalidInput`] (стадия получила бы негодный набор дескрипторов).
    pub fn new(parameters: DescriptorResource, lens_shading_map: DescriptorResource) -> Result<Self, QualityError> {
        if !parameters.fits(Self::PARAMETERS_KIND) {
            return Err(QualityError::InvalidInput {
                what: format!("uniform смысла плоскости — не uniform-буфер: {parameters:?}"),
            });
        }
        if !lens_shading_map.fits(Self::LENS_SHADING_MAP_KIND) {
            return Err(QualityError::InvalidInput {
                what: format!("карта виньетирования смысла плоскости — не storage-буфер: {lens_shading_map:?}"),
            });
        }
        Ok(Self {
            parameters,
            lens_shading_map,
        })
    }

    /// Uniform-блок смысла (`PlaneMeaningParameters`).
    pub fn parameters(&self) -> DescriptorResource {
        self.parameters
    }

    /// Буфер карты виньетирования (раскладка `lens_shading.glsl`; заглушка «пропуск», если виньетирования не было).
    pub fn lens_shading_map(&self) -> DescriptorResource {
        self.lens_shading_map
    }
}

/// Смысл плоскости целиком: что стадия получает вместе с плоскостью.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaneMeaning {
    facts: PlaneMeaningFacts,
    bindings: PlaneMeaningBindings,
}

impl PlaneMeaning {
    /// Смысл из CPU-фактов и привязок. Байты uniform `bindings.parameters()` обязан записать писатель из тех же
    /// фактов ([`PlaneMeaningFacts::uniform_bytes`]).
    pub fn new(facts: PlaneMeaningFacts, bindings: PlaneMeaningBindings) -> Self {
        Self { facts, bindings }
    }

    /// CPU-факты.
    pub fn facts(&self) -> &PlaneMeaningFacts {
        &self.facts
    }

    /// Привязки GPU.
    pub fn bindings(&self) -> PlaneMeaningBindings {
        self.bindings
    }
}

/// Uniform-буферы смысла по слотам кадра писателя.
pub struct PlaneMeaningSlots {
    buffers: Vec<HostBuffer>,
}

impl PlaneMeaningSlots {
    /// По буферу на слот.
    pub fn new(context: &GpuContext, frame_slots: usize) -> Result<Self, QualityError> {
        let buffers = (0..frame_slots)
            .map(|_| HostBuffer::new(context, PLANE_MEANING_UNIFORM_BYTES, HostBufferUsage::UniformParameters))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { buffers })
    }

    /// Собирает [`PlaneMeaning`] для `stage.check` БЕЗ записи байтов в uniform-буфер слота
    /// (бэклог 28: отказ стадии не меняет состояние слота).
    pub(crate) fn preview(
        &self,
        frame_slot: usize,
        facts: PlaneMeaningFacts,
        lens_shading_map: DescriptorResource,
    ) -> Result<PlaneMeaning, QualityError> {
        let slots = self.buffers.len();
        let buffer = self.buffers.get(frame_slot).ok_or_else(|| QualityError::InvalidInput {
            what: format!("слот смысла плоскости {frame_slot} вне 0..{slots}"),
        })?;
        let bindings = PlaneMeaningBindings::new(buffer.binding(), lens_shading_map)?;
        Ok(PlaneMeaning::new(facts, bindings))
    }

    /// Записывает байты уже проверенного [`PlaneMeaning`] в uniform слота `frame_slot`.
    pub(crate) fn write_prepared(&mut self, frame_slot: usize, meaning: &PlaneMeaning) -> Result<(), QualityError> {
        let slots = self.buffers.len();
        let buffer = self
            .buffers
            .get_mut(frame_slot)
            .ok_or_else(|| QualityError::InvalidInput {
                what: format!("слот смысла плоскости {frame_slot} вне 0..{slots}"),
            })?;
        buffer.write_bytes(0, &meaning.facts().uniform_bytes())?;
        Ok(())
    }

    /// Пишет смысл плоскости кадра в uniform слота `frame_slot` (слот свободен от GPU — контракт слота писателя) и
    /// собирает [`PlaneMeaning`] с картой `lens_shading_map`, которую писатель привязал к проходу уровней.
    pub fn prepare(
        &mut self,
        frame_slot: usize,
        facts: PlaneMeaningFacts,
        lens_shading_map: DescriptorResource,
    ) -> Result<PlaneMeaning, QualityError> {
        let slots = self.buffers.len();
        let buffer = self
            .buffers
            .get_mut(frame_slot)
            .ok_or_else(|| QualityError::InvalidInput {
                what: format!("слот смысла плоскости {frame_slot} вне 0..{slots}"),
            })?;
        buffer.write_bytes(0, &facts.uniform_bytes())?;
        let bindings = PlaneMeaningBindings::new(buffer.binding(), lens_shading_map)?;
        Ok(PlaneMeaning::new(facts, bindings))
    }

    /// Дескриптор uniform-буфера уже подготовленного слота `frame_slot`.
    pub fn slot_binding(&self, frame_slot: usize) -> Result<DescriptorResource, QualityError> {
        let slots = self.buffers.len();
        let buffer = self.buffers.get(frame_slot).ok_or_else(|| QualityError::InvalidInput {
            what: format!("слот смысла плоскости {frame_slot} вне 0..{slots}"),
        })?;
        Ok(buffer.binding())
    }
}

#[cfg(test)]
#[path = "plane_meaning_tests.rs"]
mod tests;
