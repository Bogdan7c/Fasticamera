//! Журнал записи на старте: открытие при нажатии «Запись» и закрытие, если старт не удался.
//!
//! Вынесено из `service_start.rs`: там остаётся порядок старта, здесь — всё, что относится к «чёрному ящику»
//! (план имени файла, заголовок, закрытие при отказе). Журнал только наблюдает: исход открытия на решения старта
//! не влияет.

use frame_journal::BeginOutcome;
use frame_journal::record::{EventRecord, StaticLabel};

use super::encoder_port::ShellVideoEncoderPort;
use super::service::ProductVideoRecorder;
use super::service_start::RecordingStartParams;
use super::start_failure::VideoStartFailure;
use crate::flight_recorder::recording_header::recording_start_of;
use video_contract::ResolvedVideoProfile;

impl ProductVideoRecorder {
    /// Открывает журнал записи с заголовком этого старта. Если журнал включён, имя файла решается ЗДЕСЬ (раньше,
    /// чем кодер откроется) и передаётся порту как цель: имя в заголовке и имя файла в `DCIM/Camera` — одно и то же.
    /// Журнал выключен — параметры возвращаются как есть, поток старта прежний.
    pub(super) fn open_recording_journal(
        &mut self,
        profile: &ResolvedVideoProfile,
        mut params: RecordingStartParams,
    ) -> RecordingStartParams {
        if !self.journal.is_active() {
            return params;
        }
        let target = params
            .target_override
            .clone()
            .unwrap_or_else(|| ShellVideoEncoderPort::default_target_for(&params.destination, profile.container));
        // Нагрев, питание и режим подсказки снимаются ДО открытия: они описывают момент нажатия «Запись», а не конец
        // открытия файла. Питание берётся у выборки батареи (кэш или короткое чтение на её потоке), не здесь.
        let environment = self.journal.start_environment();
        let muxer = self
            .encoder_port
            .file_muxer(profile.container, params.audio_config.format, params.mp4_muxer);
        let outcome = self
            .journal
            .begin(|identity| recording_start_of(identity, profile, &params, muxer, &target, environment));
        if matches!(outcome, BeginOutcome::Started { .. }) {
            // Порт откроет файл под тем же именем, которое записано в заголовке.
            params.target_override = Some(target);
        }
        params
    }

    /// Старт не удался: в журнал идёт итог `start_failed{reason}`, затем журнал записи закрывается (в нём остаются
    /// и сбои взвода/подключения — `arm_failed`, `attach_timeout`, их отдают их владельцы, здесь они не дублируются).
    /// Это единственный выход всех неудачных стартов: носитель, кодер, рендер, взвод — отказ любого этапа сходится сюда.
    /// Удался — журнал идёт дальше до конца записи (`stop_and_finalize`).
    ///
    /// Итог пишется, только если журнал ЭТОЙ записи открыт: иначе событие осело бы в предыстории чужой следующей записи.
    pub(super) fn close_journal_after_failed_start(&self, started: &Result<(), VideoStartFailure>) {
        let Err(failure) = started else {
            return;
        };
        if self.journal.is_open() {
            self.journal.event(EventRecord::StartFailed {
                reason: StaticLabel::new(failure.journal_label()),
            });
        }
        self.journal.end();
    }
}
