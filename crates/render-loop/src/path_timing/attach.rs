//! Замер подключения кодера к видеопути (одно значение на запись, не на кадр).
//!
//! Подключение приёмника кодера (`AttachEncoder`) раньше целиком шло на потоке рендера и останавливало его на
//! 85–640 мс в начале каждой записи 4K: за это время кадры камеры копились и терялись. Тяжёлая часть (поверхность,
//! swapchain на 18 картинок 4K, компоновщики) теперь строится на служебном потоке, а потоку рендера остаются
//! только запуск и установка готового приёмника. Замер разделяет эти части, чтобы на телефоне было видно, где
//! остались миллисекунды: на служебном потоке (безопасно) или на потоке рендера (дефект).

use std::time::Duration;

/// Стадии построения цели кодера на служебном потоке (зеркало стадий `gpu-vulkan`: статус не зависит от его типов).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncoderTargetBuildStages {
    /// `vkCreate*SurfaceKHR` поверх окна кодера.
    pub surface_create: Duration,
    /// Запрос возможностей, форматов и свойств форматов поверхности.
    pub surface_query: Duration,
    /// `vkCreateSwapchainKHR` (драйвер выделяет память картинок).
    pub swapchain_create: Duration,
    /// Картинки swapchain и их представления.
    pub images_and_views: Duration,
    /// Компоновщик картинки кодера (дескрипторы и пайплайн).
    pub compositor: Duration,
    /// Семафоры acquire и показа, пул fence'ов показа.
    pub sync_objects: Duration,
    /// Компоновщик `Dual-Cam` PiP, собираемый заранее (нулевая стадия, если прямой записи нет).
    pub pip_compositor: Duration,
    /// Построение цели целиком.
    pub total: Duration,
}

impl From<gpu_vulkan::video_encoder_target::VideoEncoderAttachTimings> for EncoderTargetBuildStages {
    fn from(timings: gpu_vulkan::video_encoder_target::VideoEncoderAttachTimings) -> Self {
        Self {
            surface_create: timings.surface_create,
            surface_query: timings.surface_query,
            swapchain_create: timings.swapchain_create,
            images_and_views: timings.images_and_views,
            compositor: timings.compositor,
            sync_objects: timings.sync_objects,
            pip_compositor: timings.pip_compositor,
            total: timings.total,
        }
    }
}

/// Подключение кодера по частям: что осталось на потоке рендера и что ушло на служебный поток.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncoderAttachTiming {
    /// Номер подключения с запуска потока (1 — первое): отличает свежий замер от оставшегося от прошлой записи.
    pub attach_number: u64,
    /// Синхронная часть команды на потоке рендера: проверка запроса и запуск задания. Должна быть доли миллисекунды.
    pub command_on_render_thread: Duration,
    /// От запуска задания до начала его работы на служебном потоке (старт потока).
    pub job_start_delay: Duration,
    /// Стадии построения цели на служебном потоке. Не нагружают поток рендера.
    pub build: EncoderTargetBuildStages,
    /// Служебный поток отдал результат: сколько работал, включая приёмник кодера вокруг цели (>= `build.total`).
    pub job_total: Duration,
    /// От готовности приёмника до его установки потоком рендера (ожидание ближайшего пробуждения).
    pub ready_to_install: Duration,
    /// Установка готового приёмника в видеопуть на потоке рендера (должна быть доли миллисекунды).
    pub install_on_render_thread: Duration,
    /// От получения команды до подключённого кодера: сколько запись ждала готовности (сдвиг начала записи).
    pub command_to_installed: Duration,
}
