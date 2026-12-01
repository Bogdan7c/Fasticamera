//! Память GPU работы стенда (пакет G1): сколько байт работа выделила под кадровые буферы и картинки.
//!
//! # Что считается
//! Только объекты размера кадра, которые работа создала сама (или стадия, которой она владеет): кадры RAW,
//! плоскости, картинка выхода, приёмник кадра, память стадии. Не считаются uniform-буферы слотов, карты
//! виньетирования, плитки статистики AWB, LUT вида и наборы дескрипторов — вместе меньше ~1 МиБ на работу, против
//! десятков-сотен МиБ кадровых. Числа — запрошенные размеры (выравнивание драйвера сверху не видно).
//!
//! Это цена кандидата шумодава наравне с мс (план `denoise`, сессия 05: «память GPU» в воротах цены).

use gpu_vulkan::storage_image::StorageImageFormat;
use serde::Serialize;

/// Одна доля памяти работы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GpuMemoryPart {
    /// Что это (`raw_frames`, `normalized_plane`, `viewfinder_image`, `stage`…).
    pub label: &'static str,
    /// Байт.
    pub bytes: u64,
}

/// Память работы по долям (порядок — порядок создания).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct GpuMemoryReport {
    parts: Vec<GpuMemoryPart>,
}

impl GpuMemoryReport {
    /// Добавляет долю (нулевая доля не пишется: «нет запасных плоскостей» — не строка отчёта).
    pub fn push(&mut self, label: &'static str, bytes: u64) {
        if bytes > 0 {
            self.parts.push(GpuMemoryPart { label, bytes });
        }
    }

    /// Доли.
    pub fn parts(&self) -> &[GpuMemoryPart] {
        &self.parts
    }

    /// Доля по метке (`None` — такой доли нет).
    pub fn part(&self, label: &str) -> Option<u64> {
        self.parts
            .iter()
            .find(|part| part.label == label)
            .map(|part| part.bytes)
    }

    /// Всего байт.
    pub fn total_bytes(&self) -> u64 {
        self.parts.iter().map(|part| part.bytes).sum()
    }
}

/// Байт на тексель storage-картинки формата `format` (перебор исчерпывающий: новый формат обязан назвать размер).
pub fn bytes_per_texel(format: StorageImageFormat) -> u64 {
    match format {
        StorageImageFormat::A2B10G10R10Unorm => 4,
        StorageImageFormat::Rgba16Float => 8,
    }
}

/// Байт картинки `width × height` формата `format`.
pub fn image_bytes(width: u32, height: u32, format: StorageImageFormat) -> u64 {
    u64::from(width) * u64::from(height) * bytes_per_texel(format)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_is_the_sum_of_parts_and_zero_parts_are_not_listed() {
        let mut report = GpuMemoryReport::default();
        report.push("raw_frames", 100);
        report.push("neighbour_planes", 0);
        report.push("stage", 28);
        assert_eq!(report.total_bytes(), 128);
        assert_eq!(report.parts().len(), 2);
        assert_eq!(report.part("stage"), Some(28));
        assert_eq!(report.part("neighbour_planes"), None);
    }

    #[test]
    fn image_size_follows_the_storage_format() {
        assert_eq!(image_bytes(4, 2, StorageImageFormat::A2B10G10R10Unorm), 32);
        assert_eq!(image_bytes(4, 2, StorageImageFormat::Rgba16Float), 64);
    }
}
