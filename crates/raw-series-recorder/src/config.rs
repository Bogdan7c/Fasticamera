//! Параметры рекордера сцены. Приложение читает их из своего JSON (`deny_unknown_fields`: опечатка в
//! ключе — ошибка, а не молча забытая настройка); числа живут только здесь, в коде их нет.

use std::num::NonZeroUsize;
use std::time::Duration;

use raw_frame_stream::LosslessQueuePlan;
use serde::Deserialize;

/// Сколько кадров рекордер держит вынутыми из очереди одновременно: ровно один, пока копирует его
/// в ячейку. Придержанные у границы кадры лежат копиями в ячейках, а не арендами камеры (см. `gate`).
const LEASES_HELD_WHILE_STAGING: usize = 1;

/// Кадры-эталоны сцены (FR124): готовое видео без сжатия раз в период. Пишутся, только когда включён тумблер
/// «Reference Frames»; эти числа — сколько и как.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ReferenceFramesConfig {
    /// Период эталонов от начала сцены, мс.
    pub period_ms: u32,
    /// Приёмных буферов видеокарты; каждый — картинка целиком (1080p — 8 МБ, 4K — 33 МБ). Выделяются при старте.
    pub buffers: NonZeroUsize,
    /// Предел объёма эталонов внутри предела сцены, байты: столько самое большее они отнимают у кадров сенсора.
    pub limit_bytes: u64,
    /// Сколько кадров сенсора может ждать писателя, чтобы эталон ещё писался; больше — эталон пропущен.
    pub max_writer_backlog_frames: usize,
}

impl Default for ReferenceFramesConfig {
    fn default() -> Self {
        Self {
            period_ms: 1_000,
            buffers: nonzero(3),
            // 19 эталонов 4K по 33 МБ ≈ 630 МБ; с запасом на более длинную сцену на 30 к/с.
            limit_bytes: 1_500_000_000,
            max_writer_backlog_frames: 3,
        }
    }
}

/// Параметры рекордера сцены.
///
/// Умолчания подобраны под замеры `sim-01`/`sim-04` (E96): RAW10 4096×3072 ≈ 15,7 МБ на кадр, 60 к/с.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SceneRecorderConfig {
    /// Шаг ожидания кадра. Столько максимум проходит между проверками «сцену кончили», «кадры
    /// перестали идти». Не задержка записи: кадр, пришедший раньше, будит поток сразу.
    pub wait_tick_ms: u32,
    /// Сколько `prepare` ждёт первый кадр каждого потока. Первый кадр нужен, чтобы узнать камеру,
    /// раскладку буфера и размер кадра (проверка места, ячейки, файл сцены).
    pub first_frame_timeout_ms: u32,
    /// Сколько можно не получать ни кадров, ни событий потока (не на паузе), прежде чем назвать сцену
    /// оборванной камерой (камера встала без `end_stream`).
    pub frame_stall_timeout_ms: u32,
    /// Сколько ждать новый поток после конца прежнего (`end_stream`). Так выглядят переворот, холодная смена объектива
    /// и пересборка сессии: кадр нового потока пришёл в срок — сцена идёт дальше; не пришёл — камера отключилась, и
    /// сцена кончается. На телефоне пауза между кадрами 350–530 мс; запас — на горячий телефон и на повторное
    /// открытие камеры после сбоя (движок ждёт перед ним 200 и 500 мс).
    pub stream_resume_timeout_ms: u32,
    /// Глубина очереди «ни одного молча»: сколько кадров переживёт рекордер, пока накопитель занят.
    /// 8 кадров при 60 к/с ≈ 133 мс.
    pub queue_depth: NonZeroUsize,
    /// Сколько ячеек (подготовленных кадров) конвейер держит между копией и записью на накопитель на
    /// каждый поток. Каждая — шаг записи кадра (≈ 15,7 МБ). Страховка от пиков записи: 6 ячеек ≈ 94 МБ.
    /// Замер покажет, нужно ли больше. Меньше 2 конвейер не перекрывает стадии.
    pub staging_cells: NonZeroUsize,
    /// Сколько ждать возврата ячейки от записи, прежде чем назвать накопитель вставшим (`WriteFailed`).
    /// Пока ждём, кадры копятся в очереди и при её переполнении честно кончают сцену потерей рекордера.
    pub staging_wait_timeout_ms: u32,
    /// Предел объёма сцены, байты: сумма файлов кадров. 18 ГБ — это до 19 с на 60 к/с (FR68, E96).
    pub scene_limit_bytes: u64,
    /// Предел одного файла кадров, байты. От него зависит память читателя сцены (индекс сегмента).
    pub segment_limit_bytes: u64,
    /// Запас свободного места сверх предела сцены, байты: манифест, журнал, датчики, звук, ответы камеры.
    pub free_space_reserve_bytes: u64,
    /// Минимальная полезная длина сцены, мс: если места не хватает на разгон и эту длину, старт отказан.
    pub min_useful_ms: u32,
    /// Длина разгона, мс (FR85): первые секунды сцены, пока память алгоритмов набирается заново.
    ///
    /// Умолчание нужно только собственным тестам рекордера. На телефоне число сюда вписывает приложение на каждую
    /// сцену: служба сцены вычисляет разгон по частоте кадров и памяти шумодава (FR94), а ключ
    /// `raw_scene.recorder.warm_up_ms` в конфиге приложения отвергается. Рекордер лишь исполняет полученное число.
    pub warm_up_ms: u32,
    /// Сколько кадров можно придержать у границы сцены, пока приложение не подтвердило её. Придержанный
    /// кадр — копия в ячейке (камера свой буфер получает сразу), поэтому предел не больше числа ячеек.
    pub gate_hold_limit_frames: usize,
    /// Период чтения датчиков, мс. Кольца датчиков держат секунды истории, так что период не критичен.
    pub sensor_poll_ms: u32,
    /// Запас данных датчиков ДО метки первого записанного кадра, мс: стабилизатору и оценке смаза нужно прошлое.
    pub sensor_lead_ms: u32,
    /// Сколько блоков микрофона может ждать записи; больше — блок теряется с пометкой пробела.
    pub audio_queue_blocks: NonZeroUsize,
    /// Сколько порт чтения буфера ждёт acquire-fence кадра. Рекордер fence сам не ждёт: число читает
    /// приложение и передаёт своей реализации порта.
    pub fence_timeout_ms: u32,
    /// Кадры-эталоны (период, буферы, предел). Период и буферы читает приложение и передаёт потоку рендера.
    pub reference_frames: ReferenceFramesConfig,
}

impl Default for SceneRecorderConfig {
    fn default() -> Self {
        Self {
            wait_tick_ms: 20,
            first_frame_timeout_ms: 2_000,
            frame_stall_timeout_ms: 1_000,
            stream_resume_timeout_ms: 3_000,
            queue_depth: nonzero(8),
            staging_cells: nonzero(6),
            staging_wait_timeout_ms: 3_000,
            scene_limit_bytes: 18_000_000_000,
            segment_limit_bytes: 2 * 1024 * 1024 * 1024,
            free_space_reserve_bytes: 512 * 1024 * 1024,
            min_useful_ms: 5_000,
            warm_up_ms: 3_000,
            gate_hold_limit_frames: 4,
            sensor_poll_ms: 50,
            sensor_lead_ms: 200,
            audio_queue_blocks: nonzero(256),
            fence_timeout_ms: 500,
            reference_frames: ReferenceFramesConfig::default(),
        }
    }
}

/// Ненулевое значение из литерала умолчаний (ноль здесь — ошибка программиста, а не данных).
const fn nonzero(value: usize) -> NonZeroUsize {
    match NonZeroUsize::new(value) {
        Some(value) => value,
        None => unreachable!(),
    }
}

/// Недопустимые параметры рекордера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SceneRecorderConfigError {
    #[error("{field} = 0: значение должно быть больше нуля")]
    ZeroValue { field: &'static str },
    #[error("gate_hold_limit_frames = {limit} больше числа ячеек ({cells}): придержанному кадру нужна ячейка")]
    HoldLimitExceedsCells { limit: usize, cells: usize },
    #[error("scene_limit_bytes = {scene} меньше segment_limit_bytes = {segment}: сегмент не поместится в сцену")]
    SegmentLargerThanScene { scene: u64, segment: u64 },
}

impl SceneRecorderConfig {
    /// Проверяет значения, без которых рекордер не работает (ноль в шаге ожидания — это опрос без сна).
    pub fn validate(&self) -> Result<(), SceneRecorderConfigError> {
        let must_be_positive = [
            ("wait_tick_ms", u64::from(self.wait_tick_ms)),
            ("first_frame_timeout_ms", u64::from(self.first_frame_timeout_ms)),
            ("frame_stall_timeout_ms", u64::from(self.frame_stall_timeout_ms)),
            ("stream_resume_timeout_ms", u64::from(self.stream_resume_timeout_ms)),
            ("staging_wait_timeout_ms", u64::from(self.staging_wait_timeout_ms)),
            ("scene_limit_bytes", self.scene_limit_bytes),
            ("segment_limit_bytes", self.segment_limit_bytes),
            ("sensor_poll_ms", u64::from(self.sensor_poll_ms)),
            ("reference_frames.period_ms", u64::from(self.reference_frames.period_ms)),
            ("reference_frames.limit_bytes", self.reference_frames.limit_bytes),
        ];
        for (field, value) in must_be_positive {
            if value == 0 {
                return Err(SceneRecorderConfigError::ZeroValue { field });
            }
        }
        if self.gate_hold_limit_frames > self.staging_cells.get() {
            return Err(SceneRecorderConfigError::HoldLimitExceedsCells {
                limit: self.gate_hold_limit_frames,
                cells: self.staging_cells.get(),
            });
        }
        if self.segment_limit_bytes > self.scene_limit_bytes {
            return Err(SceneRecorderConfigError::SegmentLargerThanScene {
                scene: self.scene_limit_bytes,
                segment: self.segment_limit_bytes,
            });
        }
        Ok(())
    }

    /// План очереди для `RawFrameStream::attach_lossless_consumer`. Приложение зовёт его ДО
    /// `begin_stream`: пул камеры должен вырасти на буферы очереди.
    pub fn queue_plan(&self) -> LosslessQueuePlan {
        LosslessQueuePlan {
            queue_depth: self.queue_depth,
            held_by_consumer: LEASES_HELD_WHILE_STAGING,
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

    pub fn stream_resume_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.stream_resume_timeout_ms))
    }

    pub(crate) fn staging_wait_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.staging_wait_timeout_ms))
    }

    pub(crate) fn sensor_poll_period(&self) -> Duration {
        Duration::from_millis(u64::from(self.sensor_poll_ms))
    }

    pub(crate) fn sensor_lead(&self) -> Duration {
        Duration::from_millis(u64::from(self.sensor_lead_ms))
    }

    pub(crate) fn warm_up(&self) -> Duration {
        Duration::from_millis(u64::from(self.warm_up_ms))
    }

    pub(crate) fn min_useful(&self) -> Duration {
        Duration::from_millis(u64::from(self.min_useful_ms))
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
        let config: SceneRecorderConfig = serde_json::from_str("{}").expect("пустой JSON — умолчания");
        assert_eq!(config, SceneRecorderConfig::default());
        assert_eq!(config.queue_depth.get(), 8);
        assert_eq!(config.staging_cells.get(), 6);
        assert_eq!(config.scene_limit_bytes, 18_000_000_000);
        assert_eq!(config.warm_up_ms, 3_000);
        config.validate().expect("умолчания допустимы");
    }

    #[test]
    fn partial_json_overrides_only_named_fields() {
        let config: SceneRecorderConfig =
            serde_json::from_str(r#"{"queue_depth": 12, "warm_up_ms": 500}"#).expect("частичный JSON");
        assert_eq!(config.queue_depth.get(), 12);
        assert_eq!(config.warm_up_ms, 500);
        assert_eq!(config.wait_tick_ms, SceneRecorderConfig::default().wait_tick_ms);
    }

    #[test]
    fn unknown_key_and_zero_sized_queue_are_errors() {
        assert!(serde_json::from_str::<SceneRecorderConfig>(r#"{"queue_dept": 12}"#).is_err());
        assert!(serde_json::from_str::<SceneRecorderConfig>(r#"{"queue_depth": 0}"#).is_err());
        assert!(serde_json::from_str::<SceneRecorderConfig>(r#"{"staging_cells": 0}"#).is_err());
    }

    #[test]
    fn validation_names_the_broken_field() {
        let zero_tick = SceneRecorderConfig {
            wait_tick_ms: 0,
            ..SceneRecorderConfig::default()
        };
        assert_eq!(
            zero_tick.validate(),
            Err(SceneRecorderConfigError::ZeroValue { field: "wait_tick_ms" })
        );
        let no_resume_wait = SceneRecorderConfig {
            stream_resume_timeout_ms: 0,
            ..SceneRecorderConfig::default()
        };
        assert_eq!(
            no_resume_wait.validate(),
            Err(SceneRecorderConfigError::ZeroValue {
                field: "stream_resume_timeout_ms"
            }),
            "ноль вернул бы прежний дефект: переворот кончал бы сцену"
        );
        let hold_too_large = SceneRecorderConfig {
            gate_hold_limit_frames: 7,
            ..SceneRecorderConfig::default()
        };
        assert_eq!(
            hold_too_large.validate(),
            Err(SceneRecorderConfigError::HoldLimitExceedsCells { limit: 7, cells: 6 })
        );
        let segment_too_large = SceneRecorderConfig {
            segment_limit_bytes: 20_000_000_000,
            ..SceneRecorderConfig::default()
        };
        assert!(matches!(
            segment_too_large.validate(),
            Err(SceneRecorderConfigError::SegmentLargerThanScene { .. })
        ));
    }

    #[test]
    fn queue_plan_holds_one_lease_for_the_copy() {
        let plan = SceneRecorderConfig::default().queue_plan();
        assert_eq!(plan.queue_depth.get(), 8);
        assert_eq!(plan.held_by_consumer, 1);
    }
}
