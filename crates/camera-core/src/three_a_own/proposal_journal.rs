//! Журнал вердиктов о предложениях рендера: `ae_proposal_review` слоя `exposure` («чёрный ящик»).
//!
//! Вердикт рождается в исполнителе, у ворот предложений и у счётчиков отсева, — туда и поставлена отдача (E21:
//! запись и счётчик берут один и тот же исход). Журнал только наблюдает (E10): ни одна ветка исполнителя не
//! зависит от того, включён ли слой; выключенный слой не собирает записей (`emit_exposure` ленивый).

use camera_contract::auto_exposure::{ExposureProduct, ExposureProposal};
use camera_contract::capture_result::SensorTimestamp;
use frame_journal::JournalSink;
use frame_journal::record::{AeProposalReviewRecord, ExposureRecord, ProposalVerdict};

/// Отдача вердиктов о предложениях в журнал.
#[derive(Debug, Default)]
pub(super) struct ProposalJournal {
    sink: JournalSink,
    /// Предложение (по кадру замера), о котором «ждём метку потока» уже записано. Ворота отвечают `Waiting` на
    /// каждое пробуждение, пока предложение придержано, а записать об ожидании нужно один раз.
    waiting_reported_for: Option<SensorTimestamp>,
}

impl ProposalJournal {
    /// Подключить приёмник журнала (по умолчанию он выключен).
    pub(super) fn attach(&mut self, sink: JournalSink) {
        self.sink = sink;
    }

    /// Вердикт о предложении `proposal`. `current_target` — цель, на которой стоял план ДО решения: от неё считается
    /// сдвиг (`None` — плана ещё нет, сдвиг не определён).
    pub(super) fn reviewed(
        &mut self,
        proposal: &ExposureProposal,
        verdict: ProposalVerdict,
        current_target: Option<ExposureProduct>,
    ) {
        // Решённое предложение больше не «ждёт»: следующее ожидание (новое предложение) запишется снова.
        if verdict != ProposalVerdict::WaitingForStreamStart {
            self.waiting_reported_for = None;
        }
        self.sink.emit_exposure(|| {
            Ok(ExposureRecord::AeProposalReview(AeProposalReviewRecord {
                measured_sensor_ns: proposal.measured_frame.as_nanos(),
                verdict,
                target_log2_s_iso: Some(proposal.target.seconds_iso().log2()),
                shift_ev: current_target.map(|current| proposal.target.ev_above(current) as f32),
            }))
        });
    }

    /// Предложение придержано: метки первого результата потока ещё нет. Пишется один раз на предложение.
    pub(super) fn waiting_for_stream_start(&mut self, proposal: &ExposureProposal) {
        if self.waiting_reported_for == Some(proposal.measured_frame) {
            return;
        }
        self.waiting_reported_for = Some(proposal.measured_frame);
        self.reviewed(proposal, ProposalVerdict::WaitingForStreamStart, None);
    }
}
