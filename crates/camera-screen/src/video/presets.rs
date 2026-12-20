//! Быстрые пресеты выдержки под текущий FPS (дробями, `VD14`, решение `A3`).

use std::time::Duration;

use camera_contract::control::{Control, ExposureTime};
use video_contract::VideoFps;

use crate::manual_exposure_facts::ManualExposureFacts;
use crate::video::shutter_wish::ClippedShutterWish;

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

/// Итог пересчёта ручной выдержки при смене FPS: что послать камере и что экран должен помнить дальше.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutterFpsAdjustment {
    /// Выдержка, которую надо послать камере; `None` — слать нечего.
    pub command: Option<ExposureTime>,
    /// Что экран обязан помнить о выдержке человека после этой смены частоты.
    pub wish_after: ClippedShutterWish,
}

/// Пересчитывает ручную выдержку при смене FPS (`A3`):
/// * если выдержка была на правиле `180°` — пересчитывает в новое `180°` (`1 / (2 × new_fps)`), память забывается;
/// * иначе зажимает выдержку, ставшую длиннее длительности кадра `1 / new_fps`, и ЗАПОМИНАЕТ исходное значение
///   человека (`wish_after`); когда предел снова позволяет (обратный переворот, смена частоты), возвращает ровно его
///   (или урезанное новым пределом, если он всё ещё мал). Ось выдержки в `Auto` память обнуляет.
///
/// Пределы диапазона в `facts` относятся к ПРЕЖНЕЙ камере и ПРЕЖНЕЙ частоте (факты новой придут позже), поэтому
/// верхний предел они здесь не задают: его определяет только `1 / new_fps`; из диапазона берётся лишь нижняя граница
/// сенсора. Пока память непуста, команда шлётся всегда: `facts.shutter_control` мог ещё не отразить предыдущую нашу
/// команду (быстрая серия «переворот, переворот»), и сравнение с ним спрятало бы нужную отправку.
pub fn adjust_manual_shutter_on_fps_change(
    facts: &ManualExposureFacts,
    new_fps: VideoFps,
    was_180_locked: bool,
    wish: ClippedShutterWish,
) -> ShutterFpsAdjustment {
    let nothing_to_remember = |command| ShutterFpsAdjustment {
        command,
        wish_after: ClippedShutterWish::NothingClipped,
    };
    let Control::Manual(current) = facts.shutter_control else {
        // Выдержка в автомате: желать нечего, прежнее ручное значение человек сам оставил.
        return nothing_to_remember(None);
    };
    // Верхняя граница диапазона в фактах — кадр ПРЕЖНЕЙ частоты: на смене 60 → 24 она обрезала бы 1/48 до 1/60.
    let not_shorter_than_sensor = |exposure: ExposureTime| match facts.supported_ranges() {
        Some(ranges) => exposure.max(ranges.min_shutter),
        None => exposure,
    };
    if was_180_locked {
        // Половина кадра новой частоты всегда короче самого кадра: верхний предел проверять незачем.
        let target = not_shorter_than_sensor(shutter_180_degree(new_fps).exposure);
        return nothing_to_remember((target != current).then_some(target));
    }
    let frame_cap_ns = 1_000_000_000u64 / u64::from(new_fps.as_u32().max(1));
    let frame_cap = ExposureTime::new(Duration::from_nanos(frame_cap_ns)).unwrap_or(current);
    let wished = wish.wished().unwrap_or(current);
    if wished > frame_cap {
        // Предел короче желаемого: ставим предел (не короче нижней границы сенсора), желаемое помним.
        let clipped = not_shorter_than_sensor(frame_cap);
        let command = (wish.wished().is_some() || clipped != current).then_some(clipped);
        let wish_after = if clipped == current && wish.wished().is_none() {
            // Урезать нечего (предел совпал с текущим): человек ничего не потерял.
            ClippedShutterWish::NothingClipped
        } else {
            ClippedShutterWish::ClippedFrom { wished }
        };
        return ShutterFpsAdjustment { command, wish_after };
    }
    // Желаемое вошло в предел. Если оно было урезано раньше — возвращаем его (всегда: см. заметку о свежести фактов).
    nothing_to_remember(wish.wished())
}
