//! Счётчики исполнителя настроек: каждый исход виден числом, а не только строкой журнала.

use super::delivery::DeliveryCounters;

/// Счётчики эффектов настроек и доставки их значений получателям (читает отчёт экрана).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SettingsCounters {
    /// `Effect::Settings`, принятые владельцем: значение изменилось, поколение выросло.
    pub changes_applied: u64,
    /// `Effect::Settings`, где значение уже такое: ничего не изменилось и не пишется.
    pub changes_already_in_state: u64,
    /// `Effect::Settings`, отвергнутые владельцем; экрану вернулось `SettingRejected`.
    pub changes_rejected: u64,
    /// `Effect::RememberShooting`: память съёмки обновлена (запись на диск запрошена).
    pub shooting_stored: u64,
    /// `Effect::RememberShooting`, когда ни один тумблер «Сохранять» не включён.
    pub shooting_not_preserved: u64,
    /// `Effect::RememberShooting`, когда помнимые поля уже равны переданным.
    pub shooting_unchanged: u64,
    /// Экрану отправлен новый снимок настроек (`SettingsFactsChanged`).
    pub facts_sent: u64,
    /// Экрану отправлена запомненная съёмка при установке (`ShootingRestored`).
    pub shooting_restores_sent: u64,
    /// Вибро-отклики, не сыгранные из-за настройки «Вибро-отклик: выкл».
    pub haptics_muted: u64,
    /// Неудачные записи `settings.json` в потоке записи (предупреждение `SaveFailed` лежит в снимке).
    pub persistence_failures: u64,
    /// Доставка защиты от мерцания движку.
    pub flicker: DeliveryCounters,
    /// Доставка приоритета частоты кадров / выдержки в темноте движку.
    pub low_light_priority: DeliveryCounters,
    /// Доставка потолка авто-выдержки фото движку.
    pub low_light_max_shutter: DeliveryCounters,
    /// Доставка правила возврата белого движку.
    pub white_rule: DeliveryCounters,
    /// Доставка скорости слежения за белым движку.
    pub white_speed: DeliveryCounters,
    /// Доставка коррекции виньетирования рендеру.
    pub lens_shading: DeliveryCounters,
    /// Доставка частоты замера автоматики рендеру (FR39).
    pub metering_period: DeliveryCounters,
    /// Доставка режима шумодава видоискателя рендеру.
    pub denoise_mode: DeliveryCounters,
    /// Доставка политики и слоёв шумодава видоискателя рендеру.
    pub denoise_policy: DeliveryCounters,
    /// Доставка общей силы шумодава видоискателя рендеру.
    pub denoise_strength: DeliveryCounters,
    /// Доставка политики совмещения кадров по картинке рендеру.
    pub denoise_alignment: DeliveryCounters,
    /// Доставка паузы потока камеры движку.
    pub pause: DeliveryCounters,
    /// Доставка авто-снижения FPS в темноте движку.
    pub video_auto_low_light_fps: DeliveryCounters,
    /// Доставка потолка выдержки видео ради резкости при движении движку.
    pub video_motion_shutter_cap: DeliveryCounters,
    /// Доставка режима `LOG View Assist` рендеру.
    pub video_view_assist: DeliveryCounters,
    /// Значения плана снимка заменены (после изменения снимка настроек).
    pub still_plan_replacements: u64,
}
