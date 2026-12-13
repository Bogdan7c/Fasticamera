//! Настройки журнала: размеры очереди и предыстории, периоды потока записи.
//!
//! Все значения — именованные константы с объяснением: журнал не хардкодит числа в логике, а
//! агент может переопределить любое из них конфигом запуска (решение E16 плана). Значения
//! проверяет [`JournalConfig::validate`]: ноль и «слишком большое» отвергаются ошибкой с именем поля.

use std::time::Duration;

use serde::Serialize;

/// Ёмкость очереди записей. 8192 записей покрывают ~2 с пиковой нагрузки (4K60: десятки записей
/// на кадр) с запасом; запись фиксированного размера, так что очередь занимает порядка мегабайта.
pub const DEFAULT_QUEUE_CAPACITY: usize = 8192;
/// Период опроса очереди потоком записи. 20 мс: очередь не успевает заполниться, а поток почти не
/// будит процессор. Поток никогда не спит на самой очереди (см. `writer`), только на таймере.
pub const DEFAULT_DRAIN_INTERVAL_MS: u64 = 20;
/// Не реже этого периода записанное уходит на диск (`write`, без `fsync`): мгновенная гибель
/// процесса теряет не больше последней четверти секунды (E5).
pub const DEFAULT_FLUSH_INTERVAL_MS: u64 = 250;
/// Сколько последних миллисекунд записей держится в памяти вне записи (E6): при старте записи
/// они попадают в файл сразу после заголовка. Владелец принял 2 с (решение сессии 01).
pub const DEFAULT_PREHISTORY_MS: u64 = 2000;
/// Предел предыстории по числу записей, чтобы память была ограничена при любой нагрузке.
pub const DEFAULT_PREHISTORY_MAX_RECORDS: usize = 8192;
/// Сторона сетки зон сводки шейдера по умолчанию (FR21): 4×4 зон. Мельче сетка — точнее место, но больше работы
/// видеокарты и больше чисел в журнале; 4×4 — выбор владельца сессии 01a.
pub const DEFAULT_SUMMARY_GRID_SIDE: u32 = 4;
/// Жёсткий предел стороны сетки зон: 32×32 (FR34; до сессии 04 было 16×16). Это число зашито в размеры массивов
/// (запись полосы сводок и буфер видеокарты выделяются под него один раз), поэтому конфиг может только уменьшить
/// предел, не увеличить. Выросла и запись сводки: 32×32 зоны × 12 полей × 4 байта ≈ 48 КБ.
pub const MAX_SUMMARY_GRID_SIDE: u32 = 32;
/// Ёмкость полосы сводок шейдера. Поток записи опрашивает полосу раз в 20 мс (`DEFAULT_DRAIN_INTERVAL_MS`), а
/// сводок на кадр после сессии 04 около семи (две стадии основной обработки, хвост, стабилизатор и четыре стадии
/// шумодава): ≈ 420 в секунду на 60 к/с, то есть 8–9 за такт. 128 мест — запас более чем в десять раз для такого
/// режима (64 хватало на ≈ 3 за такт). Место весит около 48 КБ (запись фиксированного размера под сетку 32×32),
/// поэтому полоса занимает около 6,3 МБ, выделяемых заранее при первом включении журнала.
pub const DEFAULT_SUMMARY_QUEUE_CAPACITY: usize = 128;
/// Ёмкость широкой полосы слоя `stabilization`. Слой пишет до четырёх записей на кадр (`stab_input`, `stab_frame`,
/// пачка `gyro_samples` и при полной сетке `stab_grid`): около 240 в секунду на 60 к/с и около 480 на 120 к/с. Поток
/// записи вычерпывает полосу каждые 20 мс (`DEFAULT_DRAIN_INTERVAL_MS`), то есть обычно в ней лежит 5–10 записей;
/// 250 мс (`DEFAULT_FLUSH_INTERVAL_MS`) — период сброса на диск, а не опроса, и полоса от него не зависит.
/// 256 мест — запас примерно в 1 с на 60 к/с и 0,5 с на 120 к/с, то есть переживает затор потока записи на десятки
/// тактов. Место весит около 2,4 КБ (запись самой крупной формы, `stab_grid`), полоса — около 0,6 МБ.
pub const DEFAULT_STABILIZATION_QUEUE_CAPACITY: usize = 256;
/// Ёмкость полосы `processing` (слои `denoise` и `processing_zoom`, сессия 04). Слои пишут по кадру: `denoise_frame`,
/// при встроенном совмещении `denoise_align`, `processing_params` на смену параметров и `zoom_plan` в видео — то есть
/// до четырёх записей на кадр, около 240 в секунду на 60 к/с. Поток записи вычерпывает полосу каждые 20 мс, обычно в
/// ней 5–10 записей; 256 мест — запас около секунды на 60 к/с. Место весит 584 байта (самая крупная запись —
/// `denoise_align` с 24 плитками), полоса — около 150 КБ.
pub const DEFAULT_PROCESSING_QUEUE_CAPACITY: usize = 256;
/// Ёмкость полосы `three_a` (слои `exposure`, `white`, `focus`, сессия 05). Слои пишут по кадру: `ae_frame`,
/// `exposure_frame`, `white_frame`, `white_hint`, `focus_frame` (до пяти записей на кадр) плюс `ae_metering` на каждый
/// замер и редкие записи движка (`ae_request`, `white_state`, `focus_state`, `ae_proposal_review`): около 300 в секунду
/// на 60 к/с. Поток записи вычерпывает полосу каждые 20 мс, обычно в ней 5–10 записей; 256 мест — запас около секунды
/// на 60 к/с. Место весит около 312 байт (размер самой крупной записи, `ae_request`, закреплён тестом), полоса — около 80 КБ.
pub const DEFAULT_THREE_A_QUEUE_CAPACITY: usize = 256;
/// Сколько управляющий поток ждёт ответ потока записи на `begin_recording`/`end_recording`.
/// Открытие файла на медленном накопителе занимает сотни миллисекунд; две секунды — запас, после
/// которого исход честно становится `Timeout`, а не вечным ожиданием.
pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 2000;

/// Границы допустимых значений (нижняя всегда 1: ноль в каждом из полей — ошибка настройки).
const MAX_QUEUE_CAPACITY: u64 = 1_048_576;
const MAX_DRAIN_INTERVAL_MS: u64 = 1000;
const MAX_FLUSH_INTERVAL_MS: u64 = 10_000;
const MAX_PREHISTORY_MS: u64 = 60_000;
const MAX_PREHISTORY_RECORDS: u64 = 1_048_576;
const MAX_COMMAND_TIMEOUT_MS: u64 = 60_000;
/// Предел ёмкости полосы сводок: 512 мест ≈ 25 МБ (запись ≈ 48 КБ под сетку 32×32), выделяемых заранее при первом
/// включении журнала. До сессии 04 было 1024 мест по 12 КБ (≈ 12,6 МБ); с 48 КБ на место прежний предел дал бы 50 МБ.
const MAX_SUMMARY_QUEUE_CAPACITY: u64 = 512;
/// Предел ёмкости полосы слоя `stabilization`: 4096 мест ≈ 10 МБ, выделяемых заранее при первом включении журнала.
const MAX_STABILIZATION_QUEUE_CAPACITY: u64 = 4096;
/// Предел ёмкости полосы `processing`: 4096 мест ≈ 2,3 МБ, выделяемых заранее.
const MAX_PROCESSING_QUEUE_CAPACITY: u64 = 4096;
/// Предел ёмкости полосы `three_a`: 4096 мест, выделяемых заранее.
const MAX_THREE_A_QUEUE_CAPACITY: u64 = 4096;

/// Значение поля конфига вне допустимых границ.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("journal config: `{field}` = {value} is outside {min}..={max}")]
pub struct ConfigError {
    /// Имя поля [`JournalConfig`], как оно названо в конфиге запуска.
    pub field: &'static str,
    /// Присланное значение.
    pub value: u64,
    /// Минимум (включительно).
    pub min: u64,
    /// Максимум (включительно).
    pub max: u64,
}

/// Настройки журнала. Пишутся в заголовок файла (`header.config`), чтобы по файлу было видно,
/// в каких условиях он снят.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JournalConfig {
    /// Ёмкость очереди записей между системами и потоком записи.
    pub queue_capacity: usize,
    /// Период опроса очереди потоком записи, мс.
    pub drain_interval_ms: u64,
    /// Наибольший промежуток между сбросами записанного на диск, мс.
    pub flush_interval_ms: u64,
    /// Длина предыстории в памяти, мс.
    pub prehistory_ms: u64,
    /// Предел предыстории по числу записей.
    pub prehistory_max_records: usize,
    /// Срок ожидания ответа потока записи на управляющую команду, мс.
    ///
    /// Расхождение со схемой брифа: поле добавлено к пяти заданным и попадает в `header.config`.
    pub command_timeout_ms: u64,
    /// Наибольшая сторона сетки зон сводки, которую служба применит (не больше [`MAX_SUMMARY_GRID_SIDE`]).
    /// Желание владельца крупнее этого значения урезается до него с записью в лог.
    pub summary_grid_max_side: u32,
    /// Ёмкость отдельной полосы сводок шейдера (записи фиксированного размера под сетку 32×32).
    pub summary_queue_capacity: usize,
    /// Ёмкость широкой полосы слоя `stabilization` (записи фиксированного размера до ≈ 2,4 КБ).
    pub stabilization_queue_capacity: usize,
    /// Ёмкость полосы `processing` слоёв `denoise` и `processing_zoom` (записи фиксированного размера по 584 байта).
    pub processing_queue_capacity: usize,
    /// Ёмкость полосы `three_a` слоёв `exposure`, `white` и `focus` (записи фиксированного размера по ≈ 300 байт).
    pub three_a_queue_capacity: usize,
}

impl Default for JournalConfig {
    fn default() -> Self {
        Self {
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            drain_interval_ms: DEFAULT_DRAIN_INTERVAL_MS,
            flush_interval_ms: DEFAULT_FLUSH_INTERVAL_MS,
            prehistory_ms: DEFAULT_PREHISTORY_MS,
            prehistory_max_records: DEFAULT_PREHISTORY_MAX_RECORDS,
            command_timeout_ms: DEFAULT_COMMAND_TIMEOUT_MS,
            summary_grid_max_side: MAX_SUMMARY_GRID_SIDE,
            summary_queue_capacity: DEFAULT_SUMMARY_QUEUE_CAPACITY,
            stabilization_queue_capacity: DEFAULT_STABILIZATION_QUEUE_CAPACITY,
            processing_queue_capacity: DEFAULT_PROCESSING_QUEUE_CAPACITY,
            three_a_queue_capacity: DEFAULT_THREE_A_QUEUE_CAPACITY,
        }
    }
}

impl JournalConfig {
    /// Проверяет все поля; первое неверное называется в ошибке по имени.
    pub fn validate(&self) -> Result<(), ConfigError> {
        check_range("queue_capacity", self.queue_capacity as u64, MAX_QUEUE_CAPACITY)?;
        check_range("drain_interval_ms", self.drain_interval_ms, MAX_DRAIN_INTERVAL_MS)?;
        check_range("flush_interval_ms", self.flush_interval_ms, MAX_FLUSH_INTERVAL_MS)?;
        check_range("prehistory_ms", self.prehistory_ms, MAX_PREHISTORY_MS)?;
        check_range(
            "prehistory_max_records",
            self.prehistory_max_records as u64,
            MAX_PREHISTORY_RECORDS,
        )?;
        check_range("command_timeout_ms", self.command_timeout_ms, MAX_COMMAND_TIMEOUT_MS)?;
        check_range(
            "summary_grid_max_side",
            u64::from(self.summary_grid_max_side),
            u64::from(MAX_SUMMARY_GRID_SIDE),
        )?;
        check_range(
            "summary_queue_capacity",
            self.summary_queue_capacity as u64,
            MAX_SUMMARY_QUEUE_CAPACITY,
        )?;
        check_range(
            "stabilization_queue_capacity",
            self.stabilization_queue_capacity as u64,
            MAX_STABILIZATION_QUEUE_CAPACITY,
        )?;
        check_range(
            "processing_queue_capacity",
            self.processing_queue_capacity as u64,
            MAX_PROCESSING_QUEUE_CAPACITY,
        )?;
        check_range(
            "three_a_queue_capacity",
            self.three_a_queue_capacity as u64,
            MAX_THREE_A_QUEUE_CAPACITY,
        )
    }

    /// Период опроса очереди как `Duration`.
    pub(crate) fn drain_interval(&self) -> Duration {
        Duration::from_millis(self.drain_interval_ms)
    }

    /// Период сброса на диск как `Duration`.
    pub(crate) fn flush_interval(&self) -> Duration {
        Duration::from_millis(self.flush_interval_ms)
    }

    /// Срок ожидания ответа потока записи как `Duration`.
    pub(crate) fn command_timeout(&self) -> Duration {
        Duration::from_millis(self.command_timeout_ms)
    }

    /// Длина предыстории в наносекундах (шкала меток `t`).
    pub(crate) fn prehistory_ns(&self) -> u64 {
        self.prehistory_ms.saturating_mul(1_000_000)
    }
}

fn check_range(field: &'static str, value: u64, max: u64) -> Result<(), ConfigError> {
    const MIN: u64 = 1;
    if (MIN..=max).contains(&value) {
        Ok(())
    } else {
        Err(ConfigError {
            field,
            value,
            min: MIN,
            max,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        assert_eq!(JournalConfig::default().validate(), Ok(()));
    }

    /// Умолчание не выше жёсткого предела сетки, а сетка по умолчанию помещается в предел конфига.
    #[test]
    fn summary_defaults_fit_the_hard_caps() {
        let config = JournalConfig::default();
        assert_eq!(config.summary_grid_max_side, MAX_SUMMARY_GRID_SIDE);
        assert!(DEFAULT_SUMMARY_GRID_SIDE <= config.summary_grid_max_side);
        assert_eq!(config.summary_queue_capacity, 128);
        assert_eq!(config.processing_queue_capacity, 256);
        assert_eq!(config.three_a_queue_capacity, 256);
    }

    /// Каждое поле отвергает 0 и «слишком большое», и ошибка называет именно это поле.
    #[test]
    fn every_field_rejects_zero_and_too_large_naming_the_field() {
        type Setter = fn(&mut JournalConfig, u64);
        let cases: [(&str, Setter, u64); 11] = [
            (
                "queue_capacity",
                |c, v| c.queue_capacity = v as usize,
                MAX_QUEUE_CAPACITY,
            ),
            (
                "drain_interval_ms",
                |c, v| c.drain_interval_ms = v,
                MAX_DRAIN_INTERVAL_MS,
            ),
            (
                "flush_interval_ms",
                |c, v| c.flush_interval_ms = v,
                MAX_FLUSH_INTERVAL_MS,
            ),
            ("prehistory_ms", |c, v| c.prehistory_ms = v, MAX_PREHISTORY_MS),
            (
                "prehistory_max_records",
                |c, v| c.prehistory_max_records = v as usize,
                MAX_PREHISTORY_RECORDS,
            ),
            (
                "command_timeout_ms",
                |c, v| c.command_timeout_ms = v,
                MAX_COMMAND_TIMEOUT_MS,
            ),
            (
                "summary_grid_max_side",
                |c, v| c.summary_grid_max_side = v as u32,
                u64::from(MAX_SUMMARY_GRID_SIDE),
            ),
            (
                "summary_queue_capacity",
                |c, v| c.summary_queue_capacity = v as usize,
                MAX_SUMMARY_QUEUE_CAPACITY,
            ),
            (
                "stabilization_queue_capacity",
                |c, v| c.stabilization_queue_capacity = v as usize,
                MAX_STABILIZATION_QUEUE_CAPACITY,
            ),
            (
                "processing_queue_capacity",
                |c, v| c.processing_queue_capacity = v as usize,
                MAX_PROCESSING_QUEUE_CAPACITY,
            ),
            (
                "three_a_queue_capacity",
                |c, v| c.three_a_queue_capacity = v as usize,
                MAX_THREE_A_QUEUE_CAPACITY,
            ),
        ];
        for (name, set, max) in cases {
            for bad in [0, max + 1] {
                let mut config = JournalConfig::default();
                set(&mut config, bad);
                let error = config.validate().expect_err(name);
                assert_eq!(error.field, name);
                assert_eq!(error.value, bad);
                assert!(error.to_string().contains(name), "{error}");
            }
            // Граница включительна: максимум допустим.
            let mut config = JournalConfig::default();
            set(&mut config, max);
            assert_eq!(config.validate(), Ok(()), "{name}");
        }
    }
}
