//! Настройки Vulkan-бэкенда показа. Всё, что можно подкрутить, — поле, а не константа в логике.

use std::num::NonZeroUsize;
use std::time::Duration;

use gpu_vulkan::error::GpuError;
use gpu_vulkan::swapchain::{
    ColorDepthPreference, DisplayColorPreference, DisplayColorReport, DisplayTargetConfig, FramesInFlight,
};
use gpu_vulkan::validation::ValidationMode;

use super::present_time::PresentTimePolicy;
use crate::config::look_lut;
use crate::config::{
    DisplayColorConfig, RenderLoopConfig, StillDevelopConfig, UiOverlayConfig, UnchangedFrameConfig, VideoPathAbConfig,
    VideoStepsConfig, ViewfinderConfig,
};
use crate::pipeline_cache_store::{PipelineCacheConfig, SharedPipelineCacheStore};

/// Параметры [`super::VulkanDisplayBackend`].
#[derive(Debug, Clone)]
pub struct VulkanBackendConfig {
    /// Режим validation-слоя (в релизе `Disabled`, в debug и на ПК-стенде — `FULL`).
    pub validation: ValidationMode,
    /// Сколько кадров одновременно в полёте (из `RenderLoopConfig::frames_in_flight`).
    pub frames_in_flight: FramesInFlight,
    /// Сколько ждать картинку swapchain (из `RenderLoopConfig::acquire_timeout_ms`).
    pub acquire_timeout: Duration,
    /// Бюджет ожидания GPU при пересоздании и отсоединении цепочки (из `RenderLoopConfig::teardown_timeout_ms`): истёк — объекты не
    /// уничтожаются, `detach` сообщает об ошибке.
    pub teardown_timeout: Duration,
    /// Предпочтение глубины цвета swapchain.
    pub color_depth: ColorDepthPreference,
    /// Сколько ещё не вычерпанных соответствий «id показа -> номер кадра потока» хранить.
    /// Нужно, чтобы связать записи display timing с кадрами; на ПК-стенде (записей нет)
    /// ограничение не даёт таблице расти бесконечно.
    pub presentation_history_capacity: usize,
    /// Упреждение желаемого времени показа, доля периода (из `RenderLoopConfig::present_time_lead_ratio`).
    pub present_time_lead_ratio: f64,
    /// Период обновления, пока драйвер не сообщил реальный (из `RenderLoopConfig::expected_refresh_period`).
    pub fallback_refresh_period: Duration,
    /// Сколько записей «показ — метка сенсора» хранить для расчёта задержки «сенсор -> дисплей»
    /// (только показ кадров камеры). Должно покрывать интервал опроса диагностики.
    pub camera_present_history_capacity: usize,
    /// Сколько импортов буферов камеры кэш держит ДО первого кадра (только Android). Это начальное значение: с первым
    /// лизингом ёмкость выводится из размера пула `AImageReader` этого кадра и дальше следует за ним
    /// (`camera_import_sizing`), поэтому настраивать её под режим не нужно и нельзя.
    pub camera_import_cache_capacity: NonZeroUsize,
    /// Какое цветовое пространство просить у цепочки показа (из `RenderLoopConfig::display_color`).
    pub display_color: DisplayColorPreference,
    /// Видоискатель камеры (из `RenderLoopConfig::viewfinder`).
    pub viewfinder: ViewfinderConfig,
    /// UI и стекло поверх видоискателя (из `RenderLoopConfig::ui_overlay`).
    pub ui_overlay: UiOverlayConfig,
    /// Пропуск тиков без изменений картинки (из `RenderLoopConfig::unchanged_frame`).
    pub unchanged_frame: UnchangedFrameConfig,
    /// Снимок без задержки затвора (из `RenderLoopConfig::still`).
    pub still: StillDevelopConfig,
    /// Кэш пайплайнов между запусками: хранилище, интервал сохранения, предел размера файла.
    pub pipeline_cache: PipelineCacheConfig,
    /// Переключатели A/B видеопути (из `RenderLoopConfig::video_path_ab`): умолчания равны продуктовому поведению.
    pub video_path_ab: VideoPathAbConfig,
    /// Шаги видео (из `RenderLoopConfig::video_steps`): бэкенд читает из секции предел шагов за пробуждение.
    pub video_steps: VideoStepsConfig,
    /// Суммы кадров экрана и кодера (только ПК, `sim-10`). `None` — ни копий картинок, ни памяти под них.
    #[cfg(not(target_os = "android"))]
    pub frame_sums: Option<super::frame_sums::SharedFrameSumSink>,
    /// Темп «как на телефоне» пошагового прогона (только ПК, E51): когда учитывать ответы видеокарты. `None` — как
    /// только готовы.
    #[cfg(not(target_os = "android"))]
    pub answer_schedule: Option<shell_contract::answer_schedule::SharedAnswerSchedule>,
    /// Повтор записанной сцены глазами белой (только ПК, sim-11). `None` — камера открыта вместе с приложением.
    #[cfg(not(target_os = "android"))]
    pub white_replay: Option<crate::viewfinder::white_replay::WhiteReplay>,
    /// Где у проигрывателя начинается материал сцены (только ПК, sim-11): на этом кадре память алгоритмов начинается
    /// заново. `None` — кадры идут не из записи.
    #[cfg(not(target_os = "android"))]
    pub material_start: Option<shell_contract::material_start::MaterialStart>,
    /// Кадры-эталоны RAW-сцены (FR124). `None` — их некому заказать; закрытый обмен копий и памяти не даёт.
    pub reference_frames: Option<crate::reference_frames::SharedReferenceExchange>,
    /// Каким пространством считать экран (повтор сцены без окна берёт его из сцены); обычно — как у поверхности.
    pub color_report: DisplayColorReport,
}

impl VulkanBackendConfig {
    /// Подключает хранилище кэша пайплайнов (приложение: файл в папке приложения).
    #[must_use]
    pub fn with_pipeline_cache_store(mut self, store: SharedPipelineCacheStore) -> Self {
        self.pipeline_cache.store = Some(store);
        self
    }

    /// Включает суммы кадров: каждый кадр экрана и каждый кадр кодера копируется в память процессора и его CRC32C
    /// уходит приёмнику. Только ПК.
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub fn with_frame_sums(mut self, sink: super::frame_sums::SharedFrameSumSink) -> Self {
        self.frame_sums = Some(sink);
        self
    }

    /// Задаёт расписание учёта ответов видеокарты (пошаговый прогон с темпом телефона).
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub fn with_answer_schedule(mut self, schedule: shell_contract::answer_schedule::SharedAnswerSchedule) -> Self {
        self.answer_schedule = Some(schedule);
        self
    }

    /// Повтор записанной сцены: белая продолжается, а в темпе телефона обмены с движком идут по его кадрам.
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub fn with_white_replay(mut self, replay: crate::viewfinder::white_replay::WhiteReplay) -> Self {
        self.white_replay = Some(replay);
        self
    }

    /// Повтор записанной сцены: проигрыватель называет первый кадр материала.
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub fn with_material_start(mut self, start: shell_contract::material_start::MaterialStart) -> Self {
        self.material_start = Some(start);
        self
    }

    /// Задаёт пространство, в котором приложение считает картинку экрана, вместо названного поверхностью.
    #[must_use]
    pub fn with_color_report(mut self, color_report: DisplayColorReport) -> Self {
        self.color_report = color_report;
        self
    }

    /// Подключает обмен кадрами-эталонами: по открытой заявке шаги видео копируют картинку цепочки.
    #[must_use]
    pub fn with_reference_frames(mut self, exchange: crate::reference_frames::SharedReferenceExchange) -> Self {
        self.reference_frames = Some(exchange);
        self
    }

    /// Запас таблицы показов по умолчанию: при 120 Гц это ~2 секунды, с избытком больше
    /// интервала опроса диагностики (250 мс).
    pub const DEFAULT_PRESENTATION_HISTORY_CAPACITY: usize = 256;

    /// История показов кадров камеры по умолчанию: ~2 секунды при 60 к/с, с запасом над опросом диагностики.
    pub const DEFAULT_CAMERA_PRESENT_HISTORY_CAPACITY: usize = 128;

    /// Начальная ёмкость кэша импортов буферов камеры (до первого кадра). Размер под реальный пул `AImageReader`
    /// кэш берёт сам из лизинга; константа пул не описывает (на 4K60 пул 37 буферов).
    pub const DEFAULT_CAMERA_IMPORT_CACHE_CAPACITY: NonZeroUsize = match NonZeroUsize::new(12) {
        Some(capacity) => capacity,
        None => NonZeroUsize::MIN,
    };

    /// Собирает настройки бэкенда из конфигурации потока рендера.
    /// Неверное `frames_in_flight` (0 или больше предела gpu-vulkan) — `InvalidArgument`.
    pub fn from_render_config(config: &RenderLoopConfig, validation: ValidationMode) -> Result<Self, GpuError> {
        let frames_in_flight = FramesInFlight::new(usize::try_from(config.frames_in_flight).unwrap_or(usize::MAX))?;
        // Предел таблицы вида — один источник (модель вида): видоискатель, стенд и снимок получают его одинаково.
        let (viewfinder, still) = look_lut::apply_single_source(&config.viewfinder, &config.still);
        Ok(Self {
            validation,
            frames_in_flight,
            acquire_timeout: config.acquire_timeout(),
            teardown_timeout: config.teardown_timeout(),
            color_depth: ColorDepthPreference::PreferTenBit,
            presentation_history_capacity: Self::DEFAULT_PRESENTATION_HISTORY_CAPACITY,
            present_time_lead_ratio: config.present_time_lead_ratio,
            fallback_refresh_period: config.expected_refresh_period(),
            camera_present_history_capacity: Self::DEFAULT_CAMERA_PRESENT_HISTORY_CAPACITY,
            camera_import_cache_capacity: Self::DEFAULT_CAMERA_IMPORT_CACHE_CAPACITY,
            display_color: match config.display_color {
                DisplayColorConfig::PreferDisplayP3 => DisplayColorPreference::PreferDisplayP3,
                DisplayColorConfig::SrgbOnly => DisplayColorPreference::SrgbOnly,
            },
            viewfinder,
            ui_overlay: config.ui_overlay,
            unchanged_frame: config.unchanged_frame,
            still,
            pipeline_cache: PipelineCacheConfig::default(),
            video_path_ab: config.video_path_ab.clone(),
            video_steps: config.video_steps,
            #[cfg(not(target_os = "android"))]
            frame_sums: None,
            #[cfg(not(target_os = "android"))]
            answer_schedule: None,
            #[cfg(not(target_os = "android"))]
            white_replay: None,
            #[cfg(not(target_os = "android"))]
            material_start: None,
            reference_frames: None,
            color_report: DisplayColorReport::AsSurface,
        })
    }

    /// Правило выбора желаемого времени показа для сессии показа.
    pub(super) fn present_time_policy(&self) -> PresentTimePolicy {
        PresentTimePolicy {
            lead_ratio: self.present_time_lead_ratio,
            fallback_refresh_period: self.fallback_refresh_period,
        }
    }

    /// Настройки цели показа для surface заданного размера.
    pub(super) fn display_target_config(&self, size: shell_contract::surface::SurfaceSize) -> DisplayTargetConfig {
        DisplayTargetConfig {
            frames_in_flight: self.frames_in_flight,
            acquire_timeout: self.acquire_timeout,
            teardown_timeout: self.teardown_timeout,
            present_fence_capacity: DisplayTargetConfig::DEFAULT_PRESENT_FENCE_CAPACITY,
            color_depth: self.color_depth,
            // ISP видоискателя кодирует выход в пространстве, которое выбрала цепочка (сессия 07).
            display_color: self.display_color,
            requested_size: Some(size),
            color_report: self.color_report,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Предел таблицы вида один: `look_model.max_lut_size` попадает в буферы видоискателя, стенда V4 и снимка.
    #[test]
    fn look_lut_limit_of_the_model_reaches_viewfinder_bench_and_still_buffers() {
        let mut render = RenderLoopConfig::default();
        render.viewfinder.look_model.max_lut_size = 17;
        // Владелец меняет только предел модели: остальные три поля не заданы (умолчание) — это не конфликт...
        render.validate().expect("предел модели без своих чисел в трёх местах");
        // ...а своё число в одном из них, не равное модели, — отказ конфига, не молчаливая подмена.
        let mut conflicting = render.clone();
        conflicting.still.photo.look_lut.max_size = 9;
        assert!(matches!(
            conflicting.validate(),
            Err(crate::config::ConfigError::LookLutLimit(_))
        ));
        let config = VulkanBackendConfig::from_render_config(&render, ValidationMode::Disabled).expect("конфиг");
        assert_eq!(config.viewfinder.isp.look_lut.max_size, 17);
        assert_eq!(config.viewfinder.headroom_bench.look_lut.max_size, 17);
        assert_eq!(config.still.photo.look_lut.max_size, 17);
        // Согласованное явное значение (во всех трёх местах то же число, что в модели) тоже проходит.
        let mut explicit = render.clone();
        explicit.viewfinder.isp.look_lut.max_size = 17;
        explicit.viewfinder.headroom_bench.look_lut.max_size = 17;
        explicit.still.photo.look_lut.max_size = 17;
        explicit.validate().expect("согласованный предел");
    }

    #[test]
    fn config_is_taken_from_render_loop_config() {
        let render = RenderLoopConfig {
            frames_in_flight: 3,
            acquire_timeout_ms: 70,
            // Не значение по умолчанию: тест доказывает, что поле берётся из конфига потока.
            teardown_timeout_ms: 120,
            ui_overlay: UiOverlayConfig {
                pyramid: ui_render_vulkan::BackdropPyramidConfig {
                    levels: 2,
                    ..ui_render_vulkan::BackdropPyramidConfig::default()
                },
                ..UiOverlayConfig::default()
            },
            ..RenderLoopConfig::default()
        };
        let config =
            VulkanBackendConfig::from_render_config(&render, ValidationMode::Disabled).expect("корректный конфиг");
        assert_eq!(
            config.ui_overlay.pyramid.levels, 2,
            "секция ui_overlay — из конфига потока"
        );
        assert_eq!(config.frames_in_flight.get(), 3);
        assert_eq!(config.acquire_timeout, Duration::from_millis(70));
        assert_eq!(
            config.teardown_timeout,
            Duration::from_millis(120),
            "бюджет освобождения — из конфига потока"
        );
        assert_eq!(config.validation, ValidationMode::Disabled);
        assert_eq!(
            config.display_color,
            DisplayColorPreference::PreferDisplayP3,
            "по умолчанию просим Display P3"
        );
        let srgb = RenderLoopConfig {
            display_color: DisplayColorConfig::SrgbOnly,
            ..RenderLoopConfig::default()
        };
        let config =
            VulkanBackendConfig::from_render_config(&srgb, ValidationMode::Disabled).expect("корректный конфиг");
        assert_eq!(
            config
                .display_target_config(shell_contract::surface::SurfaceSize {
                    width_px: 4,
                    height_px: 4
                })
                .display_color,
            DisplayColorPreference::SrgbOnly,
            "выбор пространства доходит до цели показа"
        );
    }

    #[test]
    fn unchanged_frame_section_is_taken_from_render_loop_config() {
        let render = RenderLoopConfig {
            unchanged_frame: UnchangedFrameConfig {
                policy: crate::config::UnchangedFramePolicy::AlwaysRedraw,
                max_consecutive_skips: 3,
            },
            ..RenderLoopConfig::default()
        };
        let config =
            VulkanBackendConfig::from_render_config(&render, ValidationMode::Disabled).expect("корректный конфиг");
        assert_eq!(config.unchanged_frame, render.unchanged_frame);
        let product = VulkanBackendConfig::from_render_config(&RenderLoopConfig::default(), ValidationMode::Disabled)
            .expect("корректный конфиг");
        assert_eq!(
            product.unchanged_frame.policy,
            crate::config::UnchangedFramePolicy::AlwaysRedraw,
            "по умолчанию тики рисуются все: пропуск включается явно (решение 214, ждёт замера)"
        );
    }

    #[test]
    fn invalid_frames_in_flight_is_rejected() {
        for invalid in [0, 1000] {
            let render = RenderLoopConfig {
                frames_in_flight: invalid,
                ..RenderLoopConfig::default()
            };
            assert!(
                matches!(
                    VulkanBackendConfig::from_render_config(&render, ValidationMode::FULL),
                    Err(GpuError::InvalidArgument { .. })
                ),
                "frames_in_flight = {invalid}"
            );
        }
    }
}
