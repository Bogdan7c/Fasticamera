//! Дорожка датчика на стороне записи: читает источник и дописывает показания и потери в сцену.
//!
//! Принадлежит стадии B (единственному владельцу писателя), поэтому порядок «посмотреть пачку → записать →
//! подтвердить» строгий: курсор читателя встаёт за пачкой только после того, как писатель её принял.
//!
//! # Потери
//! Кольцо датчика конечное. Если оно обогнало читателя, пачка приходит с отчётом о потере. В сцену это
//! записывается строкой потери, где `after` — последнее показание, которое действительно ЗАПИСАНО этой дорожкой
//! (формат требует именно его, а не «последнее прочитанное»).
//!
//! # Плохие показания
//! Писатель отвергает пачку целиком из-за одного плохого показания (метка не по порядку, не то число значений).
//! Хорошие показания из-за этого терять нельзя: пачка тогда дописывается по одному, плохие считаются и
//! попадают в лог. Ошибки накопителя — другое дело: они кончают сцену.

use raw_series::DurableWrite;
use raw_series::scene::{SceneWriteError, SensorKind, SensorLoss, SensorSample, SensorStreamId};
use shell_contract::clock::BoottimeNanos;

use crate::run_report::{SensorCount, SensorOutcome, SensorReading};
use crate::sensor_feed::{SensorBatchSource, SensorFeed, SensorPoll};

/// Что дорожка рассказывает о проделанной работе.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PumpReport {
    /// Показания, отвергнутые писателем или не переведённые в формат сцены.
    pub(crate) rejected_samples: u64,
}

enum Reading {
    /// Читатель ещё не открыт: ждём метку первого кадра сцены.
    NotStarted(Option<SensorFeedOpen>),
    Reading(Box<dyn SensorBatchSource>),
}

type SensorFeedOpen = Box<dyn FnOnce(BoottimeNanos) -> Box<dyn SensorBatchSource> + Send>;

/// Что дорожка записала в сцену и что отвергла: счёт за сцену по её собственным вызовам писателя.
#[derive(Debug, Default)]
struct LaneTally {
    /// Последнее показание, записанное этой дорожкой.
    last_recorded: Option<BoottimeNanos>,
    samples_recorded: u64,
    samples_lost: u64,
    loss_events: u64,
    samples_rejected: u64,
}

pub(crate) struct SensorLane {
    id: SensorStreamId,
    label: String,
    kind: SensorKind,
    reading: Reading,
    tally: LaneTally,
}

impl SensorLane {
    /// Дорожка для датчика, уже открытого в писателе под номером `id`.
    pub(crate) fn new(id: SensorStreamId, feed: SensorFeed) -> Self {
        Self {
            id,
            label: feed.descriptor.name.clone(),
            kind: feed.descriptor.kind,
            reading: Reading::NotStarted(Some(feed.open)),
            tally: LaneTally::default(),
        }
    }

    /// Открывает читателя с метки `from` (первое показание не раньше неё). Повторный вызов — no-op.
    pub(crate) fn start_reading(&mut self, from: BoottimeNanos) {
        if let Reading::NotStarted(open) = &mut self.reading
            && let Some(open) = open.take()
        {
            self.reading = Reading::Reading(open(from));
        }
    }

    /// Дописывает в сцену всё, что пришло с прошлого раза. `Err` — отказ накопителя (писатель отравлен).
    pub(crate) fn pump<Sink: DurableWrite>(
        &mut self,
        writer: &mut raw_series::scene::SceneWriter<Sink>,
    ) -> Result<PumpReport, SceneWriteError> {
        let Reading::Reading(source) = &mut self.reading else {
            return Ok(PumpReport::default());
        };
        let poll = source.poll();
        let mut report = PumpReport {
            rejected_samples: poll.unconvertible,
        };
        write_poll(writer, self.id, &self.label, &mut self.tally, poll, &mut report)?;
        self.tally.samples_rejected += report.rejected_samples;
        source.commit();
        Ok(report)
    }

    /// Что дорожка сделала за сцену. Датчик, чьё чтение не начиналось (сцена кончилась раньше первого кадра), —
    /// «не читали», а не нули. Зовётся до уничтожения дорожки: подписка отдаёт свой счёт, пока жива.
    pub(crate) fn outcome(&self) -> SensorOutcome {
        let reading = match &self.reading {
            Reading::NotStarted(_) => SensorReading::NotRead,
            Reading::Reading(source) => SensorReading::Read(SensorCount {
                samples_recorded: self.tally.samples_recorded,
                samples_lost: self.tally.samples_lost,
                loss_events: self.tally.loss_events,
                samples_rejected: self.tally.samples_rejected,
                subscription_rejects: source.subscription_rejects(),
            }),
        };
        SensorOutcome {
            name: self.label.clone(),
            kind: self.kind,
            reading,
        }
    }
}

fn write_poll<Sink: DurableWrite>(
    writer: &mut raw_series::scene::SceneWriter<Sink>,
    id: SensorStreamId,
    label: &str,
    tally: &mut LaneTally,
    poll: SensorPoll,
    report: &mut PumpReport,
) -> Result<(), SceneWriteError> {
    if let Some(loss) = poll.loss {
        let line = SensorLoss {
            after: tally.last_recorded,
            before: loss.before,
            samples: Some(loss.lost_samples),
        };
        match writer.record_sensor_loss(id, line) {
            Ok(()) => {
                tally.samples_lost += loss.lost_samples;
                tally.loss_events += 1;
            }
            Err(error) if is_storage_failure(&error) => return Err(error),
            Err(error) => tracing::error!(sensor = label, %error, "рекордер сцены: потеря датчика не записана"),
        }
    }
    if poll.samples.is_empty() {
        return Ok(());
    }
    match writer.append_sensor(id, &poll.samples) {
        Ok(()) => {
            tally.last_recorded = poll.samples.last().map(|sample| sample.time).or(tally.last_recorded);
            tally.samples_recorded += poll.samples.len() as u64;
            Ok(())
        }
        Err(error) if is_storage_failure(&error) => Err(error),
        Err(error) => {
            tracing::error!(sensor = label, %error, "рекордер сцены: пачка датчика отвергнута, пишу по одному показанию");
            append_one_by_one(writer, id, label, tally, &poll.samples, report)
        }
    }
}

fn append_one_by_one<Sink: DurableWrite>(
    writer: &mut raw_series::scene::SceneWriter<Sink>,
    id: SensorStreamId,
    label: &str,
    tally: &mut LaneTally,
    samples: &[SensorSample],
    report: &mut PumpReport,
) -> Result<(), SceneWriteError> {
    for sample in samples {
        match writer.append_sensor(id, std::slice::from_ref(sample)) {
            Ok(()) => {
                tally.last_recorded = Some(sample.time);
                tally.samples_recorded += 1;
            }
            Err(error) if is_storage_failure(&error) => return Err(error),
            Err(error) => {
                report.rejected_samples += 1;
                tracing::warn!(sensor = label, time = ?sample.time, %error, "рекордер сцены: показание датчика отвергнуто");
            }
        }
    }
    Ok(())
}

/// Ошибка накопителя (писатель отравлен) в отличие от отказа принять неверный вызов.
pub(crate) fn is_storage_failure(error: &SceneWriteError) -> bool {
    matches!(
        error,
        SceneWriteError::OutOfSpace { .. }
            | SceneWriteError::Io { .. }
            | SceneWriteError::Serialize { .. }
            | SceneWriteError::SegmentAlignmentChanged { .. }
            | SceneWriteError::Poisoned
    )
}
