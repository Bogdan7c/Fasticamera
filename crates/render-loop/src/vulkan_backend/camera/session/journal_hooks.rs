//! Связь сессии камеры с журналом «чёрного ящика»: то, что знает только сессия (какой кадр камеры в картинке тика,
//! отложен ли показ, сколько раз буфер был импортирован повторно). Сами записи и их состояние — в
//! [`super::super::journal`]; здесь лишь вопросы к владельцам состояния и передача фактов (наблюдение, решений не
//! меняет).

use std::sync::Arc;

use camera_contract::frame_passport::RawFramePassport;
use frame_journal::record::{EventRecord, FrameKey};
use gpu_vulkan::swapchain::{PastPresentation, PresentOutcome as GpuPresentOutcome, SwapchainError};

use super::super::continuity::Composed;
use super::super::frame_role::ViewfinderFrameRole;
use super::super::journal::pace::skip_reason_of;
use super::super::journal::screen::{PresentedTick, ShownFrame, TickCause};
use super::super::pipelines::CameraPipelines;
use super::{CameraSession, Content, Recorded};
use crate::backend::PresentOutcome;

/// Ключ кадра журнала по паспорту.
fn journal_key_of(passport: &RawFramePassport) -> FrameKey {
    FrameKey {
        seq: passport.sequence.0,
        sensor_ns: passport.sensor_timestamp.as_nanos(),
    }
}

impl CameraSession {
    /// Кадр дошёл до подготовки: все собранные к этому моменту ответы видеокарты называются на нём (`answers_taken`).
    /// Кадр чужого потока (поток сменился без паузы) ничего не получает — ждавшие ответы принадлежали прежнему.
    pub(super) fn journal_taken_answers(&mut self, passport: &RawFramePassport) {
        let same_stream = self
            .active_stream_passport
            .as_ref()
            .is_some_and(|previous| Arc::ptr_eq(previous, &passport.stream));
        if !same_stream {
            self.answers.forget_waiting();
            return;
        }
        let taken_on = journal_key_of(passport);
        let journal = self.viewfinder.journal();
        self.answers.deliver(self.stream_generation, taken_on, |source| {
            journal.answers_taken(source, taken_on)
        });
    }

    /// Кадр замкнул обмен о белой с движком: запись `white_exchange`. Зовётся сразу после решения белой.
    pub(super) fn journal_white_exchange(&mut self, passport: &RawFramePassport) {
        let journal = self.viewfinder.journal();
        if !journal.is_active() {
            return;
        }
        if let Some(exchange) = self.white.exchange_on(journal_key_of(passport)) {
            journal.white_exchange(exchange);
        }
    }

    /// Кадр не пойдёт ни в шаг видео, ни на экран из-за своей роли (серия, вспышка): он называется пропущенным.
    pub(super) fn journal_skipped_frame(&self, passport: &RawFramePassport, role: ViewfinderFrameRole) {
        if let Some(reason) = skip_reason_of(role) {
            self.viewfinder
                .journal()
                .frame_skipped(journal_key_of(passport), reason);
        }
    }

    /// Счётчик повторных импортов буфера камеры ДО вызова импорта (`None` — журнал выключен, читать не нужно).
    ///
    /// Единственное место, где событие рождается из счётчика: кэш импортов принадлежит другому crate-у
    /// (`gpu-vulkan`) и считает повторный импорт внутри вызова `import_frame` на этом же потоке. Поэтому поток
    /// рендера сравнивает счётчик до и после вызова и отдаёт событие сразу после него.
    pub(super) fn journal_reimports_before_import(&self) -> Option<u64> {
        self.viewfinder
            .journal()
            .is_active()
            .then(|| self.importer.cache_counters().reimports)
    }

    /// Вызывается сразу после `import_frame`: на каждый добавившийся повторный импорт — событие.
    pub(super) fn journal_note_reimports_since(&self, before: Option<u64>) {
        let Some(before) = before else {
            return;
        };
        let added = self.importer.cache_counters().reimports.saturating_sub(before);
        for _ in 0..added {
            self.viewfinder.journal().event(EventRecord::ImportCacheReimport);
        }
    }

    /// Принятый показ экрана: какой кадр камеры лежит в его картинке и отложен ли показ. Вызывается один раз на тик,
    /// после принятого сабмита.
    pub(super) fn journal_note_screen_present(
        &mut self,
        pipelines: &CameraPipelines,
        content: &Content,
        recorded: Recorded,
        composed: Composed,
        outcome: &Result<GpuPresentOutcome, SwapchainError>,
    ) {
        let presented = match outcome {
            Ok(GpuPresentOutcome::Presented { present_id } | GpuPresentOutcome::Suboptimal { present_id }) => {
                PresentedTick {
                    present_id: *present_id,
                    deferred: false,
                }
            }
            Ok(GpuPresentOutcome::Deferred { present_id }) => PresentedTick {
                present_id: *present_id,
                deferred: true,
            },
            Ok(GpuPresentOutcome::NeedsRecreate) | Err(_) => return,
        };
        let shown = self.camera_frame_in_picture(pipelines, content, recorded, composed);
        #[cfg(not(target_os = "android"))]
        {
            self.screen_shown_sequence = shown.map(|frame| frame.seq);
        }
        self.viewfinder.journal_mut().note_tick_presented(presented, shown);
    }

    /// Кадр камеры, который виден в картинке принятого тика (`None` — кадра камеры на экране нет).
    ///
    /// * новый кадр, показанный живым (фото-режим): он сам; его же запоминает журнал для повторных компоновок;
    /// * повторная компоновка при взведённом видеопути: кадр, который назвал последний ЗАПИСАННЫЙ ДО ЭТОГО КАДРА
    ///   шаг видео (метка лежит в картинке «для показа» видеоцепочки; шаги и кадр экрана идут одним потоком, поэтому
    ///   порядок записи и есть порядок отправок). Цепочки нет (прежний видоискатель) — кадр неизвестен;
    /// * повторная компоновка без видеопути: последний кадр, показанный новым.
    fn camera_frame_in_picture(
        &mut self,
        pipelines: &CameraPipelines,
        content: &Content,
        recorded: Recorded,
        composed: Composed,
    ) -> Option<ShownFrame> {
        if composed != Composed::Live {
            return None;
        }
        match (content, recorded) {
            (
                Content::IspNew { identity, .. },
                Recorded::IspNew {
                    processed: true,
                    shown: true,
                },
            ) => {
                let frame = ShownFrame {
                    seq: identity.sequence,
                    sensor_ns: identity.sensor_timestamp_nanos,
                };
                self.viewfinder.journal_mut().note_new_frame_shown(frame);
                Some(frame)
            }
            (_, Recorded::Recompose { shown: true }) => {
                if self.video_path.is_armed() {
                    pipelines.video_display_frame().map(|frame| ShownFrame {
                        seq: frame.sequence,
                        sensor_ns: frame.sensor_timestamp_ns,
                    })
                } else {
                    self.viewfinder.journal().last_new_frame_shown()
                }
            }
            _ => None,
        }
    }

    /// Место рождения назвало причину пропуска тика (его различает только кадр экрана).
    pub(in crate::vulkan_backend) fn journal_note_tick_cause(&mut self, cause: TickCause) {
        self.viewfinder.journal_mut().note_tick_cause(cause);
    }

    /// Тик экрана закончен: запись `screen_tick`.
    pub(in crate::vulkan_backend) fn journal_emit_screen_tick(&mut self, tick: u64, outcome: &PresentOutcome) {
        self.viewfinder.journal_mut().emit_screen_tick(tick, outcome);
    }

    /// Драйвер сообщил реальное время показа: запись `screen_presented`.
    pub(in crate::vulkan_backend) fn journal_emit_screen_presented(&self, past: &PastPresentation) {
        self.viewfinder
            .journal()
            .emit_screen_presented(past, self.time.as_ref());
    }
}
