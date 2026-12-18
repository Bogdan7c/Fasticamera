//! Что сцена говорит о себе после закрытия: читатель формата → факты строки результата (sim-04).
//!
//! Все числа здесь берутся из ОТКРЫТОГО [`SceneReader`] (манифест и индексы кадров), а не пересчитываются сценарием по
//! догадке. Один проход по ленте каждого потока даёт всё сразу: кадры, потери по причинам, кадры без полного ответа
//! камеры, паузы и полезную длину.
//!
//! Граница модуля: [`read_scene`] открывает каталог и отвечает «закрыта и прочитана» либо «не закрыта» с причиной.
//! Сцена, которую нельзя открыть, идёт, оборвана или закрыта, но не читается, закрытой НЕ считается: сценарий не
//! объявит её записанной, а скрипт уборки её не тронет.

use std::path::Path;

use raw_series::scene::{
    GapKind, SceneCompletion, SceneEnding, SceneItem, SceneMemory, SceneReadError, SceneReader, SceneStream,
    SceneWarmUp, SensorKind, WarmUpRecord,
};
use serde::Serialize;

/// Как сцена кончилась, в словах строки результата.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndingKind {
    /// Остановка: человек или сценарий нажал стоп.
    Stopped,
    /// Предел объёма сцены (нормальный конец).
    SizeLimit,
    /// Кончилось место на накопителе.
    OutOfSpace,
    /// Рекордер потерял кадр (первая потеря кончает сцену).
    RecorderLost,
    /// Накопитель отказал при записи.
    WriteFailed,
    /// Камера перестала отдавать кадры и не вернулась.
    CameraInterrupted,
    /// Приложение ушло в фон.
    AppBackgrounded,
}

impl EndingKind {
    /// Конец «по плану»: остановка или предел объёма. Всё остальное — сцену кончило что-то, чего сценарий не просил.
    pub const fn is_planned(self) -> bool {
        match self {
            Self::Stopped | Self::SizeLimit => true,
            Self::OutOfSpace
            | Self::RecorderLost
            | Self::WriteFailed
            | Self::CameraInterrupted
            | Self::AppBackgrounded => false,
        }
    }
}

/// Исход сцены: вид и подробность (для потери, ошибки накопителя и прерывания камеры).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EndingFacts {
    pub kind: EndingKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl EndingFacts {
    /// Перевод причины рекордера. `match` без `_`: новая причина формата не пройдёт мимо строки результата.
    pub fn of(ending: &SceneEnding) -> Self {
        let (kind, detail) = match ending {
            SceneEnding::Stopped => (EndingKind::Stopped, None),
            SceneEnding::SizeLimit => (EndingKind::SizeLimit, None),
            SceneEnding::OutOfSpace => (EndingKind::OutOfSpace, None),
            SceneEnding::RecorderLost {
                stream,
                sequence,
                reason,
                ..
            } => (
                EndingKind::RecorderLost,
                Some(format!("поток {stream}, кадр {sequence:?}, причина {reason:?}")),
            ),
            SceneEnding::WriteFailed { message } => (EndingKind::WriteFailed, Some(message.clone())),
            SceneEnding::CameraInterrupted { cause } => (EndingKind::CameraInterrupted, Some(format!("{cause:?}"))),
            SceneEnding::AppBackgrounded => (EndingKind::AppBackgrounded, None),
        };
        Self { kind, detail }
    }
}

/// Один поток кадров сцены.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StreamFacts {
    /// Записано кадров потока (все сегменты, с разгоном).
    pub frames: u64,
    /// Сегментов в потоке: больше одного — были пауза, смена объектива или разрез по размеру файла.
    pub segments: u64,
    /// Кадров после разгона.
    pub useful_frames: u64,
    /// Полезная длина по меткам сенсора, мс: сумма промежутков между соседними кадрами после разгона без пауз.
    /// `None` — полезной части нет (разгон не кончился) или в ней меньше двух кадров.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub useful_ms: Option<f64>,
}

/// Кадр, на котором кончился разгон.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WarmUpEndFrame {
    pub stream: SceneStream,
    /// Номер кадра камеры: им кадр назван в журнале.
    pub sequence: u64,
    /// Номер кадра в потоке сцены; `None` — кадра с такой меткой в ленте нет (повреждённая сцена).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<u64>,
}

/// Разгон сцены (FR85).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct WarmUpFacts {
    /// Задуманная длительность разгона, мс.
    pub planned_ms: f64,
    /// Разгон кончился до конца сцены (в сцене есть полезная часть).
    pub reached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_frame: Option<WarmUpEndFrame>,
}

/// Владелец памяти, сброшенной перед первым кадром сцены.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResetOwner {
    pub owner: String,
    pub stream: SceneStream,
    pub sequence: u64,
}

/// Опись памяти алгоритмов на старте (E99, FR86).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemoryFacts {
    /// Опись записана (у закрытой сцены обязана быть).
    pub recorded: bool,
    pub reset: Vec<ResetOwner>,
    /// Владельцы, чью память не сбрасывали (вход, а не память алгоритма).
    pub kept: Vec<String>,
    /// Белое сохранено: вход, который сцена не сбрасывает.
    pub white_kept: bool,
}

/// Потери и неполные кадры по всей сцене.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SceneLosses {
    /// Кадры, которые потеряла камера (их не видел и телефон).
    pub camera_lost_frames: u64,
    /// Кадры, которые телефон обработал, а в записи их нет (посреди потока): в целой сцене не бывает.
    pub recorder_lost_frames: u64,
    /// Кадры, брошенные рекордером при смене потока (часть смены, не потеря посреди потока).
    pub discarded_on_stream_change: u64,
    /// Кадры без полного ответа камеры.
    pub frames_without_full_result: u64,
    /// Сколько раз запись ставили на паузу (по основному потоку: пауза общая у обоих).
    pub pauses: u64,
    /// Сколько раз поток сменился (объектив, переворот).
    pub stream_changes: u64,
}

/// Датчик сцены: сколько показаний записано и потеряно.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SensorFacts {
    pub file: String,
    pub kind: SensorKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub samples: u64,
    pub lost_samples: u64,
    pub loss_events: u64,
    /// Самая длинная пауза между показаниями, мс.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub largest_gap_ms: Option<f64>,
    /// Частота по меткам показаний, Гц; `None` — показаний меньше двух.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_hz: Option<f64>,
    /// Частота, которую у платформы просили, Гц.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_rate_hz: Option<f32>,
}

/// Всё, что закрытая сцена рассказала читателю.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneFindings {
    pub ending: EndingFacts,
    pub main: StreamFacts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secondary: Option<StreamFacts>,
    pub warm_up: WarmUpFacts,
    pub memory: MemoryFacts,
    pub losses: SceneLosses,
    /// Сколько раз приёмник кадров камеры упёрся в предел пула за сцену (итог манифеста): кадры не потеряны, а
    /// задержаны; ноль — тоже результат.
    pub reader_pool_exhaustions: u64,
    pub sensors: Vec<SensorFacts>,
    /// Предупреждения читателя формата (оборванный хвост, пропавший файл датчика): у целой сцены их нет.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reader_warnings: Vec<String>,
}

/// Итог открытия каталога сцены.
#[derive(Debug, Clone, PartialEq)]
pub enum SceneRead {
    /// Сцена закрыта (манифест с причиной конца) и прочитана.
    Closed(Box<SceneFindings>),
    /// Сцена закрытой не считается; причина — для строки результата.
    NotClosed { reason: String },
}

/// Открывает каталог сцены и читает факты. Закрытой считается только сцена, у которой манифест называет причину
/// конца И которую удалось прочитать целиком.
pub fn read_scene(directory: &Path) -> SceneRead {
    let reader = match SceneReader::open(directory) {
        Ok(reader) => reader,
        Err(error) => {
            return SceneRead::NotClosed {
                reason: format!("каталог не читается как сцена: {error}"),
            };
        }
    };
    let ending = match reader.completion() {
        SceneCompletion::Ended { ending } => EndingFacts::of(ending),
        SceneCompletion::AbandonedWithoutOutcome => {
            return SceneRead::NotClosed {
                reason: "сцена не закрыта: манифест без итога (идёт или оборвана)".to_owned(),
            };
        }
        SceneCompletion::SeriesEnded(_) => {
            return SceneRead::NotClosed {
                reason: "это серия формата версии 1, а не сцена".to_owned(),
            };
        }
    };
    match collect(&reader, ending) {
        Ok(findings) => SceneRead::Closed(Box::new(findings)),
        Err(error) => SceneRead::NotClosed {
            reason: format!("сцена закрыта, но не читается целиком: {error}"),
        },
    }
}

/// Накопитель одного прохода по ленте потока.
#[derive(Debug, Default)]
struct StreamPass {
    frames: u64,
    useful_frames: u64,
    useful_nanos: i64,
    /// Метка предыдущего полезного кадра; `None` — перед этим была пауза или это первый полезный кадр.
    previous_useful: Option<i64>,
    losses: SceneLosses,
    /// Индекс кадра, на котором кончился разгон (если он в этом потоке).
    warm_up_end_index: Option<u64>,
}

/// Почему закрытую сцену не удалось прочитать целиком.
#[derive(Debug, thiserror::Error)]
enum CollectError {
    #[error("{0}")]
    Read(#[from] SceneReadError),
    /// У закрытой сцены основной поток есть всегда; его отсутствие — повреждённый манифест, а не «нет кадров».
    #[error("в закрытой сцене нет основного потока кадров")]
    NoMainStream,
    /// У закрытой сцены итог манифеста с счётчиками есть всегда; без него читать нечего, и нуль выдумывать нельзя.
    #[error("в закрытой сцене нет счётчиков итога")]
    NoClosingCounters,
}

fn collect(reader: &SceneReader, ending: EndingFacts) -> Result<SceneFindings, CollectError> {
    let warm_up_end = reader.warm_up().end_frame();
    let useful_from = warm_up_end.map(|end| end.sensor_timestamp.as_nanos());
    let mut losses = SceneLosses::default();
    // Паузу записи видят оба потока, а пауза одна: считаем по основному потоку, иначе счёт удвоится.
    let mut pauses = 0;
    let mut main = None;
    let mut secondary = None;
    for stream in reader.streams() {
        let pass = pass_over(
            reader,
            stream,
            useful_from,
            warm_up_end.map(|end| (end.stream, end.sequence.0)),
        )?;
        if stream == SceneStream::Main {
            pauses = pass.losses.pauses;
        }
        losses = add_losses(losses, pass.losses);
        let facts = StreamFacts {
            frames: pass.frames,
            segments: u64::try_from(reader.segments(stream)?.len()).unwrap_or(u64::MAX),
            useful_frames: pass.useful_frames,
            useful_ms: (pass.useful_frames >= 2).then(|| round_ms(pass.useful_nanos)),
        };
        match stream {
            SceneStream::Main => main = Some((facts, pass.warm_up_end_index)),
            SceneStream::Secondary => secondary = Some(facts),
        }
    }
    let (main_facts, warm_up_end_index) = main.ok_or(CollectError::NoMainStream)?;
    let counters = reader.counters().recorded().ok_or(CollectError::NoClosingCounters)?;
    Ok(SceneFindings {
        ending,
        main: main_facts,
        secondary,
        warm_up: warm_up_facts(reader.warm_up(), warm_up_end.map(|end| (end, warm_up_end_index))),
        memory: memory_facts(reader.memory()),
        losses: SceneLosses { pauses, ..losses },
        reader_pool_exhaustions: counters.reader_pool_exhaustions,
        sensors: sensor_facts(reader),
        reader_warnings: reader.warnings().iter().map(|warning| format!("{warning:?}")).collect(),
    })
}

/// Один проход по ленте потока: кадры, потери, паузы, полезная длина.
fn pass_over(
    reader: &SceneReader,
    stream: SceneStream,
    useful_from: Option<i64>,
    warm_up_end: Option<(SceneStream, u64)>,
) -> Result<StreamPass, SceneReadError> {
    let mut pass = StreamPass::default();
    for item in reader.stream_timeline(stream)? {
        match item? {
            SceneItem::StreamBegan(beginning) => {
                if beginning.change.is_some() {
                    pass.losses.stream_changes += 1;
                }
                if let Some(not_recorded) = beginning.frames_not_recorded_before {
                    pass.losses.discarded_on_stream_change += not_recorded.count.get();
                }
            }
            SceneItem::Gap(gap) => match gap.kind {
                GapKind::CameraLost { frames } => pass.losses.camera_lost_frames += frames,
                GapKind::RecorderLost { frames, .. } => pass.losses.recorder_lost_frames += frames,
                GapKind::Paused { .. } => {
                    pass.losses.pauses += 1;
                    // Пауза — не время записи: промежуток через неё в полезную длину не входит.
                    pass.previous_useful = None;
                }
            },
            SceneItem::Frame(frame) => {
                pass.frames += 1;
                if frame.raw_result.is_none() {
                    pass.losses.frames_without_full_result += 1;
                }
                let timestamp = frame.passport.sensor_timestamp.as_nanos();
                if warm_up_end == Some((stream, frame.passport.sequence.0)) {
                    pass.warm_up_end_index = Some(frame.index.0);
                }
                note_useful(&mut pass, useful_from, timestamp);
            }
        }
    }
    Ok(pass)
}

/// Кадр с меткой `timestamp` полезен, если он не раньше кадра конца разгона (шкала времени общая у двух камер).
fn note_useful(pass: &mut StreamPass, useful_from: Option<i64>, timestamp: i64) {
    if !useful_from.is_some_and(|from| timestamp >= from) {
        return;
    }
    pass.useful_frames += 1;
    if let Some(previous) = pass.previous_useful {
        pass.useful_nanos += timestamp.saturating_sub(previous).max(0);
    }
    pass.previous_useful = Some(timestamp);
}

fn add_losses(left: SceneLosses, right: SceneLosses) -> SceneLosses {
    SceneLosses {
        camera_lost_frames: left.camera_lost_frames + right.camera_lost_frames,
        recorder_lost_frames: left.recorder_lost_frames + right.recorder_lost_frames,
        discarded_on_stream_change: left.discarded_on_stream_change + right.discarded_on_stream_change,
        frames_without_full_result: left.frames_without_full_result + right.frames_without_full_result,
        pauses: left.pauses + right.pauses,
        stream_changes: left.stream_changes + right.stream_changes,
    }
}

fn warm_up_facts(warm_up: &SceneWarmUp, end: Option<(raw_series::scene::SceneFrameRef, Option<u64>)>) -> WarmUpFacts {
    let planned_nanos = match warm_up {
        SceneWarmUp::Recorded(WarmUpRecord { duration_nanos, .. }) | SceneWarmUp::EndUnknown { duration_nanos } => {
            *duration_nanos
        }
        SceneWarmUp::NotRecorded => 0,
    };
    WarmUpFacts {
        planned_ms: planned_nanos as f64 / 1_000_000.0,
        reached: end.is_some(),
        end_frame: end.map(|(reference, index)| WarmUpEndFrame {
            stream: reference.stream,
            sequence: reference.sequence.0,
            index,
        }),
    }
}

fn memory_facts(memory: &SceneMemory) -> MemoryFacts {
    match memory {
        SceneMemory::NotRecorded => MemoryFacts {
            recorded: false,
            reset: Vec::new(),
            kept: Vec::new(),
            white_kept: false,
        },
        SceneMemory::Recorded { reset, kept } => MemoryFacts {
            recorded: true,
            reset: reset
                .iter()
                .map(|row| ResetOwner {
                    owner: row.owner.to_string(),
                    stream: row.frame.stream,
                    sequence: row.frame.sequence.0,
                })
                .collect(),
            kept: kept.iter().map(|row| row.owner.to_string()).collect(),
            white_kept: kept.iter().any(|row| row.owner.as_str() == "white"),
        },
    }
}

fn sensor_facts(reader: &SceneReader) -> Vec<SensorFacts> {
    reader
        .sensors()
        .into_iter()
        .map(|(_, sensor)| {
            let summary = sensor.summary.unwrap_or_default();
            let span_nanos = match (summary.first, summary.last) {
                (Some(first), Some(last)) => Some(i128::from(last.as_nanos()) - i128::from(first.as_nanos())),
                _ => None,
            };
            SensorFacts {
                file: sensor.file.clone(),
                kind: sensor.kind,
                name: sensor.description.as_ref().map(|description| description.name.clone()),
                samples: summary.samples,
                lost_samples: summary.lost_samples,
                loss_events: summary.loss_events,
                largest_gap_ms: summary.largest_gap_nanos.map(round_ms_u64),
                rate_hz: rate_hz(summary.samples, span_nanos),
                requested_rate_hz: sensor
                    .description
                    .as_ref()
                    .and_then(|description| description.requested_rate_hz),
            }
        })
        .collect()
}

/// Частота: `(n - 1)` промежутков на размах меток. Меньше двух показаний или нулевой размах — частоты нет.
fn rate_hz(samples: u64, span_nanos: Option<i128>) -> Option<f64> {
    let span_nanos = span_nanos.filter(|span| *span > 0)?;
    (samples >= 2).then(|| round2((samples - 1) as f64 / (span_nanos as f64 / 1_000_000_000.0)))
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn round_ms(nanos: i64) -> f64 {
    round2(nanos as f64 / 1_000_000.0)
}

fn round_ms_u64(nanos: u64) -> f64 {
    round2(nanos as f64 / 1_000_000.0)
}

#[cfg(test)]
#[path = "raw_scene_findings_tests.rs"]
mod tests;
