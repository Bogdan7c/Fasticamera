//! Записи подач в кодер (`encoder_submit`): ОДНА запись на каждую подачу — живой кадр, дубль фронталки,
//! заполнитель или удержанный кадр перехода.
//!
//! # Что значат поля
//! * `pts_ns` — метка, поданная кодеру; `encoder_present_id` — номер показа в кодере (тот же, что видит приёмник
//!   кодера в `queue_present`), есть только у принятых подач;
//! * `sensor_ns` (+ `seq`) — кадр камеры, которому ПРИНАДЛЕЖИТ слот файла с этой меткой. Живой кадр и скрытый
//!   экраном кадр (вместо него идёт размытый заполнитель на ту же метку) называют себя сами; дубль фронталки
//!   повторяет последний записанный живой кадр, заполнитель перехода держит его же картинку — у них ключ берётся у
//!   правил кормления (`EncoderFeed::last_written_sensor_ts_ns`), а `seq` неизвестен и не пишется. Если и такого
//!   кадра нет (недостижимо: дубль и заполнитель переворота рождаются только после записанного живого кадра),
//!   вместо ключа идёт метка файла, чтобы подача не пропала из журнала.
//!
//! Отказ кодера «занят» — запись `outcome = dropped`, `drop_reason = encoder_busy`. Подачи, которые не дошли до
//! границы кодера (сорванный сабмит шага, ошибка записи компоновки), отдельной записью НЕ дублируются: их сбой —
//! событие `frame_lost{encoder_error}` в [`super::loss`], чтобы кадр не считался дважды.

use std::time::Duration;

use frame_journal::record::{
    BaseRecord, EncoderPresentOutcome, EncoderPresentRecord, EncoderSubmitKind, EncoderSubmitOutcome,
    EncoderSubmitRecord, SpeedEncoderRecord, StaticLabel,
};

use super::RenderJournal;
use crate::vulkan_backend::camera::video_path::encoder_feed::{EncoderCopy, EncoderFeed, FeedFrame};

/// Метка причины отказа подачи: кодер не дал свободной картинки.
const DROP_REASON_ENCODER_BUSY: StaticLabel = StaticLabel::new("encoder_busy");

/// Кто и с какой меткой подаётся в кодер (то, что нужно записи; остальное она берёт у приёмника).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct SubmitFacts {
    pub kind: EncoderSubmitKind,
    /// Номер кадра-владельца слота файла, если он известен.
    pub seq: Option<u64>,
    /// Метка сенсора кадра-владельца слота файла.
    pub sensor_ns: i64,
    /// Метка, поданная кодеру.
    pub pts_ns: i64,
}

/// Вид подачи по виду копии правил кормления.
pub(in crate::vulkan_backend::camera) fn submit_kind_of(copy: EncoderCopy) -> EncoderSubmitKind {
    match copy {
        EncoderCopy::Primary => EncoderSubmitKind::Live,
        EncoderCopy::FrontDuplicate => EncoderSubmitKind::FrontDuplicate,
        EncoderCopy::HiddenFrameFiller => EncoderSubmitKind::HiddenFiller,
        EncoderCopy::TransitionFiller => EncoderSubmitKind::HeldTransition,
    }
}

/// Что известно о показе кадра кодеру (`queue_present` в поверхность кодера после готовности GPU).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct EncoderPresentFacts {
    /// Ключ подачи, которую показ исполняет: тот же, что стоит в её записи `encoder_submit`.
    pub submit: SubmitFacts,
    /// Номер показа, под которым подача ушла в кодер.
    pub present_id: u32,
    /// Принят ли показ.
    pub outcome: EncoderPresentOutcome,
    /// Длительность вызова показа. Это ТО ЖЕ число, что идёт в гистограмму `encoder_queue_present` (E21); у показа,
    /// который не пробовали (запись уже в сбое или кодер закрывается без простоя GPU), — нуль.
    pub call: Duration,
    /// Сколько показов ещё ждёт своих шагов.
    pub in_flight_after: usize,
}

impl SubmitFacts {
    /// Факты подачи копии `copy`: `frame`/`sequence` — кадр камеры, если копия ему принадлежит; иначе ключ берётся
    /// у правил кормления (см. документацию модуля).
    pub(in crate::vulkan_backend::camera) fn of_copy(
        feed: &EncoderFeed,
        copy: EncoderCopy,
        frame: Option<FeedFrame>,
        sequence: Option<u64>,
        pts_ns: i64,
    ) -> Self {
        let (seq, sensor_ns) = match frame {
            Some(frame) => (sequence, frame.sensor_ts_ns),
            None => (None, feed.last_written_sensor_ts_ns().unwrap_or(pts_ns)),
        };
        Self {
            kind: submit_kind_of(copy),
            seq,
            sensor_ns,
            pts_ns,
        }
    }
}

impl RenderJournal {
    /// Подача поставлена в кодер: `present_id` — номер показа, под которым она пойдёт в `queue_present`.
    pub(in crate::vulkan_backend::camera) fn encoder_submit_queued(&self, facts: SubmitFacts, present_id: u32) {
        self.sink.emit_base(|| {
            BaseRecord::EncoderSubmit(EncoderSubmitRecord {
                seq: facts.seq,
                sensor_ns: facts.sensor_ns,
                pts_ns: facts.pts_ns,
                kind: facts.kind,
                outcome: EncoderSubmitOutcome::Queued,
                drop_reason: None,
                encoder_present_id: Some(u64::from(present_id)),
            })
        });
    }

    /// Кодер занят (нет свободной картинки): подача отброшена, кадр кодера потерян.
    pub(in crate::vulkan_backend::camera) fn encoder_submit_busy(&self, facts: SubmitFacts) {
        self.sink.emit_base(|| {
            BaseRecord::EncoderSubmit(EncoderSubmitRecord {
                seq: facts.seq,
                sensor_ns: facts.sensor_ns,
                pts_ns: facts.pts_ns,
                kind: facts.kind,
                outcome: EncoderSubmitOutcome::Dropped,
                drop_reason: Some(DROP_REASON_ENCODER_BUSY),
                encoder_present_id: None,
            })
        });
    }
}

impl RenderJournal {
    /// Кадр реально отдан кодеру (или показ не удался): запись слоя «Скорость и кодер» `encoder_present`. На каждую
    /// подачу `encoder_submit{queued}` приходится ровно одна такая запись; у `dropped` её нет.
    pub(in crate::vulkan_backend::camera) fn encoder_present(&self, facts: EncoderPresentFacts) {
        self.sink.emit_speed_encoder(|| {
            SpeedEncoderRecord::EncoderPresent(EncoderPresentRecord {
                seq: facts.submit.seq,
                sensor_ns: facts.submit.sensor_ns,
                pts_ns: facts.submit.pts_ns,
                kind: facts.submit.kind,
                present_id: Some(u64::from(facts.present_id)),
                outcome: facts.outcome,
                present_call_ns: u64::try_from(facts.call.as_nanos()).unwrap_or(u64::MAX),
                in_flight_after: u32::try_from(facts.in_flight_after).unwrap_or(u32::MAX),
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_copy_kind_maps_to_its_own_journal_kind() {
        let kinds = [
            submit_kind_of(EncoderCopy::Primary),
            submit_kind_of(EncoderCopy::FrontDuplicate),
            submit_kind_of(EncoderCopy::HiddenFrameFiller),
            submit_kind_of(EncoderCopy::TransitionFiller),
        ];
        assert_eq!(
            kinds,
            [
                EncoderSubmitKind::Live,
                EncoderSubmitKind::FrontDuplicate,
                EncoderSubmitKind::HiddenFiller,
                EncoderSubmitKind::HeldTransition
            ]
        );
    }
}
