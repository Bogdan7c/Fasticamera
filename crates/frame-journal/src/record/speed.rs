//! Записи слоя «Скорость и кодер» (сессия 02, FR27): процессор шага по стадиям, показ кадра кодеру, пакет
//! кодера, запись пакета в файл и подсказка системе (ADPF).
//!
//! Все виды слоя: схема v1 (дополнение без смены версии), `Copy`, без `String`/`Vec`. Вид записи — внутренний
//! тег `k`; ключи связи с основой описаны у каждой записи. Записи основы (`video_step`, `encoder_submit`,
//! `muxer_packet`, …) этот слой НЕ меняет (E20): он только добавляет свои строки рядом.

use serde::Serialize;

use super::encoder::{EncoderSubmitKind, MuxerBackend, MuxerTrack};

/// Процессор шага видео по стадиям (отдаёт `render-loop` в тот же момент, что и `video_step`).
///
/// Сумма длительностей стадий не больше `video_step.cpu_ns`: остаток — неразмеченная склейка шага. Ключ связи
/// с `video_step` и `video_step_gpu` — (`seq`, `sensor_ns`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VideoStepCpuRecord {
    pub seq: u64,
    pub sensor_ns: i64,
    /// Слот кольца шагов.
    pub slot: u32,
    /// Сбор прошлого слота в начале шага, нс.
    pub collect_ns: u64,
    /// Подготовка кадра (импорт, параметры, геометрия, переход), нс.
    pub prepare_ns: u64,
    /// Запись команд (шумодав, ISP/хвост, вторая камера), нс.
    pub record_ns: u64,
    /// Работа с картинками кодера (до ISP, выбор маршрута записи, завершение записи в кодер): сумма кусков, нс.
    pub encoder_ns: u64,
    /// `vkQueueSubmit` шага, нс.
    pub submit_ns: u64,
    /// Учёт после отправки и постановка показов кодеру, нс.
    pub finish_ns: u64,
    /// Кадров камеры ждало в очереди видео на входе в пробуждение потока отрисовки, в котором шёл этот шаг.
    /// Внутри одного пробуждения может пройти несколько шагов: у них одно и то же число. Точнее не прочитать без
    /// разрушающего чтения очереди (оно съело бы счётчики вытеснения), поэтому поле честно называет момент замера.
    pub queued_frames: u32,
    /// Картинок кодера отдано на показ и ждёт готовности GPU (`DeferredPresents`).
    pub encoder_images_in_flight: u32,
    /// Удержанные резервы картинок кодера.
    pub encoder_images_held: u32,
}

/// Чем кончился показ кадра кодеру.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderPresentOutcome {
    /// `queue_present` в поверхность кодера принят.
    Presented,
    /// Показ кодеру не удался.
    Failed,
}

/// Кадр РЕАЛЬНО отдан кодеру: `queue_present` в поверхность кодера после готовности GPU (отдаёт `render-loop`).
///
/// Ключ к `encoder_submit` — `pts_ns` (и `present_id`, если он известен).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct EncoderPresentRecord {
    /// Номер кадра камеры; у заполнителя его нет.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    pub sensor_ns: i64,
    /// Метка кадра, поданная кодеру, нс.
    pub pts_ns: i64,
    pub kind: EncoderSubmitKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub present_id: Option<u64>,
    pub outcome: EncoderPresentOutcome,
    /// Длительность вызова показа, нс.
    pub present_call_ns: u64,
    /// Сколько показов кодеру ещё ждут после этого.
    pub in_flight_after: u32,
}

/// Кто пишет пакет в файл: слив кодера сам (`Inline`) или отдельный поток через очередь (`Decoupled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderWriteMode {
    /// Слив пишет пакет в файл прямо в своём потоке (системный MP4).
    Inline,
    /// Слив кладёт пакет в очередь, пишет отдельный поток Rust (`.mov`/`.mp4` нашим муксером).
    Decoupled,
}

/// Сколько слив занимался пакетом после того, как кодер его выдал.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct EncoderDrainTimings {
    /// От выдачи до освобождения, нс: в `Inline` включает запись в файл, в `Decoupled` — копию в очередь и ожидание
    /// места.
    pub busy_ns: u64,
    /// `releaseOutputBuffer`, нс.
    pub release_ns: u64,
}

/// Пакет выдан кодером (отдаёт поток слива Kotlin ПОСЛЕ `releaseOutputBuffer`; только видео).
///
/// Ключ к `encoder_present` — `raw_pts_us × 1000 ≈ pts_ns`; к `muxer_write` и `muxer_packet` — (дорожка видео,
/// `raw_pts_us`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct EncoderOutputRecord {
    pub backend: MuxerBackend,
    pub write_mode: EncoderWriteMode,
    /// Метка пакета на выходе кодера, мкс.
    pub raw_pts_us: i64,
    /// Момент выдачи пакета кодером (BOOTTIME), нс.
    pub dequeued_ns: i64,
    /// Сколько слив ждал этот пакет от освобождения прошлого, нс; у первого пакета нет.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dequeue_wait_ns: Option<u64>,
    /// Времена слива вокруг пакета; в строке журнала — поля `busy_ns` и `release_ns`. `None` — слива нет (кодер ПК —
    /// отдельный процесс, освобождать нечего), и этих полей в строке нет. Оба времени лежат под одним `Option`: порознь
    /// они не бывают, а запись должна помещаться в слот основной очереди.
    #[serde(flatten)]
    pub drain: Option<EncoderDrainTimings>,
    /// Ожидание места в очереди записи, нс; только `Decoupled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_wait_ns: Option<u64>,
    /// Пакетов в очереди записи сразу после постановки этого; только `Decoupled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_depth: Option<u32>,
}

/// Пакет записан в файл (отдаёт тот, кто пишет: Kotlin `ProductVideoSession` или Rust `fasticamera-video-mux`).
///
/// Видео И звук: звук держит тот же замок муксера. Ключ к `muxer_packet` — (`track`, `raw_pts_us`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MuxerWriteRecord {
    pub backend: MuxerBackend,
    pub track: MuxerTrack,
    pub raw_pts_us: i64,
    /// Ожидание замка муксера, нс; только системный MP4.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_wait_ns: Option<u64>,
    /// Начало записи сэмпла (BOOTTIME), нс.
    pub write_start_ns: i64,
    /// Длительность записи сэмпла, нс.
    pub write_ns: u64,
    /// Пакет ждал старта муксера в буфере и записан при старте.
    pub buffered_before_start: bool,
}

/// Чем кончилась отправка отчёта о шаге системе.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HintReportOutcome {
    Sent,
    Failed,
}

/// Что стало с целевой длительностью шага при отправке.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HintTargetUpdate {
    /// Цель не менялась: не отправлялась.
    Unchanged,
    /// Новая цель отправлена.
    Sent,
    /// Отправить новую цель не удалось.
    Failed,
}

/// Что реально отправлено системе подсказкой (ADPF) за шаг; пишется только когда подсказка включена.
///
/// Ключ связи — (`seq`, `sensor_ns`) шага.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PerformanceHintRecord {
    pub seq: u64,
    pub sensor_ns: i64,
    /// Целевая длительность шага, нс.
    pub target_ns: u64,
    /// Фактическая длительность, отправленная системе (процессор + видеокарта), нс.
    pub actual_ns: u64,
    pub cpu_ns: u64,
    pub gpu_ns: u64,
    pub report: HintReportOutcome,
    pub target_update: HintTargetUpdate,
}

/// Запись слоя «Скорость и кодер». Вид — внутренний тег `k`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum SpeedEncoderRecord {
    VideoStepCpu(VideoStepCpuRecord),
    EncoderPresent(EncoderPresentRecord),
    EncoderOutput(EncoderOutputRecord),
    MuxerWrite(MuxerWriteRecord),
    PerformanceHint(PerformanceHintRecord),
}

impl SpeedEncoderRecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::VideoStepCpu(_) => "video_step_cpu",
            Self::EncoderPresent(_) => "encoder_present",
            Self::EncoderOutput(_) => "encoder_output",
            Self::MuxerWrite(_) => "muxer_write",
            Self::PerformanceHint(_) => "performance_hint",
        }
    }

    /// Ключ кадра записи, если он у неё есть (для учёта потерь, E139).
    pub(crate) fn frame_key(&self) -> Option<super::FrameKey> {
        match self {
            Self::VideoStepCpu(step) => Some(super::FrameKey {
                seq: step.seq,
                sensor_ns: step.sensor_ns,
            }),
            Self::EncoderPresent(present) => present.seq.map(|seq| super::FrameKey {
                seq,
                sensor_ns: present.sensor_ns,
            }),
            Self::PerformanceHint(hint) => Some(super::FrameKey {
                seq: hint.seq,
                sensor_ns: hint.sensor_ns,
            }),
            Self::EncoderOutput(_) | Self::MuxerWrite(_) => None,
        }
    }
}
