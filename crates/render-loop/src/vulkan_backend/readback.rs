//! Изображение видоискателя, прочитанное обратно (тестовый шов, фича `test-support`). Вынесено из `vulkan_backend`,
//! чтобы корневой модуль бэкенда не раздувался.

/// Изображение видоискателя, прочитанное обратно.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewfinderReadback {
    /// Ширина, пиксели.
    pub width: u32,
    /// Высота, пиксели.
    pub height: u32,
    /// Пиксели `[r, g, b, a]` построчно сверху вниз (значения, закодированные кривой экрана).
    pub pixels: Vec<[f32; 4]>,
}

#[cfg(feature = "test-support")]
impl super::VulkanDisplayBackend {
    /// Читает изображение видоискателя присоединённой surface (тестовый шов, фича `test-support`):
    /// размер и пиксели `[r, g, b, a]` построчно сверху вниз. `Ok(None)` — нет surface, камеры или кадра.
    pub fn read_viewfinder_image(&self) -> Result<Option<ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        match self.attached.as_ref() {
            Some(display) => display.read_viewfinder_image(),
            None => Ok(None),
        }
    }

    /// Читает содержимое удержанного кадра присоединённой surface (тестовый шов, фича `test-support`).
    /// `Ok(None)` — нет surface, камеры или удержания.
    pub fn read_held_image(&self) -> Result<Option<ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        match self.attached.as_ref() {
            Some(display) => display.read_held_image(),
            None => Ok(None),
        }
    }
}
