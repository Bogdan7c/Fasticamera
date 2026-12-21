//! Режим показа бэкенда и то, как окна платформы превращаются в поверхности Vulkan: окно ЭКРАНА и окно КОДЕРА —
//! разные вещи и разворачиваются по-разному.

use gpu_vulkan::swapchain::PresentationSurface;
use shell_contract::surface::NativeSurface;

/// Как окно из `attach` превращается в поверхность показа.
#[derive(Debug, Clone, Copy)]
pub(super) enum PresentationMode {
    /// Боевой режим: окно Android передаётся цели во владение.
    #[cfg(target_os = "android")]
    AndroidWindow,
    /// Стенд ПК: цель работает на headless-surface, а окно хранит сам бэкенд.
    #[cfg(not(target_os = "android"))]
    HeadlessBench,
    /// Настольная сборка ПК с настоящим окном Wayland: окно передаётся цели во владение (`sim-07`).
    #[cfg(not(target_os = "android"))]
    WaylandWindow,
}

impl PresentationMode {
    /// Возвращает поверхность для цели и окно, которое бэкенд должен удержать сам.
    pub(super) fn wrap_window(self, window: NativeSurface) -> (PresentationSurface, Option<NativeSurface>) {
        match self {
            #[cfg(target_os = "android")]
            PresentationMode::AndroidWindow => (PresentationSurface::Android(window), None),
            #[cfg(not(target_os = "android"))]
            PresentationMode::HeadlessBench => (PresentationSurface::Headless, Some(window)),
            #[cfg(not(target_os = "android"))]
            PresentationMode::WaylandWindow => (PresentationSurface::Wayland(window), None),
        }
    }

    /// То же для поверхности КОДЕРА: это не экран, и режим показа экрана к ней не относится. На Android кодер
    /// отдаёт настоящее окно; на ПК окна у него нет ни в одном режиме (в том числе когда экран — окно Wayland),
    /// поэтому цель строится на headless-surface, а окно платформы бэкенд держит, чтобы она узнавала о кадрах.
    pub(super) fn wrap_encoder_surface(self, window: NativeSurface) -> (PresentationSurface, Option<NativeSurface>) {
        match self {
            #[cfg(target_os = "android")]
            PresentationMode::AndroidWindow => (PresentationSurface::Android(window), None),
            #[cfg(not(target_os = "android"))]
            PresentationMode::HeadlessBench | PresentationMode::WaylandWindow => {
                (PresentationSurface::Headless, Some(window))
            }
        }
    }
}
