//! Секция `video_path_ab` конфига потока рендера: переключатели A/B видеопути (сессия video 11a).
//!
//! Зачем. Запись 4K60 теряет кадры, а причина ищется замером, а не догадкой. Для этого каждый из механизмов,
//! которые «подозреваются», можно выключить отдельно, не пересобирая приложение: сценарий (или параметр запуска)
//! кладёт нужное значение в конфиг потока, а измеритель (`path_timing`) показывает, что изменилось.
//!
//! Все значения по умолчанию равны текущему продуктовому поведению: без этой секции в JSON ничего не меняется.
//! Применённые значения поток рендера отдаёт в статусе (`VideoPathTiming::switches`), чтобы сценарий мог
//! доказать, что состояние действует, а не только что команда доставлена. Переключатели выражены перечислениями,
//! а не `bool`: на месте вызова видно, что именно включено.

use serde::{Deserialize, Serialize};

use crate::viewfinder::{GpuWorkSuppression, SuppressibleGpuWork};

/// Наибольшее число картинок, которое можно просить у поверхности кодера. Поверхности Android дают `maxImageCount`
/// 8–16; больше — заведомая опечатка (каждая картинка 4K — десятки МБ).
pub const MAX_ENCODER_IMAGE_REQUEST: u32 = 32;

/// Ждать ли освобождения картинки кодера перед шагом (механизм «P6-1», `image_reservation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderImageWait {
    /// Не ждать: шаг идёт сразу, и кадр, которому не досталось картинки, честно теряется как `EncoderBusy`.
    NoWait,
    /// Ждать одно пробуждение (~17 мс): кадр остаётся в очереди видоискателя. Продуктовое поведение.
    #[default]
    WaitOneWake,
}

impl EncoderImageWait {
    /// Сколько пробуждений подряд шаг может ждать картинку кодера. Обязано оставаться меньше `max_queued` очереди
    /// видоискателя (иначе ждущий кадр вытесняется следующим): это проверяет тест модуля.
    pub const fn max_wait_wakes(self) -> u32 {
        match self {
            Self::NoWait => 0,
            Self::WaitOneWake => 1,
        }
    }
}

/// Когда показывать картинку кодера (`vkQueuePresentKHR`) после сабмита шага (механизм «P6-2», `deferred_present`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderPresentTiming {
    /// После завершения шага на GPU, на ближайшем пробуждении: окно кодера не ждёт внутри показа. Продукт.
    #[default]
    AfterStepDone,
    /// Сразу после сабмита (как до отложенного показа): `vkQueuePresentKHR` может ждать fence прошлой картинки.
    ImmediatelyAfterSubmit,
}

/// Предел шагов видео за одно пробуждение потока (механизм «P6-3», `step_budget`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepBudgetPolicy {
    /// Не больше одного оборота кольца шагов за пробуждение: поток возвращается к командам и тику. Продукт.
    #[default]
    OneRingTurnPerWake,
    /// Без предела: шаги идут, пока есть кадр в очереди и свободный слот кольца.
    Unlimited,
}

/// Сколько картинок просить у поверхности кодера: настраиваемая форма `VideoEncoderImageCountRequest` (gpu-vulkan).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum EncoderImageCount {
    /// Не меньше `count` картинок. Продукт — `count = 5`.
    AtLeast { count: u32 },
    /// Минимум поверхности плюс `extra` картинок запаса.
    SurfaceMinimumPlus { extra: u32 },
}

impl Default for EncoderImageCount {
    fn default() -> Self {
        Self::AtLeast { count: 5 }
    }
}

/// Как готовый кадр попадает в картинку кодера (блок P2 сессии video 11a: «ноль копий от сенсора до кодера»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderWritePolicy {
    /// Хвост ISP пишет кадр прямо в картинку кодера, когда это возможно (запись задней камерой, окно без подрезки и
    /// поворота); во всех остальных случаях — прежний путь. Продуктовое поведение. Swapchain кодера просит `STORAGE`.
    #[default]
    Direct,
    /// Swapchain просит `STORAGE`, но кадр по-прежнему идёт через собственную картинку цепочки и перенос. Нужен для
    /// замера: отделяет цену самого флага `STORAGE` (раскладка и сжатие картинок драйвера) от цены прямой записи.
    CopyWithStorageUsage,
    /// Всё как до прямой записи: `STORAGE` не просится, прямые пайплайны не собираются, перенос всегда.
    Copy,
}

impl EncoderWritePolicy {
    /// Просить ли у swapchain кодера `STORAGE` (если поверхность, формат и устройство это допускают).
    pub const fn requests_storage_usage(self) -> bool {
        matches!(self, Self::Direct | Self::CopyWithStorageUsage)
    }

    /// Пускать ли шаг прямой записью (когда остальные условия выполнены): только политика `Direct`.
    pub const fn routes_directly(self) -> bool {
        matches!(self, Self::Direct)
    }

    /// Собирать ли прямые пайплайны ISP (при прямой записи они единственные, кто пишет в картинку кодера).
    pub const fn builds_direct_pipelines(self) -> bool {
        matches!(self, Self::Direct)
    }
}

/// Какого размера превью («картинка для показа») пишет прямой шаг (блок P2 сессии video 11a).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewScalePolicy {
    /// От размера окна показа: половинное превью, если оно всё ещё не меньше области видоискателя на экране в
    /// пикселях (4K на экране 1080 в ширину), иначе полное (1080p, 720p). Продуктовое поведение.
    #[default]
    FitScreen,
    /// Всегда полное превью (замер цены `Full` против `Half`).
    AlwaysFull,
    /// Всегда половинное превью (замер той же цены с другой стороны; на мелком файле экран будет мыльнее).
    AlwaysHalf,
}

/// Все переключатели A/B видеопути.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoPathAbConfig {
    /// Ожидание картинки кодера до шага.
    pub encoder_image_wait: EncoderImageWait,
    /// Момент показа картинки кодера.
    pub encoder_present: EncoderPresentTiming,
    /// Предел шагов за пробуждение.
    pub step_budget: StepBudgetPolicy,
    /// Сколько картинок просить у поверхности кодера (действует при следующем подключении кодера).
    pub encoder_image_count: EncoderImageCount,
    /// Как кадр попадает в картинку кодера: прямая запись ISP или перенос (действует при следующем подключении
    /// кодера и взводе видеопути).
    pub encoder_write: EncoderWritePolicy,
    /// Размер превью прямого шага (действует при взводе видеопути).
    pub preview_scale: PreviewScalePolicy,
    /// Какие работы GPU подавлены СО СТАРТА (то же, что команда `SuppressGpuWork`, но задаётся параметром запуска).
    /// Пусто — продукт. Повторы безвредны.
    pub initial_gpu_work_suppression: Vec<SuppressibleGpuWork>,
}

impl VideoPathAbConfig {
    /// Начальная маска подавления работ GPU.
    pub fn initial_suppression_mask(&self) -> GpuWorkSuppression {
        self.initial_gpu_work_suppression
            .iter()
            .fold(GpuWorkSuppression::NONE, |mask, work| mask.suppressing(*work))
    }

    /// Проверяет числа секции; ошибка называет поле.
    pub fn validate(&self) -> Result<(), VideoPathAbConfigError> {
        let (count_ok, value) = match self.encoder_image_count {
            EncoderImageCount::AtLeast { count } => ((1..=MAX_ENCODER_IMAGE_REQUEST).contains(&count), count),
            EncoderImageCount::SurfaceMinimumPlus { extra } => (extra <= MAX_ENCODER_IMAGE_REQUEST, extra),
        };
        if !count_ok {
            return Err(VideoPathAbConfigError::EncoderImageCountOutOfRange { value });
        }
        Ok(())
    }
}

/// Что не так в секции `video_path_ab`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VideoPathAbConfigError {
    /// Число картинок кодера вне допустимого диапазона.
    #[error(
        "video_path_ab.encoder_image_count = {value}: нужно от 1 до {MAX_ENCODER_IMAGE_REQUEST} (для запаса — от 0 до {MAX_ENCODER_IMAGE_REQUEST})"
    )]
    EncoderImageCountOutOfRange { value: u32 },
}

#[cfg(test)]
mod tests {
    use super::*;
    use raw_frame_stream::JitterBufferConfig;

    #[test]
    fn defaults_are_the_current_product_behaviour() {
        let config = VideoPathAbConfig::default();
        assert_eq!(config.encoder_image_wait, EncoderImageWait::WaitOneWake);
        assert_eq!(config.encoder_present, EncoderPresentTiming::AfterStepDone);
        assert_eq!(config.step_budget, StepBudgetPolicy::OneRingTurnPerWake);
        assert_eq!(config.encoder_image_count, EncoderImageCount::AtLeast { count: 5 });
        assert_eq!(config.encoder_write, EncoderWritePolicy::Direct);
        assert_eq!(config.preview_scale, PreviewScalePolicy::FitScreen);
        assert!(config.initial_suppression_mask().is_none());
        assert_eq!(config.validate(), Ok(()));
    }

    #[test]
    fn each_encoder_write_policy_decides_storage_usage_and_direct_pipelines_separately() {
        let table = [
            (EncoderWritePolicy::Direct, true, true),
            (EncoderWritePolicy::CopyWithStorageUsage, true, false),
            (EncoderWritePolicy::Copy, false, false),
        ];
        for (policy, storage, pipelines) in table {
            assert_eq!(policy.requests_storage_usage(), storage, "{policy:?}");
            assert_eq!(policy.builds_direct_pipelines(), pipelines, "{policy:?}");
        }
        let parsed: VideoPathAbConfig = serde_json::from_str(r#"{"encoder_write":"copy_with_storage_usage"}"#).unwrap();
        assert_eq!(parsed.encoder_write, EncoderWritePolicy::CopyWithStorageUsage);
    }

    #[test]
    fn the_preview_scale_names_in_the_config_json_are_the_documented_ones() {
        for (text, policy) in [
            ("fit_screen", PreviewScalePolicy::FitScreen),
            ("always_full", PreviewScalePolicy::AlwaysFull),
            ("always_half", PreviewScalePolicy::AlwaysHalf),
        ] {
            let parsed: VideoPathAbConfig = serde_json::from_str(&format!(r#"{{"preview_scale":"{text}"}}"#)).unwrap();
            assert_eq!(parsed.preview_scale, policy, "{text}");
        }
        assert!(serde_json::from_str::<VideoPathAbConfig>(r#"{"preview_scale":"huge"}"#).is_err());
    }

    #[test]
    fn every_image_wait_stays_below_the_viewfinder_queue_capacity() {
        // Ждущий кадр не должен вытесняться следующим: ожидание обязано быть короче очереди видоискателя.
        let queue = JitterBufferConfig::default().max_queued;
        for wait in [EncoderImageWait::NoWait, EncoderImageWait::WaitOneWake] {
            assert!(
                wait.max_wait_wakes() < queue,
                "{wait:?}: {} >= {queue}",
                wait.max_wait_wakes()
            );
        }
    }

    #[test]
    fn section_is_read_by_name_keeps_defaults_and_rejects_unknown_keys() {
        let empty: VideoPathAbConfig = serde_json::from_str("{}").expect("пустая секция");
        assert_eq!(empty, VideoPathAbConfig::default());
        let parsed: VideoPathAbConfig = serde_json::from_str(
            r#"{
                "encoder_image_wait": "no_wait",
                "encoder_present": "immediately_after_submit",
                "step_budget": "unlimited",
                "encoder_image_count": {"surface_minimum_plus": {"extra": 3}},
                "initial_gpu_work_suppression": ["screen_presentation", "color_scopes"]
            }"#,
        )
        .expect("полная секция");
        assert_eq!(parsed.encoder_image_wait, EncoderImageWait::NoWait);
        assert_eq!(parsed.encoder_present, EncoderPresentTiming::ImmediatelyAfterSubmit);
        assert_eq!(parsed.step_budget, StepBudgetPolicy::Unlimited);
        assert_eq!(
            parsed.encoder_image_count,
            EncoderImageCount::SurfaceMinimumPlus { extra: 3 }
        );
        let mask = parsed.initial_suppression_mask();
        assert!(mask.suppresses(SuppressibleGpuWork::ScreenPresentation));
        assert!(mask.suppresses(SuppressibleGpuWork::ColorScopes));
        assert!(!mask.suppresses(SuppressibleGpuWork::UiOverlayDrawing));
        assert!(serde_json::from_str::<VideoPathAbConfig>(r#"{"encoder_wait": "no_wait"}"#).is_err());
        assert!(serde_json::from_str::<VideoPathAbConfig>(r#"{"step_budget": "huge"}"#).is_err());
    }

    #[test]
    fn out_of_range_image_counts_are_rejected_with_the_value() {
        for (count, value) in [
            (EncoderImageCount::AtLeast { count: 0 }, 0),
            (
                EncoderImageCount::AtLeast {
                    count: MAX_ENCODER_IMAGE_REQUEST + 1,
                },
                MAX_ENCODER_IMAGE_REQUEST + 1,
            ),
            (
                EncoderImageCount::SurfaceMinimumPlus {
                    extra: MAX_ENCODER_IMAGE_REQUEST + 1,
                },
                MAX_ENCODER_IMAGE_REQUEST + 1,
            ),
        ] {
            let config = VideoPathAbConfig {
                encoder_image_count: count,
                ..VideoPathAbConfig::default()
            };
            assert_eq!(
                config.validate(),
                Err(VideoPathAbConfigError::EncoderImageCountOutOfRange { value })
            );
        }
        let zero_extra = VideoPathAbConfig {
            encoder_image_count: EncoderImageCount::SurfaceMinimumPlus { extra: 0 },
            ..VideoPathAbConfig::default()
        };
        assert_eq!(zero_extra.validate(), Ok(()), "ровно минимум поверхности — допустимо");
    }
}
