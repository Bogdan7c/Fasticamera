//! Записи оси времени «до кодера»: кадр камеры, шаг видео и время видеокарты шага.

use serde::{Deserialize, Serialize};

use super::label::StaticLabel;

/// Замкнулась ли пара «кадр + метаданные» (`camera_frame.meta`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetaState {
    /// Метаданные кадра пришли и сопоставлены.
    Paired,
    /// Кадр опубликован без метаданных.
    Missing,
}

/// Кадр камеры опубликован в хабе кадров (отдаёт `raw-frame-stream`, вне замка хаба).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CameraFrameRecord {
    /// Наш порядковый номер принятого кадра.
    pub seq: u64,
    /// Время сенсора, нс (BOOTTIME).
    pub sensor_ns: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iso: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_duration_ns: Option<u64>,
    /// Пришли ли метаданные.
    pub meta: MetaState,
    /// Почему метаданных нет (метка продюсера).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_reason: Option<StaticLabel>,
}

/// Чем кончился шаг видео.
///
/// Бриф оставляет список открытым («…»); здесь три исхода, названные брифом. Новый исход — через главного агента.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoStepOutcome {
    /// Шаг отправлен на видеокарту.
    Submitted,
    /// Отправка шага не удалась.
    SubmitFailed,
    /// Запись команд ISP в шаге не удалась.
    IspRecordFailed,
}

/// Шаг видео обработан (или не отправлен) — отдаёт `render-loop`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct VideoStepRecord {
    pub seq: u64,
    pub sensor_ns: i64,
    /// Слот кольца шагов.
    pub slot: u32,
    /// Маршрут шага (метка продюсера, например `direct`).
    pub route: StaticLabel,
    /// Ожидание на потоке отрисовки, нс.
    pub wait_ns: u64,
    /// Время процессора на шаг, нс.
    pub cpu_ns: u64,
    pub outcome: VideoStepOutcome,
}

/// Время видеокарты шага пришло (на 1–3 кадра позже самого шага).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct VideoStepGpuRecord {
    pub seq: u64,
    pub sensor_ns: i64,
    pub slot: u32,
    pub gpu_total_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denoise_align_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isp_warp_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder_compose_ns: Option<u64>,
}
