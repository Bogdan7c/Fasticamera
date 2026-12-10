//! Счётчики исполнителя эффектов экрана камеры: данные без логики (вынесены из `camera_screen_effects`, чтобы файл
//! исполнителя не раздувался). Пути прежние: `camera_screen_effects` реэкспортирует всё отсюда.

use shell_contract::clock::MonotonicNanos;

use crate::app_settings::SettingsCounters;
use crate::camera_exposure_hold::ExposureHoldCounters;
use crate::camera_manual_exposure_effects::ManualExposureIntentCounters;
use crate::camera_screen_saf_effects::SafRequestCounters;
use crate::camera_screen_video::VideoIntentCounters;
use crate::camera_white_effects::WhiteIntentCounters;
use crate::camera_white_hold::WhiteHoldCounters;
use crate::look_effects::LookCounters;
use crate::scope_effects::ScopeCounters;
use crate::text_effects::TextRequestCounters;

/// Счётчики намерений камере.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CameraIntentCounters {
    pub sent: u64,
    pub queue_full: u64,
    pub engine_stopped: u64,
    pub no_engine: u64,
    /// Досылки желаемого EV, принятые очередью движка (в `sent` не входят: это повтор, а не новое намерение).
    pub exposure_resends_accepted: u64,
    /// Досылки, снова упёршиеся в полную очередь (значение остаётся ждать).
    pub exposure_resends_queue_full: u64,
    /// Досылки, от которых отказались навсегда: движок остановлен или его нет.
    pub exposure_resends_abandoned: u64,
}

/// Сколько последних времён принятых вибраций помнит [`RecentHapticTimes`] (с запасом на 30 рисок колеса за жест).
pub const RECENT_HAPTICS_CAPACITY: usize = 32;

/// Времена кадров (шкала часов потока рендера, нс), на которых принята последняя вибрация, — кольцо фиксированной
/// длины. Нужно сценарию, чтобы судить «промежуток между вибрациями» ОКНОМ одного шага, а не наименьшим за всю жизнь
/// процесса (одна пара в одном кадре до сценария обнулила бы такой минимум навсегда). Копируемое: живёт в счётчиках.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecentHapticTimes {
    nanos: [i64; RECENT_HAPTICS_CAPACITY],
    /// Сколько вибраций принято за всё время (больше ёмкости — старые вытеснены).
    total: u64,
}

impl Default for RecentHapticTimes {
    fn default() -> Self {
        Self {
            nanos: [0; RECENT_HAPTICS_CAPACITY],
            total: 0,
        }
    }
}

impl RecentHapticTimes {
    pub(crate) fn push(&mut self, at: MonotonicNanos) {
        let slot = (self.total % RECENT_HAPTICS_CAPACITY as u64) as usize;
        self.nanos[slot] = at.as_nanos();
        self.total += 1;
    }

    /// Кольцо с заданными временами (для тестов потребителей кольца: сценарий `zoom`).
    #[cfg(test)]
    pub(crate) fn from_times(times: &[MonotonicNanos]) -> Self {
        let mut recent = Self::default();
        for time in times {
            recent.push(*time);
        }
        recent
    }

    /// Сколько вибраций принято за всё время.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Времена принятых вибраций, которые ещё помнит кольцо, от старых к новым.
    pub fn retained(&self) -> Vec<MonotonicNanos> {
        let kept = self.total.min(RECENT_HAPTICS_CAPACITY as u64);
        (self.total - kept..self.total)
            .map(|index| MonotonicNanos::from_nanos(self.nanos[(index % RECENT_HAPTICS_CAPACITY as u64) as usize]))
            .collect()
    }
}

/// Счётчики хаптики по видам итога.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HapticCounters {
    pub queued: u64,
    pub unsupported: u64,
    pub not_attached: u64,
    pub backpressure: u64,
    /// Когда принимались последние вибрации (метки — время кадра UI, на котором исполнитель принял вибрацию).
    /// Быстрая прокрутка колеса зума не должна «смазывать» мотор в гул (решение 112): ограничитель частоты стоит в
    /// виджете и решает по ВРЕМЕНИ СОБЫТИЙ КАСАНИЯ, а не кадра UI — это другие часы, и два принятых тика могут получить
    /// метки одного кадра. Поэтому по этим меткам промежутки НЕ судят (сценарий `zoom` сверяет только число
    /// вибраций); интервал ограничителя доказывают юнит-тесты `ui-kit` на времени касаний.
    pub recent_queued: RecentHapticTimes,
}

/// Счётчики намерений объектива (сессия 13): ящик «последнее побеждает».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LensCounters {
    /// Намерений положено в ящик (в том числе заменивших ещё не прочитанное движком).
    pub published: u64,
    /// Из них при публикации движок уже был привязан и получил толчок.
    pub wakes_delivered: u64,
    /// Из них движок ещё не привязан: толчок пропущен, `bind` досылает его сам.
    pub wakes_before_engine_bound: u64,
}

/// Счётчики команд оболочке (галерея).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShellCommandCounters {
    pub queued: u64,
    pub not_attached: u64,
    pub backpressure: u64,
}

/// Счётчики команд рендеру «место видоискателя».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FramingCounters {
    /// Команда лежит в ящике потока рендера.
    pub delivered: u64,
    /// Поток рендера уже завершён.
    pub render_gone: u64,
    /// Рендер не поднимался.
    pub render_unavailable: u64,
    /// Прямоугольник экрана не прошёл проверку типа рендера (команда не отправлена).
    pub invalid_rect: u64,
}

/// Счётчики команд рендеру для композитора `Dual-Cam` PiP (сессия 09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DualCamRenderCounters {
    pub delivered: u64,
    pub render_gone: u64,
    pub render_unavailable: u64,
}

/// Счётчики запросов снимка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CaptureCounters {
    pub accepted: u64,
    pub rejected_busy: u64,
    pub rejected_unavailable: u64,
}

/// Счётчики звука затвора: итог каждой попытки по виду (звук — украшение, отказ не ломает снимок).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShutterSoundCounters {
    /// Команда поставлена в очередь платформы.
    pub queued: u64,
    /// Платформа не подключена (Activity нет): играть некому.
    pub not_attached: u64,
    /// Очередь команд платформы переполнена: звук отброшен.
    pub backpressure: u64,
}

/// Все счётчики исполнителя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EffectCounters {
    pub camera: CameraIntentCounters,
    pub haptics: HapticCounters,
    pub gallery: ShellCommandCounters,
    pub framing: FramingCounters,
    /// Команды рендеру для `Dual-Cam` PiP (`ViewfinderCommand::SetDualCam`).
    pub dual_cam: DualCamRenderCounters,
    pub capture: CaptureCounters,
    pub shutter_sound: ShutterSoundCounters,
    pub lens: LensCounters,
    /// Вид картинки и пресеты (решение 178): отказы библиотеки, доставка рендеру, запись файла.
    pub look: LookCounters,
    /// Цветовые приборы (14h): доставка намерений рендеру.
    pub scopes: ScopeCounters,
    /// Просьбы экрана спросить имя пресета (решение 197): исходы по видам.
    pub text: TextRequestCounters,
    /// Просьбы экрана открыть системный SAF-пикер (папка / USB OTG): исходы по видам.
    pub saf: SafRequestCounters,
    /// Ручное белое и команда «взять» (white-balance 02): принятое, отказы, досылки, недоставленные команды.
    pub white: WhiteIntentCounters,
    /// Ручная выдержка и ISO (сессия 08e): принятое, отказы и досылки по `QueueFull`.
    pub manual_exposure: ManualExposureIntentCounters,
    /// Пауза слежения за белым на время раздела калибровки: принятое и отказы (решение 289).
    pub white_hold: WhiteHoldCounters,
    /// Пауза автоэкспозиции на время CALIBRATE: принятое и отказы (08d).
    pub exposure_hold: ExposureHoldCounters,
    /// Настройки пользователя (16): изменения, память съёмки, доставка значений получателям (`app_settings`).
    pub settings: SettingsCounters,
    /// Видеорежим и `QuickTake` (сессия 10).
    pub video: VideoIntentCounters,
}
