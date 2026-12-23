//! Всё, что сцена держит снаружи рекордера и обязана вернуть при ЛЮБОМ конце — и при отказе старта, и при
//! нормальной остановке: захват звука, копия полного ответа, журнал, потребители очереди кадров, пометка «идёт» в
//! каталоге. Общий владелец, чтобы откат старта и закрытие сцены не расходились в порядке и полноте.

use std::sync::Arc;

use raw_series::scene::{JournalAtClosing, SceneStream};

use super::catalog::ActiveScene;
use super::ports::{AudioCapture, SceneStreamSource};
use super::reference_frames::ReferenceGuard;
use super::render_link::SceneRenderLink;
use super::start_parts::CopyGuard;
use crate::flight_recorder::RecordingJournal;
use frame_journal::EndOutcome;

const LOG_TARGET: &str = "fasticamera::scene_recording";

/// Ресурсы начинающейся или идущей сцены.
pub(super) struct SceneResources {
    pub(super) streams: Arc<dyn SceneStreamSource>,
    pub(super) render: Arc<dyn SceneRenderLink>,
    pub(super) journal: RecordingJournal,
    pub(super) active: ActiveScene,
    /// Потоки, чьих потребителей мы забрали у платформы: после сцены каждому подключается свежий.
    pub(super) taken_streams: Vec<SceneStream>,
    pub(super) copy: Option<CopyGuard>,
    /// Заявка на кадры-эталоны; `None` — сцена идёт без них.
    pub(super) reference: Option<ReferenceGuard>,
    pub(super) audio: Option<AudioCapture>,
    /// Имя файла журнала в каталоге сцены; `None` — журнал не открыт.
    pub(super) journal_file: Option<String>,
}

impl SceneResources {
    /// Выключает то, что нужно только пока сцена идёт: микрофон, копию полного ответа и эталоны.
    pub(super) fn release_capture(&mut self) {
        // Микрофон — первым: его последние блоки ещё должны успеть в сцену, пока рекордер не закрыт.
        self.audio = None;
        self.copy = None;
        self.reference = None;
    }

    /// Закрывает журнал сцены и говорит формату, где он лежит (E85: к моменту `finish` файл закрыт).
    pub(super) fn close_journal(&mut self) -> JournalAtClosing {
        let Some(file_name) = self.journal_file.take() else {
            return JournalAtClosing::Missing {
                reason: "журнал сцены не был открыт (выключен или не открылся)".to_owned(),
            };
        };
        match self.journal.end() {
            Some(EndOutcome::Finished(_)) => JournalAtClosing::InSceneDirectory { file_name },
            Some(EndOutcome::Failed(failure)) => {
                tracing::warn!(target: LOG_TARGET, %failure, "конец журнала сцены не подтверждён");
                JournalAtClosing::Missing {
                    reason: format!("журнал сцены не подтвердил закрытие: {failure}"),
                }
            }
            Some(EndOutcome::NotRecording) | None => JournalAtClosing::Missing {
                reason: "служба журнала не знала об открытой записи сцены".to_owned(),
            },
        }
    }

    /// Подключает свежих потребителей очереди на следующую сцену (прежних уничтожил рекордер).
    pub(super) fn reattach_consumers(&mut self) {
        for stream in self.taken_streams.drain(..) {
            self.streams.attach_fresh_consumer(stream);
        }
    }
}
