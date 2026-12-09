//! Быстрые пресеты выдержки под текущий FPS (дробями, `VD14`, решение `A3`).

use std::time::Duration;

use camera_contract::control::{Control, ExposureTime};
use video_contract::VideoFps;

use crate::manual_exposure_facts::ManualExposureFacts;

/// Один быстрый чип выдержки в карточке `Выдержка + ISO` режима `VIDEO`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutterPreset {
    pub exposure: ExposureTime,
    /// Подпись дробью (все символы из `bake.json`).
    pub label: &'static str,
    /// Соответствует ли чип кино-правилу `180°` (`1 / (2 × FPS)`).
    pub is_180_degree: bool,
}

const fn ns(nanos: u64) -> ExposureTime {
    let nz = match std::num::NonZeroU64::new(nanos) {
        Some(nz) => nz,
        None => std::num::NonZeroU64::MIN,
    };
    ExposureTime::from_nonzero_nanos(nz)
}

const PRESETS_24: [ShutterPreset; 4] = [
    ShutterPreset {
        exposure: ns(41_666_667),
        label: "1/24",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(20_833_333),
        label: "1/48",
        is_180_degree: true,
    },
    ShutterPreset {
        exposure: ns(10_416_667),
        label: "1/96",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(4_000_000),
        label: "1/250",
        is_180_degree: false,
    },
];

const PRESETS_30: [ShutterPreset; 4] = [
    ShutterPreset {
        exposure: ns(33_333_333),
        label: "1/30",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(16_666_667),
        label: "1/60",
        is_180_degree: true,
    },
    ShutterPreset {
        exposure: ns(8_333_333),
        label: "1/120",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(4_000_000),
        label: "1/250",
        is_180_degree: false,
    },
];

const PRESETS_50: [ShutterPreset; 4] = [
    ShutterPreset {
        exposure: ns(20_000_000),
        label: "1/50",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(10_000_000),
        label: "1/100",
        is_180_degree: true,
    },
    ShutterPreset {
        exposure: ns(5_000_000),
        label: "1/200",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(2_000_000),
        label: "1/500",
        is_180_degree: false,
    },
];

const PRESETS_60: [ShutterPreset; 4] = [
    ShutterPreset {
        exposure: ns(16_666_667),
        label: "1/60",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(8_333_333),
        label: "1/120",
        is_180_degree: true,
    },
    ShutterPreset {
        exposure: ns(4_166_667),
        label: "1/240",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(2_000_000),
        label: "1/500",
        is_180_degree: false,
    },
];

const PRESETS_120: [ShutterPreset; 4] = [
    ShutterPreset {
        exposure: ns(8_333_333),
        label: "1/120",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(4_166_667),
        label: "1/240",
        is_180_degree: true,
    },
    ShutterPreset {
        exposure: ns(2_000_000),
        label: "1/500",
        is_180_degree: false,
    },
    ShutterPreset {
        exposure: ns(1_000_000),
        label: "1/1000",
        is_180_degree: false,
    },
];

/// Возвращает 4 пресета выдержки для выбранной/эффективной частоты кадров (`A3`).
pub const fn shutter_presets_for_fps(fps: VideoFps) -> [ShutterPreset; 4] {
    match fps {
        VideoFps::Fps24 => PRESETS_24,
        VideoFps::Fps30 => PRESETS_30,
        VideoFps::Fps50 => PRESETS_50,
        VideoFps::Fps60 => PRESETS_60,
        VideoFps::Fps120 => PRESETS_120,
    }
}

/// Возвращает пресет `180°` для `fps`.
pub const fn shutter_180_degree(fps: VideoFps) -> ShutterPreset {
    shutter_presets_for_fps(fps)[1]
}

/// Проверяет, совпадает ли `exposure` с текущим `180°` пресетом (с допуском 3% для квантования HAL).
pub fn matches_preset(exposure: ExposureTime, preset: ShutterPreset) -> bool {
    let actual = exposure.duration().as_secs_f64();
    let target = preset.exposure.duration().as_secs_f64();
    if target <= 0.0 {
        return false;
    }
    ((actual - target) / target).abs() <= 0.03
}

/// Пересчитывает ручную выдержку при смене FPS (`A3`):
/// * если выдержка была на правиле `180°` — пересчитывает в новое `180°` (`1 / (2 × new_fps)`);
/// * иначе зажимает только если текущая выдержка стала длиннее длительности кадра `1 / new_fps`.
pub fn adjust_manual_shutter_on_fps_change(
    facts: &ManualExposureFacts,
    new_fps: VideoFps,
    was_180_locked: bool,
) -> Option<ExposureTime> {
    let Control::Manual(current) = facts.shutter_control else {
        return None;
    };
    let clamp_to_camera = |exposure: ExposureTime| match facts.supported_ranges() {
        Some(ranges) => ranges.clamp_shutter(exposure),
        None => exposure,
    };
    if was_180_locked {
        let target = clamp_to_camera(shutter_180_degree(new_fps).exposure);
        return (target != current).then_some(target);
    }
    let frame_cap_ns = 1_000_000_000u64 / u64::from(new_fps.as_u32().max(1));
    let frame_cap = ExposureTime::new(Duration::from_nanos(frame_cap_ns)).unwrap_or(current);
    if current > frame_cap {
        let clamped = clamp_to_camera(frame_cap);
        return (clamped != current).then_some(clamped);
    }
    None
}
