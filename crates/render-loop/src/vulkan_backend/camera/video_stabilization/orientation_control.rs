//! Живая ориентация стабилизатора на стороне рендера: поворот телефона без пересборки, заморозка на время записи и
//! возврат после неё.
//!
//! Сам «верх» ролика ведёт [`video_stabilization::VideoStabilizer`] (плавный переезд за 400 мс, заморозка). Рендеру
//! принадлежит то, чего в стабилизаторе нет: ПОСЛЕДНИЙ запрошенный поворот, который пришёл во время записи.
//! Стабилизатор такие запросы игнорирует (`IgnoredWhileFrozen`), а телефон за время записи мог повернуться — без
//! этой книжки поворот потерялся бы, и после стопа превью стояло бы в старой ориентации.
//!
//! # Инварианты
//! * Запрос во время записи НЕ меняет ориентацию (файл пишется с одним «верхом»), а запоминается (последний выигрывает).
//! * При освобождении заморозки запомненный поворот применяется ровно один раз и забывается.
//! * Исходы не сливаются: «ничего не изменилось», «переезд начат» и «отложено» — три разных значения.

use frame_journal::record::{StabConfigReason, StabControlOp};
use video_stabilization::{OrientationUpdate, VideoOrientationHint};

use super::StabilizerCore;
use crate::vulkan_backend::camera::look_ahead::ReleasableLease;

/// Что стало с запросом живой ориентации у рендера (отличается от [`OrientationUpdate`] тем, что «отложено» здесь —
/// принятое решение рендера, а не игнорирование).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum LiveOrientationOutcome {
    /// Ориентация та же, что уже установлена.
    Unchanged,
    /// Начат плавный переезд «верха» к новой ориентации.
    TransitionStarted,
    /// Идёт запись: ориентация заморожена, рендер запомнил значение и применит его после записи.
    DeferredWhileRecording,
}

/// Отложенный поворот и счётчики живой ориентации одного стабилизатора.
#[derive(Debug, Default)]
pub(super) struct OrientationBook {
    /// Последний поворот, запрошенный во время записи (ещё не применён).
    deferred: Option<VideoOrientationHint>,
    /// Сколько плавных переездов начато (повороты и применённые после записи отложенные).
    transitions: u64,
    /// Сколько запросов отложено за время записей.
    deferred_requests: u64,
}

impl OrientationBook {
    /// Начатые плавные переезды.
    pub(super) fn transitions(&self) -> u64 {
        self.transitions
    }

    /// Отложенные запросы.
    pub(super) fn deferred_requests(&self) -> u64 {
        self.deferred_requests
    }
}

impl<L: ReleasableLease> StabilizerCore<L> {
    /// Новая ориентация телефона без пересборки стабилизатора. В записи — отложена до освобождения заморозки.
    pub(in crate::vulkan_backend::camera) fn set_live_orientation(
        &mut self,
        orientation: VideoOrientationHint,
    ) -> LiveOrientationOutcome {
        match self.stabilizer.set_live_orientation(orientation) {
            OrientationUpdate::Unchanged => LiveOrientationOutcome::Unchanged,
            OrientationUpdate::TransitionStarted => {
                self.orientation_book.transitions += 1;
                // Только вызов, который что-то изменил в памяти стабилизатора (повторы и отложенное — не события).
                self.tape
                    .note_control(StabControlOp::OrientationLive, Some(orientation), self.next_frame_id);
                LiveOrientationOutcome::TransitionStarted
            }
            OrientationUpdate::IgnoredWhileFrozen => {
                // Последний запрос выигрывает: промежуточные повороты за время записи не нужны.
                self.orientation_book.deferred = Some(orientation);
                self.orientation_book.deferred_requests += 1;
                LiveOrientationOutcome::DeferredWhileRecording
            }
        }
    }

    /// Подключение кодера: «верх» замораживается ориентацией, которая уходит в контейнер файла. Отложенного поворота
    /// от прошлой записи быть не должно (он применён при её закрытии); забываем на случай, если был.
    pub(in crate::vulkan_backend::camera) fn freeze_orientation_for_recording(
        &mut self,
        file_orientation: VideoOrientationHint,
    ) {
        self.orientation_book.deferred = None;
        self.stabilizer.freeze_orientation_for_recording(file_orientation);
        self.tape.note_control(
            StabControlOp::OrientationFreeze,
            Some(file_orientation),
            self.next_frame_id,
        );
        // Запись началась: настройки повторяются, чтобы они были в самом файле журнала записи (создание могло
        // уйти в предысторию, где живут только последние секунды).
        self.tape
            .note_config(StabConfigReason::RecordingStart, self.stabilizer.config());
    }

    /// Кодер ушёл: заморозка снимается, отложенный поворот (если был) применяется. Возвращает исход применения
    /// отложенного (`None` — откладывать было нечего).
    pub(in crate::vulkan_backend::camera) fn release_orientation_after_recording(
        &mut self,
    ) -> Option<LiveOrientationOutcome> {
        self.stabilizer.release_orientation_after_recording();
        self.tape
            .note_control(StabControlOp::OrientationRelease, None, self.next_frame_id);
        let deferred = self.orientation_book.deferred.take()?;
        Some(self.set_live_orientation(deferred))
    }

    /// Ориентация «верха», к которой стабилизатор идёт или уже пришёл.
    pub(in crate::vulkan_backend::camera) fn orientation(&self) -> VideoOrientationHint {
        self.stabilizer.orientation()
    }
}
