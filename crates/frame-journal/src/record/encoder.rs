//! Записи «после шага»: подача в кодер и пакет в файле. Это явная связка «время сенсора ↔ время в файле» (E2).

use serde::Serialize;

use super::label::StaticLabel;

/// Что именно подано в кодер.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderSubmitKind {
    /// Живой кадр камеры.
    Live,
    /// Дубль кадра фронталки.
    FrontDuplicate,
    /// Заполнитель, когда экран прячет кадр.
    HiddenFiller,
    /// Удержанный кадр перехода.
    HeldTransition,
}

/// Принят ли кадр кодером.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderSubmitOutcome {
    Queued,
    Dropped,
}

/// Одна запись на каждую подачу в кодер (отдаёт `render-loop`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct EncoderSubmitRecord {
    /// Номер кадра, если подача связана с кадром камеры (у заполнителя его нет).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    pub sensor_ns: i64,
    /// Метка кадра, поданная кодеру, нс.
    pub pts_ns: i64,
    pub kind: EncoderSubmitKind,
    pub outcome: EncoderSubmitOutcome,
    /// Причина потери (метка продюсера); только при `Dropped`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drop_reason: Option<StaticLabel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder_present_id: Option<u64>,
}

/// Путь записи файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MuxerBackend {
    SystemMp4,
    RustMov,
    RustMp4,
}

/// Дорожка файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MuxerTrack {
    Video,
    Audio,
}

/// Что стало с пакетом.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MuxerPacketOutcome {
    Written,
    DroppedNegativePts,
}

/// Пакет записан (или отброшен) в файл. Отдают Rust (`fasticamera-video-mux`) и Kotlin (`ProductVideoSession`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct MuxerPacketRecord {
    pub backend: MuxerBackend,
    pub track: MuxerTrack,
    /// Метка пакета на входе в мультиплексор, мкс.
    pub raw_pts_us: i64,
    /// Метка в файле, мкс; нет у отброшенного пакета.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_pts_us: Option<i64>,
    /// Размер пакета в файле, байт: по нему инструмент на ПК сверяет пакеты один к одному. Rust-муксер даёт
    /// размер сэмпла после перевода Annex-B в длины. Системный MP4 даёт размер, отданный `MediaMuxer`:
    /// он заменяет 4-байтовые стартовые коды длинами того же размера, поэтому с файлом совпадает, пока
    /// кодер даёт коды по 4 байта (так у `MediaCodec` на телефоне: на записях сессии 01 совпали все пакеты).
    pub size_bytes: u64,
    pub key_frame: bool,
    pub outcome: MuxerPacketOutcome,
    /// На сколько мкс метка сдвинута, чтобы время росло.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forced_step_us: Option<u64>,
}
