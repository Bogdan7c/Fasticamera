//! Размеры и генератор сцены стенда переключения плана зума: типы, которые тест задаёт до старта стенда
//! (сессия flight-recorder 04). Имена доступны и из корня стенда (`pub use`).

use camera_contract::geometry::PixelSize;
use render_loop::viewfinder::VideoProbeTargetExtent;

use super::{FILE, SENSOR};

/// Что функция сцены знает о кадре, который строит.
#[derive(Debug, Clone, Copy)]
pub struct GeneratedFrame {
    /// Номер кадра камеры, счёт с `1`.
    pub number: i64,
    /// Метка сенсора кадра, нс (зерно шума: кадр с той же меткой в «включённом» и «выключенном» прогонах одинаков).
    pub sensor_ns: i64,
    /// Размер кадра сенсора.
    pub sensor: PixelSize,
}

/// Функция сцены: отсчёты Байера кадра (`sensor.width * sensor.height`, строка за строкой).
pub type SceneGenerator = fn(&GeneratedFrame) -> Vec<u16>;

/// Размеры стенда: кадр сенсора и файл (выход видеоцепочки). От файла зависит контекст шумодава: файл от `3840×2160`
/// на 60 к/с — `Video4k60`, меньше — `Video1080p`.
#[derive(Debug, Clone, Copy)]
pub struct SwitchGeometry {
    pub sensor: PixelSize,
    pub file: VideoProbeTargetExtent,
}

impl SwitchGeometry {
    /// Умолчание стенда: сенсор `512×384`, файл `320×180` (контекст `Video1080p`).
    pub const DEFAULT: Self = Self {
        sensor: SENSOR,
        file: FILE,
    };
    /// `4K60`: сенсор `3840×2880`, файл `3840×2160` (контекст `Video4k60`: только временной слой, без пространственного).
    pub const UHD_4K: Self = Self {
        sensor: PixelSize::new(3840, 2880),
        file: VideoProbeTargetExtent {
            width: 3840,
            height: 2160,
        },
    };
}
