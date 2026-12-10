//! Надзор за потерей кодера на стороне рендера во время записи.
//!
//! Рендер может потерять кодер не по команде стопа (пересоздан рисовальщик камеры — вместе с ним ушла сессия
//! показа, а с ней и `Surface` кодера): файл оборван на последнем записанном кадре, а запись для приложения
//! «идёт». Такая запись не должна выглядеть обычным стопом: надзор замечает рост счётчика `encoders_lost` с
//! момента подключения кодера и просит завершить запись с причиной (файл сохраняется как есть, владельцу
//! показывается причина).
//!
//! Счётчик рендера накопительный (за жизнь процесса), поэтому надзор сравнивает его со значением на момент
//! подключения кодера, а не с нулём: потери прошлых записей новую не останавливают.

use render_loop::viewfinder::{EncoderLoss, VideoProbeSinkDiagnostics};
use video_contract::VideoStopReason;

/// Счётчик потерь кодера на момент подключения кодера текущей записи.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct EncoderLossWatch {
    /// `Some` — запись идёт и надзор включён; значение — `encoders_lost` рендера при подключении кодера.
    encoders_lost_at_attach: Option<u64>,
}

impl EncoderLossWatch {
    /// Кодер подключён: отсчёт потерь идёт от текущего значения счётчика рендера (`None` — статуса нет, считаем с 0).
    pub(super) fn begin(&mut self, render_probe: Option<&VideoProbeSinkDiagnostics>) {
        self.encoders_lost_at_attach = Some(render_probe.map_or(0, |probe| probe.encoders_lost));
    }

    /// Запись закончилась (или не началась): надзор выключен.
    pub(super) fn end(&mut self) {
        self.encoders_lost_at_attach = None;
    }

    /// Потерял ли рендер кодер этой записи. `Some(причина)` — записи нужно завершиться; без включённого надзора
    /// (записи нет) всегда `None`.
    pub(super) fn loss_since_attach(&self, render_probe: &VideoProbeSinkDiagnostics) -> Option<VideoStopReason> {
        let at_attach = self.encoders_lost_at_attach?;
        if render_probe.encoders_lost <= at_attach {
            return None;
        }
        Some(stop_reason_for_loss(render_probe.last_encoder_loss))
    }
}

/// Причина завершения записи, у которой рендер потерял кодер не по команде стопа: файл оборван на последнем
/// записанном кадре. Одна причина на оба пути обнаружения (счётчик в опросе и ответ рендера на `DetachEncoder`).
pub(super) fn stop_reason_for_loss(loss: Option<EncoderLoss>) -> VideoStopReason {
    let detail = match loss {
        Some(loss) => format!(
            "рендер потерял кодер ({:?}); последний записанный кадр: метка сенсора {:?} нс",
            loss.cause, loss.last_written_sensor_ts_ns
        ),
        None => "рендер потерял кодер".to_owned(),
    };
    VideoStopReason::EncoderOrMuxerError { detail }
}

/// Причина, с которой запись реально закончилась: просьбу о ШТАТНОМ стопе (пользователь, уход в фон) перекрывает
/// потеря кодера, найденная при отключении, — файл оборван, и «сохранено как есть» было бы неправдой. Просьбы,
/// которые сами называют сбой (перегрев, место, USB, ошибка кодека), остаются: причина уже честная.
pub(super) fn reason_after_detach(
    requested: VideoStopReason,
    lost_at_detach: Option<VideoStopReason>,
) -> VideoStopReason {
    match (requested, lost_at_detach) {
        (VideoStopReason::UserStopped | VideoStopReason::LifecycleInterrupted, Some(loss)) => loss,
        (requested, _) => requested,
    }
}

#[cfg(test)]
mod tests {
    use render_loop::viewfinder::{EncoderLoss, EncoderLossCause};

    use super::*;

    fn probe_with_losses(count: u64) -> VideoProbeSinkDiagnostics {
        VideoProbeSinkDiagnostics {
            encoders_lost: count,
            last_encoder_loss: (count > 0).then_some(EncoderLoss {
                cause: EncoderLossCause::PainterRebuilt,
                last_written_sensor_ts_ns: Some(42),
            }),
            ..VideoProbeSinkDiagnostics::default()
        }
    }

    #[test]
    fn without_a_recording_a_loss_means_nothing() {
        let watch = EncoderLossWatch::default();
        assert_eq!(watch.loss_since_attach(&probe_with_losses(3)), None);
    }

    #[test]
    fn losses_of_earlier_recordings_do_not_stop_the_new_one_but_a_fresh_loss_does() {
        let mut watch = EncoderLossWatch::default();
        watch.begin(Some(&probe_with_losses(2)));
        assert_eq!(watch.loss_since_attach(&probe_with_losses(2)), None);
        let reason = watch.loss_since_attach(&probe_with_losses(3)).expect("свежая потеря");
        let VideoStopReason::EncoderOrMuxerError { detail } = reason else {
            panic!("потеря кодера — сбой кодера: {reason:?}");
        };
        assert!(detail.contains("PainterRebuilt") && detail.contains("42"), "{detail}");
    }

    #[test]
    fn ended_watch_is_silent_again() {
        let mut watch = EncoderLossWatch::default();
        watch.begin(None);
        assert!(watch.loss_since_attach(&probe_with_losses(1)).is_some());
        watch.end();
        assert_eq!(watch.loss_since_attach(&probe_with_losses(1)), None);
    }
}
