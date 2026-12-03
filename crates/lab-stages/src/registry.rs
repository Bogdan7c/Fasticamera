//! Реестр стадий: какие стадии есть у стенда и как создать каждую.
//!
//! Новая стадия = один файл в `stages/` (описание + объекты GPU + шейдер в `shaders/`) и одна строка в
//! [`BUILTIN_STAGES`]. Порядок строк — порядок стадий в наборе по умолчанию и в цепочке.

use gpu_vulkan::error::GpuError;
use isp_vulkan::quality::QualityError;

use crate::descriptor::StageDescriptor;
use crate::knob::KnobSpecError;
use crate::stage::{LabStage, StageGpuSetup};
use crate::stages::hot_pixels;
use crate::stages::spatial;
use crate::stages::temporal::{clamp, noise_check};
use crate::stages::{fused_denoise, passthrough, teaching_echo, teaching_neighbour_mean};

/// Ошибка создания стадии.
#[derive(Debug, thiserror::Error)]
pub enum StageCreateError {
    /// Объекты Vulkan стадии не создались.
    #[error("стадия `{stage}`: {source}")]
    Gpu {
        /// Стадия.
        stage: &'static str,
        /// Причина.
        source: GpuError,
    },
    /// Вход стадии не подходит (размер плоскости, слоты).
    #[error("стадия `{stage}`: {source}")]
    Input {
        /// Стадия.
        stage: &'static str,
        /// Причина.
        source: QualityError,
    },
}

/// Как создать стадию (функция стадии из её файла).
pub type StageConstructor = fn(&StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError>;

/// Строка реестра: описание стадии и её конструктор.
#[derive(Debug, Clone, Copy)]
pub struct StageFactory {
    /// Описание (те же данные отдаёт созданная стадия).
    pub descriptor: &'static StageDescriptor,
    /// Конструктор.
    pub create: StageConstructor,
}

/// Встроенные стадии стенда, в порядке цепочки.
pub const BUILTIN_STAGES: &[StageFactory] = &[
    passthrough::FACTORY,
    teaching_echo::FACTORY,
    teaching_neighbour_mean::FACTORY,
    // Горячие/дефектные пиксели идут ДО временного слоя (неподвижные дефекты не копятся как сигнал).
    hot_pixels::FACTORY,
    // Кандидаты временного слоя шумодава (сессия 05).
    noise_check::FACTORY,
    clamp::FACTORY,
    // Кандидаты пространственного слоя шумодава (сессия 06) идут ПОСЛЕ временного и читают его карту накопления.
    spatial::wavelet::FACTORY,
    spatial::luma_chroma::FACTORY,
    spatial::bilateral::FACTORY,
    spatial::chroma_half::FACTORY,
    // Слитый путь под Adreno 740: горячие пиксели + опорное временное накопление + пространственный слой.
    fused_denoise::FACTORY,
];

/// Реестр стадий (обычно [`StageRegistry::builtin`]; тесты подают свой список).
#[derive(Debug, Clone, Copy)]
pub struct StageRegistry {
    factories: &'static [StageFactory],
}

/// Ошибка самого реестра (дефект стадии или регистрации; ловится тестом).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RegistryError {
    /// Две стадии с одним именем.
    #[error("стадия `{stage}` зарегистрирована дважды")]
    DuplicateStage {
        /// Имя.
        stage: &'static str,
    },
    /// Описание ручки неверно.
    #[error(transparent)]
    Knob(#[from] KnobSpecError),
}

impl StageRegistry {
    /// Встроенные стадии.
    pub fn builtin() -> Self {
        Self {
            factories: BUILTIN_STAGES,
        }
    }

    /// Реестр из своего списка (тесты, будущие наборы стадий плана `computational-photo`).
    pub fn from_factories(factories: &'static [StageFactory]) -> Self {
        Self { factories }
    }

    /// Строки реестра в порядке цепочки.
    pub fn factories(&self) -> &'static [StageFactory] {
        self.factories
    }

    /// Строка по имени стадии из набора настроек.
    pub fn find(&self, name: &str) -> Option<&'static StageFactory> {
        self.factories.iter().find(|factory| factory.descriptor.id.0 == name)
    }

    /// Реестр осмыслен: имена стадий не повторяются, описания ручек верны.
    pub fn validate(&self) -> Result<(), RegistryError> {
        for (position, factory) in self.factories.iter().enumerate() {
            factory.descriptor.validate()?;
            let repeated = self.factories[..position]
                .iter()
                .any(|earlier| earlier.descriptor.id == factory.descriptor.id);
            if repeated {
                return Err(RegistryError::DuplicateStage {
                    stage: factory.descriptor.id.0,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_registry_is_valid_and_finds_stages_by_name() {
        let registry = StageRegistry::builtin();
        assert_eq!(registry.validate(), Ok(()));
        assert_eq!(
            registry.find("teaching_echo").map(|factory| factory.descriptor.id.0),
            Some("teaching_echo")
        );
        assert!(registry.find("no_such_stage").is_none());
    }

    #[test]
    fn duplicate_registration_is_named() {
        static TWICE: [StageFactory; 2] = [passthrough::FACTORY, passthrough::FACTORY];
        assert_eq!(
            StageRegistry::from_factories(&TWICE).validate(),
            Err(RegistryError::DuplicateStage { stage: "passthrough" })
        );
    }
}
