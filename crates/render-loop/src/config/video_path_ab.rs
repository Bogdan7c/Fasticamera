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

use super::video_performance_hint::VideoPerformanceHint;
use crate::viewfinder::{GpuWorkSuppression, SuppressibleGpuWork};

/// Наибольшее число картинок, которое можно просить у поверхности кодера. Поверхности Android дают `maxImageCount`
/// 8–16; больше — заведомая опечатка (каждая картинка 4K — десятки МБ).
pub const MAX_ENCODER_IMAGE_REQUEST: u32 = 32;

/// Сколько картинок просить у поверхности кодера: настраиваемая форма `VideoEncoderImageCountRequest` (gpu-vulkan).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum EncoderImageCount {
    /// Не меньше `count` картинок (прежний продукт — `count = 5`; на телефоне при `minImageCount = 18` это ровно 18 и
    /// одна одновременно удержанная картинка — для продукта не годится).
    AtLeast { count: u32 },
    /// Минимум поверхности плюс `extra` картинок запаса.
    SurfaceMinimumPlus { extra: u32 },
}

/// Запас картинок кодера сверх `minImageCount` поверхности в продукте.
///
/// Приложение держит захваченными одновременно не больше `выдано − minImageCount + 1` картинок (правило Vulkan; на
/// телефоне `minImageCount = 18`). При запасе 0 это ОДНА картинка, а видеопуть держит две и более сразу: кадр шага и
/// его дубль (фронталка 30 к/с в файле 60), кадр и заполнитель перехода, кадр в полёте и резерв под следующий шаг.
/// Запас 2 даёт три: цена одна-две лишние картинки кодера (4K — около 33 МБ каждая, 1080p — 8 МБ).
pub const PRODUCT_ENCODER_IMAGE_RESERVE: u32 = 2;

impl Default for EncoderImageCount {
    fn default() -> Self {
        Self::SurfaceMinimumPlus {
            extra: PRODUCT_ENCODER_IMAGE_RESERVE,
        }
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

/// Когда кадр экрана отдаётся в `vkQueuePresentKHR` при взведённом видеопути (пакет P3b сессии video 11a).
///
/// Драйвер внутри `vkQueuePresentKHR` ждёт завершения работы GPU над картинкой, если её fence ещё не сигнален: поток
/// рендера стоял в показе (p95 3–4 мс при свободной GPU, 13–18 мс и до 55–75 мс при забитой) и не обрабатывал кадры
/// камеры. В фото-режиме (видеопуть не взведён) показ всегда идёт сразу: поздний захват фото-видоискателя рассчитан
/// на момент отдачи, лишнее пробуждение там сдвинуло бы задержку.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayPresentTiming {
    /// Показ уходит, когда fence кадра сигнален (опрос на пробуждениях потока, их будят события GPU); пока он не ушёл,
    /// новый кадр экрана не начинается (такт пропускается и считается). Продуктовое поведение.
    #[default]
    AfterGpuDone,
    /// Прежнее поведение: показ сразу после сабмита, драйвер при необходимости ждёт GPU внутри вызова.
    ImmediatelyAfterSubmit,
}

/// Все переключатели A/B видеопути.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoPathAbConfig {
    /// Сколько картинок просить у поверхности кодера (действует при следующем подключении кодера).
    pub encoder_image_count: EncoderImageCount,
    /// Как кадр попадает в картинку кодера: прямая запись ISP или перенос (действует при следующем подключении
    /// кодера и взводе видеопути).
    pub encoder_write: EncoderWritePolicy,
    /// Размер превью прямого шага (действует при взводе видеопути).
    pub preview_scale: PreviewScalePolicy,
    /// Когда отдавать кадр экрана в показ при взведённом видеопути (действует сразу на следующем кадре экрана).
    pub display_present: DisplayPresentTiming,
    /// Подсказка системе (ADPF) о работе шага видео: инструмент замера управления частотой GPU (пакет P7). По
    /// умолчанию выключена; значение и состояние сессии попадают в отчёт `video-budget` (`performance_hint`).
    pub performance_hint: VideoPerformanceHint,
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

    #[test]
    fn defaults_are_the_current_product_behaviour() {
        let config = VideoPathAbConfig::default();
        assert_eq!(
            config.encoder_image_count,
            EncoderImageCount::SurfaceMinimumPlus {
                extra: PRODUCT_ENCODER_IMAGE_RESERVE
            }
        );
        assert_eq!(config.encoder_write, EncoderWritePolicy::Direct);
        assert_eq!(config.preview_scale, PreviewScalePolicy::FitScreen);
        assert_eq!(config.display_present, DisplayPresentTiming::AfterGpuDone);
        assert_eq!(config.performance_hint, VideoPerformanceHint::Off);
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
    fn section_is_read_by_name_keeps_defaults_and_rejects_unknown_keys() {
        let empty: VideoPathAbConfig = serde_json::from_str("{}").expect("пустая секция");
        assert_eq!(empty, VideoPathAbConfig::default());
        let parsed: VideoPathAbConfig = serde_json::from_str(
            r#"{
                "encoder_image_count": {"surface_minimum_plus": {"extra": 3}},
                "initial_gpu_work_suppression": ["screen_presentation", "color_scopes"]
            }"#,
        )
        .expect("полная секция");
        assert_eq!(
            parsed.encoder_image_count,
            EncoderImageCount::SurfaceMinimumPlus { extra: 3 }
        );
        let mask = parsed.initial_suppression_mask();
        assert!(mask.suppresses(SuppressibleGpuWork::ScreenPresentation));
        assert!(mask.suppresses(SuppressibleGpuWork::ColorScopes));
        assert!(!mask.suppresses(SuppressibleGpuWork::UiOverlayDrawing));
        assert!(serde_json::from_str::<VideoPathAbConfig>(r#"{"encoder_wait": "no_wait"}"#).is_err());
        // Удалённые переключатели больше не принимаются: старый JSON не должен молча «работать» без эффекта.
        for removed in [
            r#"{"encoder_image_wait":"no_wait"}"#,
            r#"{"encoder_present":"immediately_after_submit"}"#,
            r#"{"step_budget":"unlimited"}"#,
        ] {
            assert!(serde_json::from_str::<VideoPathAbConfig>(removed).is_err(), "{removed}");
        }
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

    #[test]
    fn display_present_is_read_from_json_by_its_stable_names_and_unknown_names_are_rejected() {
        let after: VideoPathAbConfig = serde_json::from_str(r#"{"display_present":"after_gpu_done"}"#).expect("json");
        assert_eq!(after.display_present, DisplayPresentTiming::AfterGpuDone);
        let immediately: VideoPathAbConfig =
            serde_json::from_str(r#"{"display_present":"immediately_after_submit"}"#).expect("json");
        assert_eq!(
            immediately.display_present,
            DisplayPresentTiming::ImmediatelyAfterSubmit
        );
        assert!(serde_json::from_str::<VideoPathAbConfig>(r#"{"display_present":"later"}"#).is_err());
    }
}
