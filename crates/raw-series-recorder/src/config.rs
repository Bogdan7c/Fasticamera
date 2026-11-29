//! Параметры рекордера серий. Приложение читает их из своего JSON (`deny_unknown_fields`:
//! опечатка в ключе — ошибка, а не молча забытая настройка); числа живут только здесь.

use std::num::NonZeroUsize;
use std::time::Duration;

use raw_frame_stream::LosslessQueuePlan;
use serde::Deserialize;

/// Сколько кадров рекордер держит вынутыми из очереди одновременно: ровно один, пока пишет его на диск.
const FRAMES_HELD_WHILE_WRITING: usize = 1;

/// Параметры рекордера. Значения по умолчанию подобраны под замеры зонда `series_write` (29.11.2026):
/// RAW10 4096×3072 ≈ 15,7 МБ на кадр, запись во флеш p50 11–13 мс на кадр при кадре каждые 16,7 мс.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RecorderConfig {
    /// Шаг ожидания кадра. Столько максимум проходит между проверками «отмена», «прервали», «кадры
    /// перестали идти». Не задержка записи: кадр, пришедший раньше, будит рекордер сразу.
    pub wait_tick_ms: u32,
    /// Сколько `begin` ждёт первый кадр после включения приёма. Первый кадр нужен, чтобы узнать
    /// камеру (имя серии), раскладку буфера и точный размер кадра (проверка места). Живая камера
    /// даёт кадр за десятки миллисекунд; 2 с — запас на перезапуск потока.
    pub first_frame_timeout_ms: u32,
    /// Сколько можно не получать ни кадров, ни событий посреди серии, прежде чем назвать серию
    /// оборванной (камера встала без `end_stream`). Иначе серия по меткам сенсора не кончилась бы никогда.
    pub frame_stall_timeout_ms: u32,
    /// Запас свободного места сверх нужного серии, байты: манифест, журнал, гироскоп и то, что в
    /// это время пишут другие. 256 МиБ ≈ 16 кадров RAW10 4096×3072.
    pub free_space_reserve_bytes: u64,
    /// Запас гироскопа ДО метки первого кадра, мс: оценка смаза смотрит в прошлое кадра.
    pub gyro_margin_before_ms: u32,
    /// Запас гироскопа ПОСЛЕ метки последнего кадра, мс: рекордер ждёт, пока часы гироскопа его покроют.
    pub gyro_margin_after_ms: u32,
    /// Сколько стенных миллисекунд рекордер ждёт этот хвост гироскопа, не больше. Датчик может встать;
    /// серия тогда закрывается с дырой, которую видно читателю.
    pub gyro_tail_wait_timeout_ms: u32,
    /// Сколько порт чтения буфера ждёт acquire-fence кадра. На OnePlus 11 HAL отдаёт буфер готовым
    /// (00 C4), поэтому сотни миллисекунд хватает с запасом. Рекордер сам fence не ждёт: число
    /// читает приложение и передаёт своей реализации порта.
    pub fence_timeout_ms: u32,
    /// Сколько ячеек (подготовленных кадров) конвейер держит между копией и записью на флеш. Каждая
    /// ячейка — целый шаг записи кадра (RAW10 4096×3072 ≈ 15,7 МБ). Пока флеш пишет одну ячейку, копия
    /// готовит следующие; запас сглаживает выбросы записи. 4 ячейки ≈ 63 МБ: одна пишется, одна
    /// готовится и две — запас на выброс записи (≈ 67 мс при 60 к/с поверх очереди в 8 кадров). Меньше
    /// 2 конвейер не перекрывает стадии; не менее 1 (проверяется типом).
    pub staging_slots: NonZeroUsize,
    /// Сколько ждать возврата ячейки от записи на флеш, прежде чем назвать накопитель вставшим
    /// (серия закрывается `WriteFailed`). Пока ждём, кадры копятся в очереди и при её переполнении
    /// честно становятся пропусками `QueueOverflow`.
    pub staging_wait_timeout_ms: u32,
    /// Глубина очереди «ни одного молча»: сколько кадров переживёт рекордер, пока диск занят.
    /// 8 кадров при 60 к/с ≈ 133 мс — перекрывает редкий выброс записи (p50 12 мс), но кадры держат
    /// буферы камеры (8 × 15,7 МБ), поэтому глубина невелика.
    pub queue_depth: NonZeroUsize,
    /// Ширина вырезки по умолчанию, пиксели (выравнивается вниз под правила области).
    pub default_crop_width_px: u32,
    /// Высота вырезки по умолчанию, пиксели (выравнивается вниз под правила области).
    pub default_crop_height_px: u32,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        Self {
            wait_tick_ms: 20,
            first_frame_timeout_ms: 2_000,
            frame_stall_timeout_ms: 1_000,
            free_space_reserve_bytes: 256 * 1024 * 1024,
            gyro_margin_before_ms: 200,
            gyro_margin_after_ms: 200,
            gyro_tail_wait_timeout_ms: 1_000,
            fence_timeout_ms: 500,
            staging_slots: NonZeroUsize::new(4).unwrap_or(NonZeroUsize::MIN),
            staging_wait_timeout_ms: 3_000,
            queue_depth: NonZeroUsize::new(8).unwrap_or(NonZeroUsize::MIN),
            // 512×512 — десятки тысяч пикселей каждого цвета мозаики: хватает для статистики шума.
            default_crop_width_px: 512,
            default_crop_height_px: 512,
        }
    }
}

/// Недопустимые параметры рекордера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecorderConfigError {
    #[error("raw_series.{field} = 0: значение должно быть больше нуля")]
    ZeroValue { field: &'static str },
}

impl RecorderConfig {
    /// Проверяет значения, без которых рекордер не работает (ноль в шаге ожидания — это опрос без сна).
    pub fn validate(&self) -> Result<(), RecorderConfigError> {
        let must_be_positive = [
            ("wait_tick_ms", u64::from(self.wait_tick_ms)),
            ("first_frame_timeout_ms", u64::from(self.first_frame_timeout_ms)),
            ("frame_stall_timeout_ms", u64::from(self.frame_stall_timeout_ms)),
            ("staging_wait_timeout_ms", u64::from(self.staging_wait_timeout_ms)),
            ("default_crop_width_px", u64::from(self.default_crop_width_px)),
            ("default_crop_height_px", u64::from(self.default_crop_height_px)),
        ];
        for (field, value) in must_be_positive {
            if value == 0 {
                return Err(RecorderConfigError::ZeroValue { field });
            }
        }
        Ok(())
    }

    /// План очереди для `RawFrameStream::attach_lossless_consumer`. Приложение зовёт его ДО
    /// `begin_stream`: пул камеры должен вырасти на буферы очереди.
    pub fn queue_plan(&self) -> LosslessQueuePlan {
        LosslessQueuePlan {
            queue_depth: self.queue_depth,
            held_by_consumer: FRAMES_HELD_WHILE_WRITING,
        }
    }

    pub(crate) fn wait_tick(&self) -> Duration {
        Duration::from_millis(u64::from(self.wait_tick_ms))
    }

    pub(crate) fn first_frame_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.first_frame_timeout_ms))
    }

    pub(crate) fn frame_stall_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.frame_stall_timeout_ms))
    }

    pub(crate) fn staging_wait_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.staging_wait_timeout_ms))
    }

    pub(crate) fn gyro_margin_before(&self) -> Duration {
        Duration::from_millis(u64::from(self.gyro_margin_before_ms))
    }

    pub(crate) fn gyro_margin_after(&self) -> Duration {
        Duration::from_millis(u64::from(self.gyro_margin_after_ms))
    }

    pub(crate) fn gyro_tail_wait_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.gyro_tail_wait_timeout_ms))
    }

    /// Таймаут fence для порта чтения буфера (приложение берёт его отсюда).
    pub fn fence_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.fence_timeout_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_json_gives_documented_defaults() {
        let config: RecorderConfig = serde_json::from_str("{}").expect("пустой JSON — значения по умолчанию");
        assert_eq!(config, RecorderConfig::default());
        assert_eq!(config.queue_depth.get(), 8);
        config.validate().expect("умолчания допустимы");
    }

    #[test]
    fn partial_json_overrides_only_named_fields() {
        let config: RecorderConfig =
            serde_json::from_str(r#"{"queue_depth": 12, "gyro_margin_after_ms": 500}"#).expect("частичный JSON");
        assert_eq!(config.queue_depth.get(), 12);
        assert_eq!(config.gyro_margin_after_ms, 500);
        assert_eq!(config.wait_tick_ms, RecorderConfig::default().wait_tick_ms);
    }

    #[test]
    fn unknown_key_is_an_error_not_a_silently_ignored_setting() {
        let result = serde_json::from_str::<RecorderConfig>(r#"{"queue_dept": 12}"#);
        assert!(result.is_err(), "опечатка в ключе должна быть ошибкой");
    }

    #[test]
    fn zero_queue_depth_is_rejected_by_the_type() {
        assert!(serde_json::from_str::<RecorderConfig>(r#"{"queue_depth": 0}"#).is_err());
    }

    #[test]
    fn staging_pool_defaults_and_rejects_zero_slots() {
        let config = RecorderConfig::default();
        assert_eq!(config.staging_slots.get(), 4);
        assert!(serde_json::from_str::<RecorderConfig>(r#"{"staging_slots": 0}"#).is_err());
        let zero_wait = RecorderConfig {
            staging_wait_timeout_ms: 0,
            ..RecorderConfig::default()
        };
        assert_eq!(
            zero_wait.validate(),
            Err(RecorderConfigError::ZeroValue {
                field: "staging_wait_timeout_ms"
            })
        );
    }

    #[test]
    fn zero_wait_tick_fails_validation() {
        let config = RecorderConfig {
            wait_tick_ms: 0,
            ..RecorderConfig::default()
        };
        assert_eq!(
            config.validate(),
            Err(RecorderConfigError::ZeroValue { field: "wait_tick_ms" })
        );
    }

    #[test]
    fn queue_plan_holds_one_frame_for_the_writer() {
        let plan = RecorderConfig::default().queue_plan();
        assert_eq!(plan.queue_depth.get(), 8);
        assert_eq!(plan.held_by_consumer, 1);
    }
}
