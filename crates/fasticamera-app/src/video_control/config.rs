//! Настройки ритма службы видеозаписи и присутствие приложения на экране.

use std::time::Duration;

/// Ритм службы видеозаписи. Значения по умолчанию — продуктовые; тесты подставляют короткие.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoControlTiming {
    /// Как часто во время записи опрашивать кодер, место, прерывания и длительность (таймер на экране).
    pub recording_poll: Duration,
    /// Как часто в простое перепроверять съёмный носитель (SAF-папка, USB OTG) в режиме `VIDEO` на экране.
    /// Штатный `DCIM` по таймеру не опрашивается — только по событиям.
    pub storage_recheck: Duration,
    /// Сколько свежим считается известное свободное место: смена битрейта в этот срок пересчитывает остаток
    /// времени по нему, без нового JNI/SAF-опроса.
    pub free_bytes_fresh_for: Duration,
    /// Сколько ждать финализации контейнера при остановке (`moov`, закрытие файла).
    pub stop_finalize_timeout: Duration,
    /// Сколько поток владельца ждёт завершения службы при выключении (финализация активной записи внутри).
    pub shutdown_wait: Duration,
    /// Затишье, после которого пачка правок настроек даёт ОДИН перевзвод превью (каждый стоит `configure` камеры).
    pub preview_arm_settle: Duration,
    /// Пауза перед первым повтором неудавшегося взвода (камера после холодного открытия, рендер без поверхности);
    /// дальше пауза удваивается.
    pub preview_arm_retry_first_delay: Duration,
    /// Сколько повторов неудавшегося взвода подряд, прежде чем ждать новой просьбы экрана.
    pub preview_arm_retry_attempts: u32,
    /// Сколько снятый экран ещё не считается ушедшим: переустановка рендера не должна снимать и заново взводить
    /// превью (мигание картинки). Дольше — экран ушёл насовсем, служба возвращает камеру к базе.
    pub screen_detach_grace: Duration,
}

impl Default for VideoControlTiming {
    fn default() -> Self {
        Self {
            // 10 Гц: таймер записи и автостоп по USB/месту реагируют за доли секунды.
            recording_poll: Duration::from_millis(100),
            // Редкая перепроверка USB/SAF: JNI-опрос дорог, а вытаскивание флешки в простое не срочно.
            storage_recheck: Duration::from_secs(5),
            free_bytes_fresh_for: Duration::from_secs(30),
            stop_finalize_timeout: Duration::from_secs(3),
            // Отцепка рендера (до 3 с) + финализация (до 3 с) + запас.
            shutdown_wait: Duration::from_secs(8),
            // Быстрые тапы по поповеру (24 → 30 → 60) идут чаще раза в 150 мс; дольше пользователь уже ждёт картинку.
            preview_arm_settle: Duration::from_millis(150),
            // 0,5 → 1 → 2 → 4 с: холодное открытие камеры и возврат поверхности показа укладываются с запасом.
            preview_arm_retry_first_delay: Duration::from_millis(500),
            preview_arm_retry_attempts: 4,
            // Пересоздание поверхности и экрана укладывается в доли секунды; 2 с — с запасом на тяжёлый кадр.
            screen_detach_grace: Duration::from_secs(2),
        }
    }
}

impl VideoControlTiming {
    /// Политика повтора неудавшегося взвода превью.
    pub(super) fn preview_arm_retry(&self) -> super::preview::ArmRetryPolicy {
        super::preview::ArmRetryPolicy {
            first_delay: self.preview_arm_retry_first_delay,
            max_attempts: self.preview_arm_retry_attempts,
        }
    }
}

/// Видно ли приложение пользователю.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppPresence {
    /// На переднем плане.
    #[default]
    Foreground,
    /// Свёрнуто: старт записи запрещён, носитель не опрашивается.
    Background,
}
