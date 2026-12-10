//! Запечатанный буфер чтения GPU как хранилище пикселей готового видеофото.
//!
//! Поток рендера НЕ копирует снимок (до правки: `sealed.bytes().to_vec()`, ~33 МБ на кадре 4K): он отдаёт приложению
//! `Rgba8Image` над той же отображённой памятью, куда записал GPU. Приложение читает срез на своём рабочем потоке
//! (сжатие JPEG, запись файла), а память освобождается, когда уходит последний владелец (`Arc`).

use gpu_vulkan::host_readback::SealedHostBytes;
use still_contract::shot::PixelStorage;

/// Запечатанные байты RGBA8 как `PixelStorage` без копирования.
///
/// # Потоки и уничтожение
/// `SealedHostBytes` — `Send + Sync` (после запечатывания CPU только читает, GPU закончил: запечатать без
/// доказательства завершения типы не дают). Последний владелец уничтожает буфер на СВОЁМ потоке (рабочий поток
/// приложения): `vkUnmapMemory`/`vkDestroyBuffer`/`vkFreeMemory` требуют внешней синхронизации лишь по самому
/// уничтожаемому объекту.
pub(super) struct SealedRgbaPixels(pub(super) SealedHostBytes);

impl PixelStorage for SealedRgbaPixels {
    fn bytes(&self) -> &[u8] {
        self.0.bytes()
    }
}
