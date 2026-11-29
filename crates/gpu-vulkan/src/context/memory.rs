//! Подбор типа памяти и выделение `VkDeviceMemory` под требования ресурса.

use ash::vk;

use super::GpuContext;
use crate::error::{GpuError, run_step};
use crate::live_objects::OwnedDeviceMemory;

/// Где должна жить память ресурса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryLocation {
    /// Память GPU (картинки-цели, быстрые буферы).
    DeviceLocal,
    /// Память, видимая CPU и когерентная (readback, staging). Спецификация гарантирует
    /// хотя бы один тип с `HOST_VISIBLE | HOST_COHERENT`, поэтому ручной invalidate не нужен.
    HostVisibleCoherent,
    /// Как [`Self::HostVisibleCoherent`], но сначала ищется тип с `HOST_CACHED`: CPU много читает (картинка окна
    /// стенда). Некэшируемая память с комбинированной записью читается процессором медленно: на RADV 780M
    /// 7,7 МБ — ≈ 12 мс. Кэшируемого когерентного типа нет — берётся обычный когерентный.
    HostVisibleCoherentPreferCached,
}

impl MemoryLocation {
    fn required_flags(self) -> vk::MemoryPropertyFlags {
        match self {
            MemoryLocation::DeviceLocal => vk::MemoryPropertyFlags::DEVICE_LOCAL,
            MemoryLocation::HostVisibleCoherent | MemoryLocation::HostVisibleCoherentPreferCached => {
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT
            }
        }
    }

    /// Флаги, которые желательны сверх обязательных (`None` — желательного нет).
    fn preferred_extra_flags(self) -> Option<vk::MemoryPropertyFlags> {
        match self {
            MemoryLocation::DeviceLocal | MemoryLocation::HostVisibleCoherent => None,
            MemoryLocation::HostVisibleCoherentPreferCached => Some(vk::MemoryPropertyFlags::HOST_CACHED),
        }
    }
}

/// Чистый поиск с предпочтением: сначала тип с обязательными и желательными флагами, иначе — с обязательными.
pub(crate) fn find_memory_type_index_preferring(
    properties: &vk::PhysicalDeviceMemoryProperties,
    memory_type_bits: u32,
    required: vk::MemoryPropertyFlags,
    preferred_extra: Option<vk::MemoryPropertyFlags>,
) -> Option<u32> {
    preferred_extra
        .and_then(|extra| find_memory_type_index(properties, memory_type_bits, required | extra))
        .or_else(|| find_memory_type_index(properties, memory_type_bits, required))
}

/// Чистый поиск: первый тип памяти из `memory_type_bits` с нужными флагами.
pub(crate) fn find_memory_type_index(
    properties: &vk::PhysicalDeviceMemoryProperties,
    memory_type_bits: u32,
    required: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..properties.memory_type_count).find(|index| {
        let allowed = memory_type_bits & (1 << index) != 0;
        allowed
            && properties.memory_types[*index as usize]
                .property_flags
                .contains(required)
    })
}

impl GpuContext {
    /// Выделяет память под требования ресурса. `purpose` попадает в ошибку, если типа нет.
    pub(crate) fn allocate_memory(
        &self,
        requirements: vk::MemoryRequirements,
        location: MemoryLocation,
        purpose: &'static str,
    ) -> Result<OwnedDeviceMemory, GpuError> {
        let memory_type_index = find_memory_type_index_preferring(
            &self.inner.details.memory_properties,
            requirements.memory_type_bits,
            location.required_flags(),
            location.preferred_extra_flags(),
        )
        .ok_or(GpuError::NoMemoryType { purpose })?;
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type_index);
        // SAFETY: устройство валидно; allocate_info — живая локальная структура.
        let memory = run_step(
            unsafe { self.device().allocate_memory(&allocate_info, None) },
            "vkAllocateMemory",
        )?;
        Ok(OwnedDeviceMemory::from_raw(self, memory))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn properties(types: &[vk::MemoryPropertyFlags]) -> vk::PhysicalDeviceMemoryProperties {
        let mut properties = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: types.len() as u32,
            ..Default::default()
        };
        for (slot, flags) in properties.memory_types.iter_mut().zip(types) {
            slot.property_flags = *flags;
        }
        properties
    }

    #[test]
    fn picks_first_allowed_type_with_all_required_flags() {
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE;
        let host_coherent = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let memory = properties(&[vk::MemoryPropertyFlags::DEVICE_LOCAL, host, host_coherent]);
        // Тип 1 подходит по битам, но не когерентен; тип 2 — подходит.
        assert_eq!(find_memory_type_index(&memory, 0b111, host_coherent), Some(2));
        // Тип 2 запрещён маской ресурса → подходящего нет.
        assert_eq!(find_memory_type_index(&memory, 0b011, host_coherent), None);
        assert_eq!(
            find_memory_type_index(&memory, 0b111, vk::MemoryPropertyFlags::DEVICE_LOCAL),
            Some(0)
        );
    }

    #[test]
    fn cached_coherent_type_is_preferred_and_plain_coherent_is_the_fallback() {
        let coherent = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let cached = coherent | vk::MemoryPropertyFlags::HOST_CACHED;
        // Как у RADV 780M: некэшируемый когерентный тип стоит раньше кэшируемого.
        let memory = properties(&[vk::MemoryPropertyFlags::DEVICE_LOCAL, coherent, cached]);
        let location = MemoryLocation::HostVisibleCoherentPreferCached;
        let prefer = location.preferred_extra_flags();
        assert_eq!(
            find_memory_type_index_preferring(&memory, 0b111, location.required_flags(), prefer),
            Some(2)
        );
        // Кэшируемый запрещён маской ресурса — берётся обычный когерентный, а не ошибка.
        assert_eq!(
            find_memory_type_index_preferring(&memory, 0b011, location.required_flags(), prefer),
            Some(1)
        );
        // Прежнее место памяти выбирает как раньше: первый когерентный.
        let plain = MemoryLocation::HostVisibleCoherent;
        assert_eq!(
            find_memory_type_index_preferring(&memory, 0b111, plain.required_flags(), plain.preferred_extra_flags()),
            Some(1)
        );
    }
}
