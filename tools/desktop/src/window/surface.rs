//! Окно камеры как `PlatformWindow` продукта: отдаёт рендеру `wl_surface*` и `wl_display*` окна winit.
//!
//! Сырые указатели берутся ОДИН раз при создании и проверяются там же: окно не Wayland (X11) — это ошибка
//! создания с понятным текстом, а не паника в потоке рендера. Хранятся указатели как числа (адреса): указатель
//! `NonNull` не `Send`, а `PlatformWindow: Send` — рендер живёт в своём потоке; в безопасном коде адрес в
//! число и обратно превращается без `unsafe` (запрещён линтом). Разыменовывает указатель только драйвер Vulkan.
//!
//! Время жизни: обёртка держит `Arc<Window>`, пока рендер держит поверхность, окно не уничтожится. Освобождение
//! поверхности подтверждает `DesktopControl::withdraw_screen`.

use std::ffi::c_void;
use std::num::NonZeroUsize;
use std::ptr::NonNull;
use std::sync::Arc;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use shell_contract::surface::PlatformWindow;
use winit::window::Window;

/// Почему поверхность окна не получена.
#[derive(Debug, thiserror::Error)]
pub enum SurfaceWindowError {
    /// Окно не Wayland: поверхность продукта (`VK_KHR_wayland_surface`) умеет только его.
    #[error("окно не Wayland (получено {found}): настольная сборка показывает экран только на Wayland")]
    NotWayland {
        /// Что вернул winit.
        found: String,
    },
    /// winit не отдал указатели окна.
    #[error("указатели окна недоступны: {0}")]
    Handle(String),
    /// Указатель оказался нулевым.
    #[error("указатель {0} окна Wayland нулевой")]
    NullPointer(&'static str),
}

/// Окно winit, переданное потоку рендера.
pub struct WaylandSurfaceWindow {
    /// Держит окно живым, пока рендер рисует в его поверхность.
    _window: Arc<Window>,
    surface_address: NonZeroUsize,
    display_address: NonZeroUsize,
}

impl WaylandSurfaceWindow {
    /// Берёт указатели `wl_surface` и `wl_display` окна; окно не Wayland — ошибка.
    pub fn new(window: Arc<Window>) -> Result<Self, SurfaceWindowError> {
        let window_handle = window
            .window_handle()
            .map_err(|error| SurfaceWindowError::Handle(error.to_string()))?
            .as_raw();
        let display_handle = window
            .display_handle()
            .map_err(|error| SurfaceWindowError::Handle(error.to_string()))?
            .as_raw();
        let (RawWindowHandle::Wayland(surface), RawDisplayHandle::Wayland(display)) = (window_handle, display_handle)
        else {
            return Err(SurfaceWindowError::NotWayland {
                found: format!("{window_handle:?} / {display_handle:?}"),
            });
        };
        let address_of = |pointer: NonNull<c_void>, name: &'static str| {
            NonZeroUsize::new(pointer.as_ptr().expose_provenance()).ok_or(SurfaceWindowError::NullPointer(name))
        };
        Ok(Self {
            surface_address: address_of(surface.surface, "wl_surface")?,
            display_address: address_of(display.display, "wl_display")?,
            _window: window,
        })
    }
}

/// Указатель из адреса, взятого у живого окна (см. комментарий модуля).
fn pointer_at(address: NonZeroUsize) -> NonNull<c_void> {
    NonNull::with_exposed_provenance(address)
}

impl PlatformWindow for WaylandSurfaceWindow {
    fn raw_window(&self) -> NonNull<c_void> {
        pointer_at(self.surface_address)
    }

    fn raw_display(&self) -> Option<NonNull<c_void>> {
        Some(pointer_at(self.display_address))
    }
}
