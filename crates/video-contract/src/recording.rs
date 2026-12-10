//! Состояния жизненного цикла записи и телеметрия видеопотока.

use serde::{Deserialize, Serialize};

use crate::extensions::AudioLevelSnapshot;
use crate::storage::ContainerFormat;

/// Причина остановки или отказа записи видео (`VD2`, `VD15`, инвариант 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoStopReason {
    /// Нормальная остановка пользователем.
    UserStopped,
    /// Остановка для сохранения при переходе в фон или входящем звонке (`VD19`).
    LifecycleInterrupted,
    /// Защита от перегрева (`ThermalAborted Critical`, решение `VD2`): файл аккуратно финализирован.
    ThermalCriticalFinalized,
    /// Достигнут жёсткий порог свободного места (`≤ 1 ГиБ`, решение `A4`).
    StorageFullHardStop,
    /// Внешний накопитель USB OTG отключён до старта или оторвался во время записи (`VD15`).
    UsbOtgDisconnected,
    /// Ошибка медиакодека или муксера.
    EncoderOrMuxerError {
        /// Краткое техническое описание сбоя.
        detail: String,
    },
    /// Ошибка камеры или исчерпание лизингов.
    CameraStreamError {
        /// Краткое техническое описание сбоя.
        detail: String,
    },
}

/// Текущее состояние видеорекордера.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingState {
    /// Запись не ведётся — умолчание.
    #[default]
    Idle,
    /// Идёт активная запись.
    Recording,
    /// Запись поставлена на паузу (`Pause / Resume`, решение `VD19`).
    Paused,
    /// Идёт финализация контейнера (`moov`/закрытие файла).
    Stopping,
    /// Запись завершилась ошибкой или аварийным сохранением с явной причиной.
    Failed(VideoStopReason),
}

/// Живая телеметрия активной или только что завершённой записи.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoRecordingTelemetry {
    /// Длительность активного видео в микросекундах (без времени на паузе).
    pub recorded_duration_us: u64,
    /// Записано кадров в кодер.
    pub encoded_video_frames: u64,
    /// Потери со стороны камеры (`camera_lost`).
    pub camera_lost_frames: u64,
    /// Пропуски из-за занятости входной поверхности кодера (`encoder_busy`).
    pub encoder_busy_drops: u64,
    /// Дубли кадров фронтальной камеры: каждый кадр 30 к/с записан дважды в файл 50/60 к/с (D1).
    /// Старое имя поля (до D1) принимается при чтении сохранённой телеметрии.
    #[serde(alias = "front_upsampled_frames")]
    pub front_doubled_frames: u64,
    /// Счётчик CPU-копий видеокадра (инвариант 1: обязан быть `0`).
    pub cpu_video_frame_copies: u64,
    /// Итоговый формат контейнера записи.
    pub container: ContainerFormat,
    /// Снимок пиков/RMS звука для будущего VU-метра (`VA5`).
    pub audio_levels: AudioLevelSnapshot,
    /// Записанный объём файла на носитель в байтах.
    pub bytes_written: u64,
}

impl VideoRecordingTelemetry {
    /// Проверяет инвариант 1 (Zero-Copy): на всём пути видео не было ни одной копии на CPU.
    pub const fn is_zero_copy_clean(&self) -> bool {
        self.cpu_video_frame_copies == 0
    }
}
