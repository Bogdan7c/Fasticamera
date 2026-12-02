//! Конфиг стенда «запас под видео» (V4): serde, `deny_unknown_fields`, значения по умолчанию с источником.
//!
//! # Одно умолчание на два стенда
//! Цепочку V4 меряют два стенда: стенд насыщения (`saturation::HeadroomSaturation`) и стенд в кадре видоискателя
//! (`render-loop`, `headroom_bench`). Оба берут [`VideoHeadroomConfig::default()`] — это и есть «умолчание стенда V4»,
//! в том числе для частичной секции JSON (serde дополняет недостающие поля из `Default` контейнера). Описание
//! приёмника кадра оба строят через [`VideoHeadroomConfig::frame_sink_desc`]: одинаковые барьеры — один и тот же
//! кадр, поэтому цифры двух стендов сопоставимы.

use ash::vk;
use gpu_vulkan::compute::LocalSize;
use gpu_vulkan::frame_sink::OffscreenFrameSinkDesc;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::storage_image::StorageFormatPolicy;
use serde::{Deserialize, Serialize};

use super::error::QualityError;
use super::timing::HeadroomPass;
use super::tuning::{DemosaicOutputCoupling, HeadroomTuning, OutputColorTail, StabilizerMock};
use crate::lens_shading_map::LensShadingMapLimits;
use crate::look::LookLutLimits;

/// Наибольшее число нитей в рабочей группе, которое конфиг разрешает (проверка без GPU). 1024 —
/// `maxComputeWorkGroupInvocations` и Adreno 740 (vkjson телефона), и RADV; спецификация гарантирует лишь
/// 128, поэтому лимиты устройства проверяются ещё раз в `VideoHeadroomWorkload::new`
/// (`LocalSize::validate_for_device`).
const MAX_WORKGROUP_INVOCATIONS: u32 = 1024;
/// Больше слотов кадров стенду не нужно (обычно 2: кадр k на GPU, кадр k+1 записывается).
pub(crate) const MAX_FRAME_SLOTS: usize = 8;
/// Кто «читает» готовый кадр стенда V4 (стадия барьеров приёмника после записи и перед следующей записью). Экрана у
/// стенда нет: кадр потребляет compute — так же будет читать вход кодера на той же очереди. Общая для обоих стендов,
/// иначе они пишут разные барьеры и меряют разный кадр (находка аудита S1-06).
const HEADROOM_FRAME_READER: ConsumerStage = ConsumerStage::Compute;

/// Формат выхода (цели приёмника кадра).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityOutputFormat {
    /// 10 бит UNORM, если устройство умеет писать его как storage image (как вход кодера из 00), иначе fp16.
    #[default]
    PreferTenBitUnorm,
    /// Только fp16 (паритетные тесты, отладка).
    HalfFloat,
}

impl QualityOutputFormat {
    /// Политика формата `StorageImage` для приёмника кадра.
    pub fn storage_policy(self) -> StorageFormatPolicy {
        match self {
            Self::PreferTenBitUnorm => StorageFormatPolicy::PreferTenBitUnorm,
            Self::HalfFloat => StorageFormatPolicy::HalfFloatOnly,
        }
    }
}

/// Размер рабочей группы всех проходов.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkgroupSizeConfig {
    /// Нитей по X.
    pub x: u32,
    /// Нитей по Y.
    pub y: u32,
}

impl Default for WorkgroupSizeConfig {
    /// 16×16 = 256 нитей: кратно размеру subgroup Adreno (64/128) и RADV (64), строки по 64 байта f32.
    fn default() -> Self {
        Self { x: 16, y: 16 }
    }
}

/// Рабочая группа цепочки V4 по умолчанию: 128×2 нитей. На Adreno 740 (замер пакета V, заход A/B/A, кадр 4096×2304) вся
/// цепочка при 16×16 стоит 65,6 мс, при 128×2 — 60,6 мс: группа тянется вдоль строки плоскостей f32, и соседние нити читают
/// подряд идущие адреса. Картинка от формы группы не зависит (тест `workgroup_shape_does_not_change_the_image`).
/// Только для цепочки V4: проявление снимка (`photo`) берёт `WorkgroupSizeConfig::default()` и остаётся 16×16.
pub const HEADROOM_WORKGROUP: WorkgroupSizeConfig = WorkgroupSizeConfig { x: 128, y: 2 };

/// Настройки временного шумодава «на пробу» (формулы — `shaders/quality_temporal_denoise.comp`).
///
/// Значения по умолчанию — оценка для стенда, а не калибровка: модель шума сенсора (профиль C7 из 00)
/// подставится в плане `video`, вместе с компенсацией движения.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemporalDenoiseConfig {
    /// Включён ли шумодав (выключенный — проход не записывается вовсе, его время = 0). Умолчание самого
    /// `TemporalDenoiseConfig` — включён (настройки прототипа для справочного прогона); в умолчании стенда
    /// [`VideoHeadroomConfig::default()`] прототип ВЫКЛЮЧЕН (решение 169).
    pub enabled: bool,
    /// Наибольший вес истории, 0…1 (не включая 1). 0,8 — в установившемся режиме дисперсия шума
    /// неподвижной сцены падает в (1 − w)/(1 + w) = 1/9 раза, то есть σ втрое.
    pub strength: f32,
    /// Порог движения T в единицах σ шума: средняя по каналам разность ≥ T·σ — движение, история
    /// отбрасывается; от T/2 до T вес плавно спадает.
    pub motion_threshold_sigmas: f32,
    /// σ шума в чёрном (шум чтения), в нормированном свете 0…1 (> 0). 0,002 ≈ 2 единицы RAW10 после уровней.
    pub noise_floor: f32,
    /// Дробовой шум: прибавка к дисперсии на единицу сигнала (≥ 0).
    pub shot_noise_gain: f32,
}

impl Default for TemporalDenoiseConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            strength: 0.8,
            motion_threshold_sigmas: 3.0,
            noise_floor: 0.002,
            shot_noise_gain: 0.0004,
        }
    }
}

impl TemporalDenoiseConfig {
    /// Проверяет диапазоны (до создания объектов Vulkan).
    pub fn validate(&self) -> Result<(), QualityError> {
        let invalid = |what: String| Err(QualityError::InvalidConfig { what });
        if !(self.strength.is_finite() && (0.0..1.0).contains(&self.strength)) {
            return invalid(format!("strength {} вне [0, 1)", self.strength));
        }
        if !(self.motion_threshold_sigmas.is_finite() && self.motion_threshold_sigmas > 0.0) {
            return invalid(format!(
                "motion_threshold_sigmas {} должен быть > 0",
                self.motion_threshold_sigmas
            ));
        }
        if !(self.noise_floor.is_finite() && self.noise_floor > 0.0) {
            return invalid(format!("noise_floor {} должен быть > 0", self.noise_floor));
        }
        if !(self.shot_noise_gain.is_finite() && self.shot_noise_gain >= 0.0) {
            return invalid(format!("shot_noise_gain {} должен быть ≥ 0", self.shot_noise_gain));
        }
        Ok(())
    }
}

/// Конфиг стенда V4.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoHeadroomConfig {
    /// Слотов кадров (наборы дескрипторов, uniform-параметры, метки времени): 1…8.
    pub frame_slots: usize,
    /// Формат выхода (для создания приёмника кадра).
    pub output_format: QualityOutputFormat,
    /// Размер рабочей группы.
    pub workgroup_size: WorkgroupSizeConfig,
    /// Временной шумодав.
    pub temporal_denoise: TemporalDenoiseConfig,
    /// Наибольшая карта коррекции виньетирования (буфер на слот кадра). Карта больше — ошибка кадра.
    pub lens_shading_map: LensShadingMapLimits,
    /// Наибольшая таблица вида (LUT; буфер на слот кадра). Таблица больше — ошибка кадра.
    pub look_lut: LookLutLimits,
    /// Опыты стенда (замена проходов пробами, отключение стадий вывода); продукт — [`HeadroomTuning::PRODUCT`].
    pub tuning: HeadroomTuning,
}

impl Default for VideoHeadroomConfig {
    /// Умолчание стенда V4 — одно на оба стенда (см. описание модуля).
    fn default() -> Self {
        Self {
            frame_slots: 2,
            output_format: QualityOutputFormat::default(),
            workgroup_size: HEADROOM_WORKGROUP,
            // Прототип временного шумодава выбрасывается (решение 169): в цену цепочки по умолчанию он не входит.
            // Настройки прототипа остаются, чтобы справочный прогон включал его одним полем `enabled`.
            temporal_denoise: TemporalDenoiseConfig {
                enabled: false,
                ..TemporalDenoiseConfig::default()
            },
            lens_shading_map: LensShadingMapLimits::default(),
            look_lut: LookLutLimits::default(),
            tuning: HeadroomTuning::PRODUCT,
        }
    }
}

impl VideoHeadroomConfig {
    /// Проверяет весь конфиг.
    pub fn validate(&self) -> Result<(), QualityError> {
        if self.frame_slots == 0 || self.frame_slots > MAX_FRAME_SLOTS {
            return Err(QualityError::InvalidConfig {
                what: format!("frame_slots {} вне 1..={MAX_FRAME_SLOTS}", self.frame_slots),
            });
        }
        self.local_size()?;
        self.lens_shading_map.validate()?;
        self.look_lut.validate()?;
        self.check_output_experiment_format()?;
        self.temporal_denoise.validate()
    }

    /// Опыты вывода, 3D-LUT и слитый выход работают только с 10-битным приёмником (`A2B10G10R10Unorm`).
    /// Также проверяются недопустимые сочетания: `FusedDirect` требует однопроходного демозаика без временного
    /// шумодава и макета стабилизатора, а `LogShaperLut` несовместим с маской пропуска стадий и стабилизатором.
    fn check_output_experiment_format(&self) -> Result<(), QualityError> {
        if self.output_format == QualityOutputFormat::HalfFloat && self.tuning.requires_ten_bit_output() {
            return Err(QualityError::InvalidConfig {
                what: format!(
                    "опыт/режим {:?} действует только на 10-битном выходе, а output_format = half_float",
                    self.tuning
                ),
            });
        }
        if self.tuning.coupling == DemosaicOutputCoupling::FusedDirect {
            if !self.tuning.demosaic.is_single_pass() {
                return Err(QualityError::InvalidConfig {
                    what: format!(
                        "слитый выход FusedDirect требует однопроходного демозаика, задан {:?}",
                        self.tuning.demosaic
                    ),
                });
            }
            if self.temporal_denoise.enabled {
                return Err(QualityError::InvalidConfig {
                    what: "слитый выход FusedDirect несовместим с temporal_denoise".to_owned(),
                });
            }
            if self.tuning.stabilizer_mock != StabilizerMock::Off {
                return Err(QualityError::InvalidConfig {
                    what: "слитый выход FusedDirect несовместим с макетом стабилизатора".to_owned(),
                });
            }
        }
        if matches!(self.tuning.color_tail, OutputColorTail::LogShaperLut { .. }) {
            if self.tuning.output_skips.any() {
                return Err(QualityError::InvalidConfig {
                    what: "3D-LUT цветового хвоста несовместима с маской пропуска стадий output_skips".to_owned(),
                });
            }
            if self.tuning.stabilizer_mock != StabilizerMock::Off {
                return Err(QualityError::InvalidConfig {
                    what: "3D-LUT цветового хвоста несовместима с макетом стабилизатора".to_owned(),
                });
            }
        }
        Ok(())
    }

    /// Описание приёмника кадра стенда V4 размера `extent`: формат по `output_format`, слотов `frame_slots`, читатель —
    /// compute ([`HEADROOM_FRAME_READER`]). Оба стенда строят приёмник только так, чтобы барьеры кадра совпадали.
    pub fn frame_sink_desc(&self, extent: vk::Extent2D) -> OffscreenFrameSinkDesc {
        OffscreenFrameSinkDesc {
            extent,
            format_policy: self.output_format.storage_policy(),
            frame_slots: self.frame_slots,
            reader: HEADROOM_FRAME_READER,
        }
    }

    /// Проходы установившегося кадра, которые цепочка записывает с такими настройками, в порядке исполнения:
    /// одноразовые (`LutBake`) и подаваемые кадром (`MosaicStage`) здесь не перечисляются.
    pub fn active_passes(&self) -> Vec<HeadroomPass> {
        let mut passes = vec![HeadroomPass::Levels];
        if self.tuning.coupling == DemosaicOutputCoupling::FusedDirect {
            passes.push(HeadroomPass::FusedDemosaicOutput);
            return passes;
        }
        if self.tuning.demosaic.is_single_pass() {
            passes.push(HeadroomPass::SinglePassDemosaic);
        } else {
            passes.extend(
                super::demosaic::MenonPass::ORDER
                    .into_iter()
                    .map(HeadroomPass::Demosaic),
            );
        }
        if self.temporal_denoise.enabled {
            passes.push(HeadroomPass::TemporalDenoise);
        }
        passes.push(HeadroomPass::Output);
        passes
    }

    /// Размер рабочей группы как `LocalSize` (ноль и больше 1024 нитей — ошибка конфига).
    pub fn local_size(&self) -> Result<LocalSize, QualityError> {
        validate_workgroup(self.workgroup_size)
    }
}

/// Проверяет размер рабочей группы.
pub(crate) fn validate_workgroup(size: WorkgroupSizeConfig) -> Result<LocalSize, QualityError> {
    let invocations = u64::from(size.x) * u64::from(size.y);
    if invocations > u64::from(MAX_WORKGROUP_INVOCATIONS) {
        return Err(QualityError::InvalidConfig {
            what: format!(
                "рабочая группа {}x{} больше {MAX_WORKGROUP_INVOCATIONS} нитей",
                size.x, size.y
            ),
        });
    }
    LocalSize::new(size.x, size.y).map_err(|error| QualityError::InvalidConfig {
        what: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_round_trip_through_json() {
        let config = VideoHeadroomConfig::default();
        assert!(config.validate().is_ok());
        let json = serde_json::to_string(&config).unwrap();
        let parsed: VideoHeadroomConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, config);
        // Частичный конфиг дополняется значениями по умолчанию.
        let partial: VideoHeadroomConfig = serde_json::from_str(r#"{"frame_slots": 3}"#).unwrap();
        assert_eq!(partial.frame_slots, 3);
        assert_eq!(
            partial.temporal_denoise,
            VideoHeadroomConfig::default().temporal_denoise
        );
    }

    /// I3-05: умолчание стенда V4 — без прототипа шумодава, и частичный JSON (как секция видоискателя) его не включает.
    #[test]
    fn bench_default_has_no_temporal_denoise_prototype_even_from_partial_json() {
        let default_passes = VideoHeadroomConfig::default().active_passes();
        assert!(
            !default_passes.contains(&HeadroomPass::TemporalDenoise),
            "{default_passes:?}"
        );
        let partial: VideoHeadroomConfig = serde_json::from_str(r#"{"workgroup_size": {"x": 8, "y": 4}}"#).unwrap();
        assert!(!partial.temporal_denoise.enabled);
        assert_eq!(partial.active_passes(), default_passes);
        // Настройки прототипа сохранены: справочный прогон включает его одним полем.
        let reference = VideoHeadroomConfig {
            temporal_denoise: TemporalDenoiseConfig {
                enabled: true,
                ..TemporalDenoiseConfig::default()
            },
            ..VideoHeadroomConfig::default()
        };
        let with_prototype = reference.active_passes();
        assert_eq!(with_prototype.len(), default_passes.len() + 1);
        assert!(with_prototype.contains(&HeadroomPass::TemporalDenoise));
    }

    #[test]
    fn active_passes_follow_demosaic_and_coupling_modes() {
        let product = VideoHeadroomConfig::default().active_passes();
        assert_eq!(product.len(), 10);
        assert!(!product.contains(&HeadroomPass::SinglePassDemosaic));
        assert!(!product.contains(&HeadroomPass::FusedDemosaicOutput));

        let sep = VideoHeadroomConfig {
            tuning: HeadroomTuning {
                demosaic: super::super::tuning::DemosaicVariant::HamiltonAdams,
                ..HeadroomTuning::PRODUCT
            },
            ..VideoHeadroomConfig::default()
        }
        .active_passes();
        assert_eq!(
            sep,
            vec![
                HeadroomPass::Levels,
                HeadroomPass::SinglePassDemosaic,
                HeadroomPass::Output
            ]
        );

        let fused = VideoHeadroomConfig {
            tuning: HeadroomTuning {
                demosaic: super::super::tuning::DemosaicVariant::HalfResGuided,
                coupling: DemosaicOutputCoupling::FusedDirect,
                color_tail: OutputColorTail::LogShaperLut {
                    size: super::super::tuning::LutGridSize::Grid33,
                    white_scheme: super::super::tuning::LutWhiteScheme::DualCenterCorner,
                },
                ..HeadroomTuning::PRODUCT
            },
            ..VideoHeadroomConfig::default()
        }
        .active_passes();
        assert_eq!(fused, vec![HeadroomPass::Levels, HeadroomPass::FusedDemosaicOutput]);
    }

    /// I3-06: явный fp16 + опыт вывода — различимая ошибка конфига; fp16 без опыта и опыт на 10 битах — годны.
    #[test]
    fn output_experiment_with_explicit_half_float_is_a_config_error() {
        use super::super::tuning::{OutputStageSkips, OutputToneModel, StabilizerMock};
        let half_float = VideoHeadroomConfig {
            output_format: QualityOutputFormat::HalfFloat,
            ..VideoHeadroomConfig::default()
        };
        assert!(half_float.validate().is_ok(), "fp16 без опыта работает как раньше");
        let experiments = [
            HeadroomTuning {
                output_skips: OutputStageSkips {
                    tone_base: true,
                    ..OutputStageSkips::NONE
                },
                ..HeadroomTuning::PRODUCT
            },
            HeadroomTuning {
                output_tone_model: OutputToneModel::AgxOnly,
                ..HeadroomTuning::PRODUCT
            },
            HeadroomTuning {
                stabilizer_mock: StabilizerMock::MergedWithOutput,
                ..HeadroomTuning::PRODUCT
            },
        ];
        for tuning in experiments {
            assert!(tuning.is_output_experiment(), "{tuning:?}");
            let broken = VideoHeadroomConfig { tuning, ..half_float };
            assert!(
                matches!(broken.validate(), Err(QualityError::InvalidConfig { ref what }) if what.contains("half_float")),
                "{tuning:?}: {:?}",
                broken.validate()
            );
            let ten_bit = VideoHeadroomConfig {
                tuning,
                ..VideoHeadroomConfig::default()
            };
            assert!(ten_bit.validate().is_ok(), "{tuning:?} на 10 битах");
        }
    }

    /// S1-06: приёмник стенда V4 читает compute, формат и слоты — из конфига.
    #[test]
    fn frame_sink_desc_reads_by_compute_with_config_format_and_slots() {
        let config = VideoHeadroomConfig {
            frame_slots: 3,
            output_format: QualityOutputFormat::HalfFloat,
            ..VideoHeadroomConfig::default()
        };
        let extent = vk::Extent2D { width: 64, height: 32 };
        assert_eq!(
            config.frame_sink_desc(extent),
            OffscreenFrameSinkDesc {
                extent,
                format_policy: StorageFormatPolicy::HalfFloatOnly,
                frame_slots: 3,
                reader: ConsumerStage::Compute,
            }
        );
    }

    #[test]
    fn headroom_chain_defaults_to_the_measured_best_group_while_the_shared_type_keeps_16x16() {
        assert_eq!(VideoHeadroomConfig::default().workgroup_size, HEADROOM_WORKGROUP);
        // Тип `WorkgroupSizeConfig` общий со снимком: его умолчание не менялось.
        assert_eq!(WorkgroupSizeConfig::default(), WorkgroupSizeConfig { x: 16, y: 16 });
        assert!(VideoHeadroomConfig::default().local_size().is_ok());
    }

    #[test]
    fn unknown_fields_are_rejected() {
        assert!(serde_json::from_str::<VideoHeadroomConfig>(r#"{"frame_slot": 2}"#).is_err());
        let typo = r#"{"temporal_denoise": {"enabled": true, "strenght": 0.5, "motion_threshold_sigmas": 3.0,
            "noise_floor": 0.002, "shot_noise_gain": 0.0}}"#;
        assert!(serde_json::from_str::<VideoHeadroomConfig>(typo).is_err());
    }

    #[test]
    fn out_of_range_values_are_config_errors() {
        let no_slots = VideoHeadroomConfig {
            frame_slots: 0,
            ..VideoHeadroomConfig::default()
        };
        assert!(matches!(no_slots.validate(), Err(QualityError::InvalidConfig { .. })));
        for (x, y) in [(64, 32), (0, 8)] {
            let workgroup = VideoHeadroomConfig {
                workgroup_size: WorkgroupSizeConfig { x, y },
                ..VideoHeadroomConfig::default()
            };
            assert!(workgroup.validate().is_err(), "рабочая группа {x}x{y}");
        }
        for broken in [
            TemporalDenoiseConfig {
                strength: 1.0,
                ..TemporalDenoiseConfig::default()
            },
            TemporalDenoiseConfig {
                strength: f32::NAN,
                ..TemporalDenoiseConfig::default()
            },
            TemporalDenoiseConfig {
                motion_threshold_sigmas: 0.0,
                ..TemporalDenoiseConfig::default()
            },
            TemporalDenoiseConfig {
                noise_floor: 0.0,
                ..TemporalDenoiseConfig::default()
            },
            TemporalDenoiseConfig {
                shot_noise_gain: -1.0,
                ..TemporalDenoiseConfig::default()
            },
        ] {
            assert!(broken.validate().is_err(), "{broken:?}");
        }
    }

    #[test]
    fn output_format_maps_to_storage_policy() {
        assert_eq!(
            QualityOutputFormat::PreferTenBitUnorm.storage_policy(),
            StorageFormatPolicy::PreferTenBitUnorm
        );
        assert_eq!(
            QualityOutputFormat::HalfFloat.storage_policy(),
            StorageFormatPolicy::HalfFloatOnly
        );
    }
}
