//! М1 «реестр режимов съёмки» (`docs/ios-camera/feature-map.md`): карусель строится из реестра
//! **реализованных** режимов (решения 80 и 83), добавление режима — новая запись, а не правка карусели.

use crate::mode_behaviour::{CalibrationAvailability, ModeBehaviour};
use crate::tools::ToolSet;

/// Режим съёмки. Не входящие в реестр варианты отвергаются явным итогом.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureMode {
    Photo,
    /// Видеосъёмка (план `video`).
    Video,
    /// Портрет (бэклог). Не реализовано.
    Portrait,
    /// Калибровка вида: ручки, колёса, приборы и сборка пресета (решение 185). Из режима не снимают.
    Calibrate,
}

/// Описание режима: что показать в карусели и какие инструменты у режима.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeDescriptor {
    pub mode: CaptureMode,
    /// Подпись в карусели, как у iOS — заглавными (UI-текст английский).
    pub label: &'static str,
    /// Значки над кадром и меню Controls этого режима.
    pub tools: ToolSet,
    /// Поведение режима как данные: затвор, громкость, раскладка, видоискатель, раздел калибровки.
    pub behaviour: ModeBehaviour,
}

/// Реестр режимов.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeRegistry {
    descriptors: Vec<ModeDescriptor>,
}

impl ModeRegistry {
    /// Реестр реализованных режимов: слева направо `[VIDEO, PHOTO]` (как в iOS 27) и `CALIBRATE` справа при
    /// включении флагом конфига. Стартовым режимом остаётся [`CaptureMode::Photo`].
    pub fn implemented(video_tools: ToolSet, photo_tools: ToolSet, calibration: CalibrationAvailability) -> Self {
        let mut descriptors = vec![
            ModeDescriptor {
                mode: CaptureMode::Video,
                label: "VIDEO",
                tools: video_tools,
                behaviour: ModeBehaviour::VIDEO,
            },
            ModeDescriptor {
                mode: CaptureMode::Photo,
                label: "PHOTO",
                tools: photo_tools,
                behaviour: ModeBehaviour::PHOTO,
            },
        ];
        if calibration == CalibrationAvailability::Enabled {
            descriptors.push(ModeDescriptor {
                mode: CaptureMode::Calibrate,
                label: "CALIBRATE",
                tools: ToolSet::none(),
                behaviour: ModeBehaviour::CALIBRATE,
            });
        }
        Self { descriptors }
    }

    /// Режимы в порядке карусели слева направо.
    pub fn descriptors(&self) -> &[ModeDescriptor] {
        &self.descriptors
    }

    /// Описание режима; `None` — режим не реализован.
    pub fn descriptor(&self, mode: CaptureMode) -> Option<&ModeDescriptor> {
        self.descriptors.iter().find(|descriptor| descriptor.mode == mode)
    }

    /// Режим по умолчанию при запуске (`PHOTO`).
    pub fn default_mode(&self) -> CaptureMode {
        if self.descriptor(CaptureMode::Photo).is_some() {
            CaptureMode::Photo
        } else {
            self.descriptors
                .first()
                .map_or(CaptureMode::Photo, |descriptor| descriptor.mode)
        }
    }
}
