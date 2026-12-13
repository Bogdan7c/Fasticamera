//! Параметры ISP на кадр: паспорт потока + подсказки кадра → `IspParams`, с кэшем.
//!
//! # Что считается и когда
//! * описание сенсора (`SensorDescription`: мозаика, статические уровни, DNG-матрицы) постоянно на
//!   сессию потока — строится один раз на паспорт потока (тот же `Arc` или равный паспорт);
//! * `IspParams::resolve` (DNG-итерации, обращения матриц, кривые) — только когда изменились входы:
//!   паспорт, нейтраль, динамические уровни или охват экрана. Набор стадий ISP в параметры не входит
//!   (стадии выключаются specialization-константами шейдера), поэтому пересчёта не вызывает;
//! * кадр без метаданных (`FrameCaptureMeta::Missing`, решение 42) берёт подсказки последнего кадра
//!   ТОГО ЖЕ потока, у которого они были; до первого такого кадра параметров нет — кадр не
//!   показывается (цвета не выдумываем, решение 6);
//! * неудачный пересчёт оставляет прежние параметры (если были, того же потока и под тот же охват
//!   экрана) и сообщает причину.
//!
//! # Тон
//! Ручки тона (`viewfinder.tone`: контраст и средние тона экрана) постоянны на жизнь кэша: кэш получает их
//! при создании сессии показа (`with_tone`) и в ключ пересчёта не входят. Исключение — МОДЕЛЬ основы (решение 195:
//! основа — часть вида): она меняется на ходу (`set_tone_base`), разрешается из тех же секций конфига
//! (`ViewfinderToneConfig::tone_base_for`) и входит в ключ пересчёта. Средний серый сцены в них не
//! входит никогда: это цель AE (`base_scene_middle_gray`), см. `config::tone`.
//!
//! # Виньетирование
//! Карта коррекции строится по калибровке из паспорта потока ОДИН раз вместе с описанием сенсора и живёт в нём
//! как `Arc`: видоискатель и снимок одного потока получают ту же карту. Режим и сила коррекции
//! (`viewfinder.lens_shading`) входят в ключ пересчёта: их смена пересчитывает параметры.
//!
//! # Вид картинки (ручки и пресет)
//! Значения вида (`LookSettings`, решение 178) входят в ключ пересчёта: смена вида пересчитывает параметры на
//! следующем кадре, повтор тех же значений — нет. Вид не касается статистики AE и AWB (они меряют честную базу,
//! инвариант 1) и не меняет описание сенсора. Снимок строит свой кэш и берёт вид из плана снимка, а не из
//! видоискателя (`with_look`, инвариант 3). Модель вида (`viewfinder.look_model`: как ручки переводятся в формулы)
//! постоянна на жизнь кэша (`with_look_model`), как тон. Вид входит в `ProcessingControls` в одном месте —
//! [`processing_look`]; сами формулы разрешает `IspParams::resolve`.
//!
//! # Привязка к потоку
//! Подсказки и параметры — данные КАДРОВ одного потока, поэтому годятся только для потока, из
//! кадров которого получены. Поток = сессия камеры = один `Arc<StreamPassport>` (лизинг создаёт его
//! в `begin_stream`, все кадры сессии делят этот `Arc`). Кадр другого потока (другой `Arc`, даже с
//! равным содержимым) или явный `forget_stream` (поток неактивен) стирают подсказки и параметры:
//! чужие метаданные не подставляются никогда (решение 42), чужие уровни/CFA/матрицы — тоже.
//! Описание сенсора — чистая функция содержимого паспорта, его кэш по равенству безопасен.
//!
//! # Нейтраль — только от владельца белой
//! Белая точка приходит снаружи (`white`: цветность из указания владельца белого, решение 64) и переводится в нейтраль КОНКРЕТНОГО
//! потока по его DNG-профилю (`DngColorProfile::neutral_for_white`). Подсказки HAL (`NEUTRAL_COLOR_POINT`,
//! `COLOR_CORRECTION_GAINS`) сюда не попадают вообще: из кадра берутся только уровни. Кэш сравнивает белую
//! точно, а решение «белая изменилась» принимает владелец белого (новое указание), поэтому `IspParams::resolve` не
//! идёт на каждый кадр.

use std::sync::Arc;

use camera_contract::frame_passport::{CaptureColorHints, FrameCaptureMeta, RawFramePassport, StreamPassport};
use isp_model::color::chromaticity::Chromaticity;
use isp_model::demosaic::DemosaicMethod;
use isp_model::exposure::ExposureGain;
use isp_model::image::DisplayGamut;
use isp_model::lens_shading::LensShadingControl;
use isp_model::look::LookControls;
use isp_model::look::model::LookModelSettings;
use isp_model::output::OutputProfile;
use isp_model::params::{FrameInputs, IspParams, ProcessingControls};
use isp_model::sensor::SensorDescription;
use isp_model::tone::ToneCurveSettings;
use isp_model::tone::base::ToneBase;
use look_contract::{LookSettings, ToneBaseModel};

use frame_journal::record::ParamChangeSet;

use crate::config::ViewfinderToneConfig;

use super::isp_params_stops::{KnobStopsMemo, KnobStopsOutcome};

/// Изменился ли вид картинки после [`IspParamsCache::set_look`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookChange {
    /// Значения другие: параметры будут пересчитаны на следующем кадре.
    Changed,
    /// Те же значения: ничего не изменилось, лишнего пересчёта не будет.
    Unchanged,
}

/// Откуда взяты подсказки кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintsSource {
    /// Из метаданных этого кадра.
    ThisFrame,
    /// У кадра метаданных нет: подсказки последнего кадра, у которого они были.
    EarlierFrame,
}

/// Почему параметры не удалось посчитать.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParamsFailure {
    /// Паспорт потока не описывает сенсор (не Bayer, нет матриц цвета, битые уровни).
    #[error("описание сенсора: {0}")]
    Sensor(String),
    /// Белая точка не переводится в нейтраль камеры потока (нечисловая, вне допустимого).
    #[error("нейтраль для белой точки: {0}")]
    InvalidNeutral(String),
    /// Уровни кадра не имеют смысла.
    #[error("уровни кадра: {0}")]
    Levels(String),
    /// `IspParams::resolve` отказал (вырожденные матрицы, настройки тона/охвата).
    #[error("IspParams::resolve: {0}")]
    Resolve(String),
}

/// Почему параметров для кадра нет вовсе.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamsUnavailable {
    /// В этом потоке ещё не было ни одного кадра с метаданными.
    NoMetadataYet,
    /// Пересчёт не удался, а прежних параметров этого потока под этот охват экрана нет.
    Failed(ParamsFailure),
}

/// Чем кончилась подготовка параметров.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamsOutcome {
    /// Входы изменились (или это первый кадр с метаданными в потоке) — параметры посчитаны заново.
    Resolved,
    /// Входы те же — прежние параметры.
    Unchanged,
    /// Пересчёт не удался — прежние параметры (причина приложена).
    ReusedAfterFailure(ParamsFailure),
    /// Параметров нет: кадр показывать нельзя.
    Unavailable(ParamsUnavailable),
}

/// Итог подготовки параметров для кадра.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamsDecision {
    /// Откуда подсказки (для учёта кадров без метаданных).
    pub hints: HintsSource,
    /// Что с параметрами.
    pub outcome: ParamsOutcome,
}

/// Описание сенсора одного паспорта потока.
struct CachedSensor {
    passport: Arc<StreamPassport>,
    description: Result<SensorDescription, ParamsFailure>,
}

/// Покадровые входы, от которых зависят параметры. Поток в них не входит: всё, что хранит
/// `StreamBoundState`, уже относится к одному потоку.
#[derive(Debug, Clone, PartialEq)]
struct ResolvedInputs {
    /// Белая точка сцены (x, y) — точное сравнение: заметность смены решает AWB.
    white: [f64; 2],
    dynamic_black_level: Option<[f32; 4]>,
    dynamic_white_level: Option<u32>,
    gamut: DisplayGamut,
    /// Профиль выхода ISP (`SDR` для экрана, либо `HLG`/`PQ`/`ACEScct` для активного `VideoFastIsp`).
    output_profile: OutputProfile,
    /// Остаточная подтяжка нашего AE (часть `IspParams` кадра: снимок повторяет её, решение владельца 1 сессии 08a).
    /// Точное сравнение: единичная подтяжка не меняет ключ, а значит и старый путь бит-в-бит.
    exposure_gain: ExposureGain,
    /// Управление виньетированием, под которое посчитаны параметры: смена режима или силы пересчитывает их
    /// (сила — покадровое управление, позже её сможет менять политика «ослаблять при слабом свете»).
    lens_shading: LensShadingControl,
    /// Вид картинки, под который посчитаны параметры: смена значений пересчитывает их (сравнение по значениям,
    /// а не по указателю: повторная команда с теми же ручками не должна вызывать пересчёт).
    look: Arc<LookSettings>,
    /// Основа тона, под которую посчитаны параметры: смена модели пересчитывает их на следующем кадре.
    tone_base: ToneBase,
}

/// Всё, что выведено из кадров ОДНОГО потока (см. «Привязка к потоку»).
struct StreamBoundState {
    /// Поток, кадрам которого принадлежат подсказки и параметры (идентичность `Arc`).
    stream: Arc<StreamPassport>,
    /// Подсказки последнего кадра этого потока, у которого были метаданные.
    last_hints: Option<CaptureColorHints>,
    /// Действующие параметры и входы, из которых они посчитаны.
    current: Option<(ResolvedInputs, IspParams)>,
    /// Упоры ручек теплоты и оттенка для экрана (решения 288, 293): считаются при смене белой или этих двух ручек.
    knob_stops: KnobStopsMemo,
    /// Последний названный журналу набор стадий ISP этого потока (чистое наблюдение, E10).
    applied_stages: applied_stages::AppliedStagesMemory,
}

impl StreamBoundState {
    fn new(stream: &Arc<StreamPassport>) -> Self {
        Self {
            stream: Arc::clone(stream),
            last_hints: None,
            current: None,
            knob_stops: KnobStopsMemo::default(),
            applied_stages: applied_stages::AppliedStagesMemory::default(),
        }
    }
}

/// Входы обработки. Ручки тона в ключ пересчёта не входят и постоянны на жизнь кэша; управление виньетированием,
/// вид картинки и модель основы входят (копии лежат в `ResolvedInputs`): их можно сменить на ходу.
#[derive(Debug, Clone)]
struct ProcessingRecipe {
    /// Каким демозаиком будут считаться кадры (видоискатель — `Preview`, стенд V4 — `Quality`).
    demosaic: DemosaicMethod,
    /// Настройки кривой тона до подтяжки AE: ручки `viewfinder.tone` поверх умолчания `isp-model`.
    tone: ToneCurveSettings,
    /// Ручки и секции всех моделей основы из конфига: из них разрешается основа любой модели (`tone_base_for`).
    tone_config: ViewfinderToneConfig,
    /// Действующая модель основы: стартует с `viewfinder.tone.base`, дальше — запрос вида (`set_tone_base`).
    tone_model: ToneBaseModel,
    /// Разрешённая основа действующей модели (кэш `tone_config.tone_base_for(tone_model)`: считается при смене,
    /// а не на кадре). Её копия лежит в `ResolvedInputs`.
    tone_base: ToneBase,
    /// Коррекция виньетирования (`viewfinder.lens_shading`): по умолчанию полная.
    lens_shading: LensShadingControl,
    /// Вид картинки (решение 178): у видоискателя меняется командой `SetLook`, у снимка задан планом.
    look: Arc<LookSettings>,
    /// Модель вида (`viewfinder.look_model`): правила перевода ручек в формулы, одна на видоискатель и снимок.
    /// Постоянна на жизнь кэша (как тон), поэтому в ключ пересчёта не входит.
    look_model: Arc<LookModelSettings>,
}

/// Кэш параметров ISP одной сессии показа.
pub struct IspParamsCache {
    recipe: ProcessingRecipe,
    sensor: Option<CachedSensor>,
    /// Подсказки и параметры текущего потока (`None` — потока нет или он забыт).
    bound: Option<StreamBoundState>,
    /// Входы, изменившиеся в ПОСЛЕДНЕМ вызове `prepare*` (непусто только при исходе `Resolved`): факт решения для
    /// журнала, читается [`IspParamsCache::last_resolve_changes`] сразу после вызова. Не влияет ни на что в параметрах.
    last_changes: ParamChangeSet,
}

impl Default for IspParamsCache {
    /// Кэш видоискателя: демозаик `Preview` (2×2).
    fn default() -> Self {
        Self::for_demosaic(DemosaicMethod::Preview)
    }
}

impl IspParamsCache {
    /// Кэш параметров под демозаик `demosaic` (стенд V4 берёт `Quality` — Menon 2007 — из тех же
    /// входов, что видоискатель) с тоном по умолчанию.
    pub fn for_demosaic(demosaic: DemosaicMethod) -> Self {
        Self {
            recipe: ProcessingRecipe {
                demosaic,
                tone: ViewfinderToneConfig::default().curve_settings(),
                tone_config: ViewfinderToneConfig::default(),
                tone_model: ViewfinderToneConfig::default().base.into(),
                tone_base: ViewfinderToneConfig::default().tone_base(),
                lens_shading: LensShadingControl::default(),
                look: Arc::new(LookSettings::NEUTRAL),
                look_model: Arc::new(LookModelSettings::default()),
            },
            sensor: None,
            bound: None,
            last_changes: ParamChangeSet::empty(),
        }
    }

    /// Тот же кэш с ручками тона из конфига. Вызывается до первого кадра (при создании сессии показа),
    /// поэтому посчитанных параметров со старым тоном у кэша нет. Значения уже проверены при старте
    /// (`ViewfinderToneConfig::validate`); не построившаяся кривая всё равно дала бы честный отказ кадра.
    pub fn with_tone(self, tone: ViewfinderToneConfig) -> Self {
        Self {
            recipe: ProcessingRecipe {
                tone: tone.curve_settings(),
                tone_config: tone,
                tone_model: tone.base.into(),
                tone_base: tone.tone_base(),
                ..self.recipe
            },
            bound: None,
            ..self
        }
    }

    /// Тот же кэш со стартовой моделью основы (активная основа библиотеки видов): вызывается ПОСЛЕ `with_tone` и до
    /// первого кадра. Конфиг `viewfinder.tone.base` — лишь умолчание, пока приложение не назвало основу.
    pub fn with_tone_base_model(self, model: ToneBaseModel) -> Self {
        let mut cache = self;
        cache.set_tone_base(model);
        cache.bound = None;
        cache
    }

    /// Тот же кэш с управлением виньетированием из конфига (`viewfinder.lens_shading`); как `with_tone`,
    /// вызывается до первого кадра.
    pub fn with_lens_shading(self, lens_shading: LensShadingControl) -> Self {
        Self {
            recipe: ProcessingRecipe {
                lens_shading,
                ..self.recipe
            },
            bound: None,
            ..self
        }
    }

    /// Тот же кэш с видом картинки; как `with_tone`, вызывается до первого кадра (сессия видоискателя берёт вид из
    /// настроек, снимок — из плана снимка).
    pub fn with_look(self, look: Arc<LookSettings>) -> Self {
        Self {
            recipe: ProcessingRecipe { look, ..self.recipe },
            bound: None,
            ..self
        }
    }

    /// Тот же кэш с моделью вида из конфига (`viewfinder.look_model`); как `with_tone`, вызывается до первого кадра.
    pub fn with_look_model(self, look_model: Arc<LookModelSettings>) -> Self {
        Self {
            recipe: ProcessingRecipe {
                look_model,
                ..self.recipe
            },
            bound: None,
            ..self
        }
    }

    /// Меняет вид картинки на ходу (команда `SetLook`): следующий `prepare` пересчитает параметры потока, если
    /// значения действительно другие; подсказки кадров остаются. Возвращает, изменился ли вид.
    pub fn set_look(&mut self, look: Arc<LookSettings>) -> LookChange {
        if *self.recipe.look == *look {
            return LookChange::Unchanged;
        }
        self.recipe.look = look;
        LookChange::Changed
    }

    /// Меняет модель основы на ходу (команда `SetToneBase`): следующий `prepare` пересчитает параметры потока
    /// (основа входит в ключ), подсказки кадров остаются. Возвращает, изменилась ли модель.
    pub fn set_tone_base(&mut self, model: ToneBaseModel) -> LookChange {
        if self.recipe.tone_model == model {
            return LookChange::Unchanged;
        }
        self.recipe.tone_model = model;
        self.recipe.tone_base = self.recipe.tone_config.tone_base_for(model);
        LookChange::Changed
    }

    /// Модель основы, под которую кэш считает параметры сейчас.
    pub fn tone_base_model(&self) -> ToneBaseModel {
        self.recipe.tone_model
    }

    /// Вид, под который кэш считает параметры сейчас.
    pub fn look(&self) -> &LookSettings {
        &self.recipe.look
    }

    /// Меняет управление виньетированием на ходу: следующий `prepare` пересчитает параметры потока (ключ кэша
    /// содержит управление), подсказки кадров остаются.
    pub fn set_lens_shading(&mut self, lens_shading: LensShadingControl) {
        self.recipe.lens_shading = lens_shading;
    }

    /// Какие входы изменились в последнем вызове `prepare*` против прежних параметров потока. Непусто только если он
    /// кончился исходом [`ParamsOutcome::Resolved`]; первый пересчёт в потоке даёт `[stream]`. Чистый факт для
    /// журнала (E10): параметры от него не зависят.
    pub fn last_resolve_changes(&self) -> ParamChangeSet {
        self.last_changes
    }

    /// Действующие параметры текущего потока (`None` — в этом потоке ещё ни разу не посчитаны).
    pub fn current(&self) -> Option<&IspParams> {
        self.bound
            .as_ref()
            .and_then(|bound| bound.current.as_ref())
            .map(|(_, params)| params)
    }

    /// Упоры ручек теплоты и оттенка для текущего потока (решения 288, 293); `None` — потока нет или упоры в нём ещё
    /// не считались. `Err` — сдвиг белой в этом кадре не применяется вовсе.
    pub fn white_knob_stops(&self) -> Option<&KnobStopsOutcome> {
        self.bound.as_ref().and_then(|bound| bound.knob_stops.latest())
    }

    /// Сколько раз упоры считались в текущем потоке (тесты следят, что неизменные входы не пересчитываются).
    #[cfg(test)]
    pub fn knob_stops_computations(&self) -> u32 {
        self.bound.as_ref().map_or(0, |bound| bound.knob_stops.computations())
    }

    /// Поток неактивен: подсказки и параметры прежнего потока больше ничьи (см. «Привязка к потоку»).
    /// Описание сенсора остаётся — оно зависит только от содержимого паспорта.
    pub fn forget_stream(&mut self) {
        self.bound = None;
    }

    /// Средний серый сцены базового тона, из которого считаются параметры кадра: цель яркости нашего AE.
    /// Ручки тона его не меняют (`ViewfinderToneConfig::curve_settings` берёт его из умолчания), поэтому
    /// цель AE одна при любом конфиге — число берётся из того же источника, а не дублируется.
    pub fn base_scene_middle_gray() -> f32 {
        ViewfinderToneConfig::default().curve_settings().scene_middle_gray
    }

    /// Готовит параметры для кадра `passport` под охват экрана `gamut` (см. модуль), без остаточной подтяжки.
    pub fn prepare(&mut self, passport: &RawFramePassport, white: Chromaticity, gamut: DisplayGamut) -> ParamsDecision {
        self.prepare_with_exposure_gain(passport, white, ExposureGain::UNITY, gamut)
    }

    /// То же, что [`Self::prepare`], с остаточной подтяжкой нашего AE для этого кадра: пока сенсор догоняет
    /// экспозицию, ISP домножает яркость кадра на `exposure_gain` (через тон, см. `isp_model::exposure`).
    /// Подтяжка входит в ключ кэша: смена `k` пересчитывает параметры, повтор — нет.
    pub fn prepare_with_exposure_gain(
        &mut self,
        passport: &RawFramePassport,
        white: Chromaticity,
        exposure_gain: ExposureGain,
        gamut: DisplayGamut,
    ) -> ParamsDecision {
        self.prepare_with_output_profile(passport, white, exposure_gain, gamut, OutputProfile::sdr(gamut))
    }

    /// То же, что [`Self::prepare_with_exposure_gain`], но с явным профилем выхода ISP (например для `HLG10`,
    /// `HDR10 PQ` или `ACEScct10` в едином видеоконвейере `VideoFastIsp`).
    pub fn prepare_with_output_profile(
        &mut self,
        passport: &RawFramePassport,
        white: Chromaticity,
        exposure_gain: ExposureGain,
        gamut: DisplayGamut,
        output_profile: OutputProfile,
    ) -> ParamsDecision {
        // Раздельные заимствования: состояние потока и кэш сенсора — независимые поля.
        let Self {
            recipe,
            sensor,
            bound,
            last_changes,
        } = self;
        // Без нового пересчёта изменений нет: набор последнего решения не должен пережить его.
        *last_changes = ParamChangeSet::empty();
        let bound = bind_to_stream(bound, &passport.stream);
        let (hints, source) = match &passport.capture {
            FrameCaptureMeta::Paired(details) => {
                bound.last_hints = Some(details.color);
                (details.color, HintsSource::ThisFrame)
            }
            FrameCaptureMeta::Missing { .. } => match bound.last_hints {
                Some(hints) => (hints, HintsSource::EarlierFrame),
                // Подсказок этого потока нет — значит, нет и его параметров (они появляются только
                // с подсказками): честное «нет параметров», чужие не берём.
                None => {
                    return ParamsDecision {
                        hints: HintsSource::EarlierFrame,
                        outcome: ParamsOutcome::Unavailable(ParamsUnavailable::NoMetadataYet),
                    };
                }
            },
        };
        let request = FrameResolveRequest {
            white,
            exposure_gain,
            gamut,
            output_profile,
        };
        let (outcome, changed) = match bound.resolve_if_changed(sensor, recipe, &hints, request) {
            Ok(resolution) => resolution,
            Err(failure) => (bound.fallback(failure, gamut, output_profile), ParamChangeSet::empty()),
        };
        *last_changes = changed;
        ParamsDecision { hints: source, outcome }
    }
}

/// Единственное место, где вид картинки входит во входы обработки кадра (решение 178).
///
/// Видоискатель и снимок проходят здесь одной дорогой: `look` — значения ручек (у видоискателя — последняя
/// команда `SetLook`, у снимка — план на момент нажатия), `model` — правила перевода ручек в формулы. Сами формулы
/// (ручки тона на кривой основы, сдвиг белого для рисования, цвет вида в OKLab) разрешает `IspParams::resolve`:
/// AE и статистика при этом остаются на честной нейтрали AWB.
fn processing_look(
    controls: ProcessingControls,
    look: &LookSettings,
    model: &Arc<LookModelSettings>,
) -> ProcessingControls {
    ProcessingControls {
        look: LookControls::new(look.clone(), Arc::clone(model)),
        ..controls
    }
}

/// Состояние потока кадра: кадр другого потока (другой `Arc`) начинает его с чистого листа.
fn bind_to_stream<'a>(
    bound: &'a mut Option<StreamBoundState>,
    stream: &Arc<StreamPassport>,
) -> &'a mut StreamBoundState {
    let same_stream = bound.as_ref().is_some_and(|state| Arc::ptr_eq(&state.stream, stream));
    if !same_stream {
        *bound = None;
    }
    bound.get_or_insert_with(|| StreamBoundState::new(stream))
}

#[derive(Clone, Copy)]
struct FrameResolveRequest {
    white: Chromaticity,
    exposure_gain: ExposureGain,
    gamut: DisplayGamut,
    output_profile: OutputProfile,
}

impl StreamBoundState {
    /// Пересчёт, если покадровые входы изменились.
    fn resolve_if_changed(
        &mut self,
        sensor: &mut Option<CachedSensor>,
        recipe: &ProcessingRecipe,
        hints: &CaptureColorHints,
        request: FrameResolveRequest,
    ) -> Result<(ParamsOutcome, ParamChangeSet), ParamsFailure> {
        let FrameResolveRequest {
            white,
            exposure_gain,
            gamut,
            output_profile,
        } = request;
        let inputs = ResolvedInputs {
            white: [white.x, white.y],
            dynamic_black_level: hints.dynamic_black_level,
            dynamic_white_level: hints.dynamic_white_level,
            gamut,
            output_profile,
            exposure_gain,
            lens_shading: recipe.lens_shading,
            look: Arc::clone(&recipe.look),
            tone_base: recipe.tone_base,
        };
        if self.current.as_ref().is_some_and(|(current, _)| *current == inputs) {
            return Ok((ParamsOutcome::Unchanged, ParamChangeSet::empty()));
        }
        let sensor = sensor_for(sensor, &self.stream)?;
        let frame =
            FrameInputs::from_capture_hints(sensor, hints).map_err(|error| ParamsFailure::Levels(error.to_string()))?;
        // Нейтраль ЭТОГО потока по его DNG-профилю: чужие камеры у одной белой точки имеют разные нейтрали.
        let camera_neutral = sensor
            .color_profile()
            .neutral_for_white(white)
            .map_err(|error| ParamsFailure::InvalidNeutral(error.to_string()))?;
        let controls = ProcessingControls {
            tone: recipe.tone,
            tone_base: recipe.tone_base,
            exposure_gain,
            lens_shading: recipe.lens_shading,
            ..ProcessingControls::with_defaults(camera_neutral, recipe.demosaic, gamut)
        }
        .with_output_profile(output_profile);
        let controls = processing_look(controls, &recipe.look, &recipe.look_model);
        let params =
            IspParams::resolve(sensor, &frame, &controls).map_err(|error| ParamsFailure::Resolve(error.to_string()))?;
        // Упоры считаем только после успешного пересчёта и только при смене белой или ручек теплоты и оттенка.
        self.knob_stops.refresh(
            sensor.color_profile(),
            white,
            camera_neutral,
            &recipe.look_model,
            &recipe.look,
        );
        // Что изменилось, считает владелец входов (`change.rs`): сравнение со входами ПРЕЖНЕГО пересчёта этого потока.
        let changed = inputs.changes_since(self.current.as_ref().map(|(previous, _)| previous));
        self.current = Some((inputs, params));
        Ok((ParamsOutcome::Resolved, changed))
    }

    /// Пересчёт не удался: прежние параметры этого потока, если они посчитаны под тот же охват
    /// экрана (параметры под другой охват дали бы неверные цвета — это уже не «прежние»).
    fn fallback(&self, failure: ParamsFailure, gamut: DisplayGamut, output_profile: OutputProfile) -> ParamsOutcome {
        let reusable = self
            .current
            .as_ref()
            .is_some_and(|(inputs, _)| inputs.gamut == gamut && inputs.output_profile == output_profile);
        if reusable {
            ParamsOutcome::ReusedAfterFailure(failure)
        } else {
            ParamsOutcome::Unavailable(ParamsUnavailable::Failed(failure))
        }
    }
}

/// Описание сенсора паспорта (строится один раз на содержимое паспорта).
fn sensor_for<'a>(
    cache: &'a mut Option<CachedSensor>,
    stream: &Arc<StreamPassport>,
) -> Result<&'a SensorDescription, ParamsFailure> {
    let cached = cache
        .as_ref()
        .is_some_and(|sensor| Arc::ptr_eq(&sensor.passport, stream) || *sensor.passport == **stream);
    if !cached {
        let description = SensorDescription::from_stream_passport(stream, &stream.color_calibration)
            .map_err(|error| ParamsFailure::Sensor(error.to_string()));
        *cache = Some(CachedSensor {
            passport: Arc::clone(stream),
            description,
        });
    }
    match cache.as_ref().map(|sensor| &sensor.description) {
        Some(Ok(description)) => Ok(description),
        Some(Err(failure)) => Err(failure.clone()),
        None => Err(ParamsFailure::Sensor("описание не построено".to_owned())),
    }
}

mod applied_stages;
mod change;
mod look_fingerprint;

pub(in crate::vulkan_backend::camera) use applied_stages::StageSetChange;

#[cfg(test)]
#[path = "isp_params_tests.rs"]
pub(in crate::vulkan_backend::camera) mod tests;

#[cfg(test)]
#[path = "isp_params_lens_shading_tests.rs"]
mod lens_shading_tests;

#[cfg(test)]
#[path = "isp_params_look_tests.rs"]
mod look_tests;

#[cfg(test)]
#[path = "isp_params_stops_tests.rs"]
mod stops_tests;
