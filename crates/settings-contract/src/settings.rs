//! Все настройки целиком.

use serde::{Deserialize, Serialize};

use crate::advanced::AdvancedSettings;
use crate::aids::{FeedbackSettings, FramingAids};
use crate::debug::DebugSettings;
use crate::denoise::DenoiseSettings;
use crate::exposure::ExposureSettings;
use crate::look::LookSettings;
use crate::photo::PhotoSettings;
use crate::preserve::PreserveSettings;
use crate::recorder::RecorderSettings;
use crate::timer::TimerSlots;
use crate::video::VideoSettings;
use crate::video_quick::VideoQuickDefaults;
use crate::white::WhiteSettings;

/// Настройки пользователя: то, что он выбрал сам. Состояние камеры (последняя белая, режим
/// Auto, память съёмки) сюда не входит. Любая группа, которой нет в файле, берёт умолчание.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AppSettings {
    /// Фото.
    pub photo: PhotoSettings,
    /// Экспозиция.
    pub exposure: ExposureSettings,
    /// Белое.
    pub white: WhiteSettings,
    /// Вид.
    pub look: LookSettings,
    /// Слоты таймера.
    pub timer: TimerSlots,
    /// Что помнить между запусками.
    pub preserve: PreserveSettings,
    /// Помощники кадрирования.
    pub aids: FramingAids,
    /// Отклик.
    pub feedback: FeedbackSettings,
    /// Дополнительно.
    pub advanced: AdvancedSettings,
    /// Рекордер серий RAW (значение есть во всех сборках, строка экрана — только в сборке REC).
    pub recorder: RecorderSettings,
    /// Шумодав видоискателя (DN102–DN104).
    pub denoise: DenoiseSettings,
    /// Видеорежим (план `video`, сессия 01): действующие значения, включая живой быстрый выбор экрана.
    pub video: VideoSettings,
    /// Умолчания быстрых видео-переключателей из `Settings → Video` (решение 09.12.2026, пункт A).
    pub video_defaults: VideoQuickDefaults,
    /// Отладка: журнал «чёрного ящика» (FR16–FR19). Файл без группы берёт умолчание (выключено).
    pub debug: DebugSettings,
}
