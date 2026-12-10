//! Длительности стадий подключения цели кодера (одно значение на подключение, не на кадр).
//!
//! Подключение цели — самая тяжёлая единовременная работа старта записи: `VkSurfaceKHR`, запрос возможностей
//! поверхности, swapchain на десяток картинок 4K, представления, пайплайны компоновщиков. Цель строится вне потока
//! рендера, но замер нужен всё равно: по нему на телефоне видно, какая именно стадия съела время, и сколько
//! стартовое окно записи составляет сама работа драйвера.

use std::time::{Duration, Instant};

/// Сколько заняла каждая стадия подключения цели. Стадии не пересекаются; сумма стадий не больше `total`
/// (остаток — мелочи между стадиями: сбор `info`, журнал).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoEncoderAttachTimings {
    /// `vkCreate*SurfaceKHR` поверх окна кодера.
    pub surface_create: Duration,
    /// Запрос возможностей, форматов поверхности и свойств форматов (`vkGetPhysicalDeviceSurface*`).
    pub surface_query: Duration,
    /// `vkCreateSwapchainKHR`: драйвер выделяет память картинок (у телефона — через gralloc, самая тяжёлая стадия).
    pub swapchain_create: Duration,
    /// `vkGetSwapchainImagesKHR` и `vkCreateImageView` на каждую картинку.
    pub images_and_views: Duration,
    /// Компоновщик картинки кодера: набор дескрипторов и графический пайплайн (из кэша пайплайнов или с компиляцией).
    pub compositor: Duration,
    /// Семафоры acquire и показа, пул fence'ов показа.
    pub sync_objects: Duration,
    /// Компоновщик `Dual-Cam` PiP, собираемый заранее при прямой записи (иначе нулевая стадия).
    pub pip_compositor: Duration,
    /// Подключение целиком: от входа в `build_resources` до готовых ресурсов.
    pub total: Duration,
}

/// Секундомер стадий: каждый вызов [`Self::lap`] возвращает время с прошлого вызова (или со старта).
#[derive(Debug)]
pub(super) struct StageClock {
    started: Instant,
    last_lap: Instant,
}

impl StageClock {
    pub(super) fn start() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last_lap: now,
        }
    }

    /// Время текущей стадии: с конца предыдущей. Следующая стадия начинается с этого момента.
    pub(super) fn lap(&mut self) -> Duration {
        let now = Instant::now();
        let stage = now.duration_since(self.last_lap);
        self.last_lap = now;
        stage
    }

    /// Время от старта секундомера.
    pub(super) fn total(&self) -> Duration {
        self.started.elapsed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laps_do_not_overlap_and_never_exceed_the_total() {
        let mut clock = StageClock::start();
        std::thread::sleep(Duration::from_millis(80));
        let first = clock.lap();
        std::thread::sleep(Duration::from_millis(1));
        let second = clock.lap();
        let total = clock.total();
        assert!(
            first >= Duration::from_millis(80),
            "первая стадия включает свой сон: {first:?}"
        );
        // Если бы круг не сбрасывал отсчёт, вторая стадия включила бы 80 мс первой.
        assert!(
            second < Duration::from_millis(80),
            "вторая стадия не включает сон первой: {second:?}"
        );
        assert!(
            first + second <= total,
            "стадии не пересекаются: {first:?} + {second:?} > {total:?}"
        );
    }
}
