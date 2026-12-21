//! Безэкранная поверхность: окно без пикселей, на котором ПК-бэкенд строит свою цель показа (headless swapchain).

use std::ffi::c_void;
use std::ptr::NonNull;

use shell_contract::surface::{NativeSurface, PlatformWindow, SurfaceGeneration};

/// Окно-пустышка: бэкенд ПК не разыменовывает указатель, поэтому достаточно «висячего».
struct HeadlessWindow;

impl PlatformWindow for HeadlessWindow {
    fn raw_window(&self) -> NonNull<c_void> {
        NonNull::dangling()
    }
}

/// Поверхность поколения `generation` (поколение называет тот, кто её «создаёт»: оболочка или кодер).
pub fn headless_surface(generation: u64) -> NativeSurface {
    NativeSurface::new(SurfaceGeneration::new(generation), Box::new(HeadlessWindow))
}
