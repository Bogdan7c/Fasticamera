//! Память времени кадров одного потока для кадров без парных метаданных захвата.
//!
//! Выдержка и перекос затвора (`SENSOR_ROLLING_SHUTTER_SKEW`) приходят из результата захвата, а он может
//! не успеть к кадру (`pairing_timeout`) или не содержать поле. Раньше такой кадр молча получал выдержку
//! 8 мс и нулевой перекос: коррекция rolling shutter у него выключалась, и шаг варпа прыгал.
//! Теперь берём **последние известные значения ТОГО ЖЕ потока** (они медленно меняются), а если их ещё
//! не было — номинальный перекос потока (если приложение его знает), иначе честный ноль. Каждый такой
//! кадр считается в диагностике.

use std::time::Duration;

use camera_contract::ids::CameraId;
use isp_vulkan::quality::StreamGeneration;

use super::StabilizerFrameMeta;

/// Выдержка, если кадра с метаданными в этом потоке ещё не было вовсе (прежнее поведение, но теперь учтённое).
const NO_HISTORY_EXPOSURE: Duration = Duration::from_millis(8);

/// Время кадра для стабилизатора и признак «достроено».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ResolvedFrameTiming {
    pub(super) exposure: Duration,
    pub(super) readout_skew: Duration,
    /// Хотя бы одно из двух значений взято не из паспорта этого кадра.
    pub(super) used_fallback: bool,
}

/// Поток, к которому относится память: другая камера или поколение — другая память.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StreamIdentity {
    camera: CameraId,
    generation: StreamGeneration,
}

/// Последние известные выдержка и перекос одного потока.
#[derive(Debug, Default)]
pub(super) struct StreamTimingMemory {
    stream: Option<StreamIdentity>,
    exposure: Option<Duration>,
    readout_skew: Option<Duration>,
}

impl StreamTimingMemory {
    /// Собирает время кадра: значения паспорта, а недостающие — из памяти потока.
    ///
    /// Память обновляется только настоящими значениями паспорта и сбрасывается при смене потока.
    pub(super) fn resolve(&mut self, meta: &StabilizerFrameMeta) -> ResolvedFrameTiming {
        let identity = StreamIdentity {
            camera: meta.camera.clone(),
            generation: meta.stream_generation,
        };
        if self.stream.as_ref() != Some(&identity) {
            *self = Self {
                stream: Some(identity),
                ..Self::default()
            };
        }
        if let Some(exposure) = meta.exposure {
            self.exposure = Some(exposure);
        }
        if let Some(readout_skew) = meta.readout_skew {
            self.readout_skew = Some(readout_skew);
        }
        ResolvedFrameTiming {
            exposure: self.exposure.unwrap_or(NO_HISTORY_EXPOSURE),
            readout_skew: self.readout_skew.or(meta.nominal_readout).unwrap_or(Duration::ZERO),
            used_fallback: meta.exposure.is_none() || meta.readout_skew.is_none(),
        }
    }
}
