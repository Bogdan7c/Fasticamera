//! Ячейка видоискателя под замком хаба: очередь кадров и действующая политика
//! (`LatestWins` или буфер с запасом — семантика в `crate::viewfinder_pacing`).
//!
//! Владелец — `HubState`. Ячейка сама решает, какой кадр отдать, вытеснить или отпустить, и сама
//! ведёт свои счётчики; возвраты камере только складывает в [`Deferred`] (они идут после замка хаба).
//!
//! # Учёт (точный баланс, проверяется тестами)
//! Каждая доля кадра, попавшая в ячейку, кончается ровно одним из: выдана рендеру
//! (`viewfinder_delivered`), вытеснена более новым или пришла старше выданного (`dropped_superseded`),
//! переполнила буфер (`dropped_jitter_overflow`), сброшена концом потока или сменой эпохи
//! (`viewfinder_flushed`), или лежит в ячейке сейчас (`viewfinder_queued`). Значит
//! `frames_published = delivered + superseded + overflow + flushed + queued`.

use std::collections::VecDeque;

use camera_contract::frame_passport::{FrameSequence, RawFramePassport};
use frame_journal::record::{FrameDiscardCause, FrameSkipReason};

use super::deferred::Deferred;
use crate::counters::StreamAccounting;
use crate::lease::RawFrameLease;
use crate::viewfinder_pacing::{JitterBufferConfig, ViewfinderPacing, ViewfinderPacingSwitch};

/// Что ячейка ответила на опрос рендера (без учёта активности потока — её знает хаб).
pub(super) enum CellTake {
    /// Кадр для показа.
    Frame(RawFrameLease),
    /// Отдать нечего (пусто, ещё заполняется или запас исчерпан).
    Nothing,
}

/// Что ячейка делает с заполненностью буфера после сброса (`flush_with`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PrimingAfterFlush {
    /// Конец потока или новая эпоха: буфер набирает `reserve + 1` кадров заново.
    Refill,
    /// Обмен ролей камер: запас уже набран показом прежней камеры, а ритм кадров не менялся — первый же кадр новой
    /// показываемой камеры идёт на экран без повторного набора. Иначе `reserve + 1` тиков показывался бы повтор
    /// последнего кадра старой камеры, то есть картинка замирала на смене объектива (13b).
    Keep,
}

pub(super) struct ViewfinderCell {
    pacing: ViewfinderPacing,
    jitter: JitterBufferConfig,
    /// Кадры по возрастанию `sequence` (старейший спереди). При `LatestWins` — не больше одного.
    queue: VecDeque<RawFrameLease>,
    /// Буфер набрал `reserve + 1` кадр и отдаёт кадры (для `LatestWins` не используется).
    primed: bool,
    /// Номер последнего выданного кадра: старше него не выдаётся ничего (показ не идёт назад).
    last_handed: Option<FrameSequence>,
    /// Сколько кадров вмещает очередь `EveryFrame`. Не равно `jitter.max_queued` (это глубина фото-буфера):
    /// видеопуть просит очередь глубже, чтобы покрыть задержки потока рендера, но не глубже, чем пул, с которым
    /// начат поток ([`Self::set_every_frame_capacity`]).
    every_frame_capacity: usize,
    /// Кадры `EveryFrame`, вытесненные переполнением и ещё не прочитанные рендером. Каждая запись несёт метку сенсора
    /// и потери камеры перед кадром: рендер сам решает, во время записи кадр потерян или нет, и записывает потерю
    /// камеры (`camera_not_delivered`) отдельно от переполнения очереди (`queue_overflow`).
    overflowed_unread: VecDeque<OverflowedFrame>,
    /// В очередь принят новый кадр, о котором слушатель прихода ещё не уведомлён (см. [`Self::take_arrival_notice`]).
    arrival_unannounced: bool,
}

/// Наибольшее число непрочитанных записей о вытесненных кадрах. Рендер читает их на каждом пробуждении, так что
/// предел достижим только при остановившемся потоке рендера; тогда старейшие записи уступают место новым.
const MAX_UNREAD_OVERFLOW_RECORDS: usize = 1024;

/// Кадр, вытесненный из очереди `EveryFrame` переполнением: до файла он не дошёл.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverflowedFrame {
    /// Номер кадра (`FrameSequence`): вместе с меткой сенсора это полный ключ потери в журнале.
    pub sequence: u64,
    /// Метка сенсора кадра: по ней рендер относит потерю к записи (внутри границ или нет).
    pub sensor_timestamp_ns: i64,
    /// Сколько кадров камера не донесла перед этим кадром (потеря камеры, а не очереди). Запись «перед этим кадром
    /// камера потеряла N» выброшена вместе с кадром, поэтому её несёт запись о вытеснении.
    pub camera_lost_before: u64,
}

/// Состояние очереди видоискателя на входе в пробуждение рендера (см. [`ViewfinderCell::take_queue_state`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewfinderQueueState {
    /// Сколько кадров лежит в очереди сейчас.
    pub queued_frames: usize,
    /// Кадры, вытесненные переполнением с прошлого чтения, от старейшего к новейшему.
    pub overflowed: Vec<OverflowedFrame>,
}

impl ViewfinderCell {
    pub(super) fn new(pacing: ViewfinderPacing, jitter: JitterBufferConfig) -> Self {
        Self {
            pacing,
            jitter,
            queue: VecDeque::new(),
            primed: false,
            last_handed: None,
            every_frame_capacity: usize::try_from(jitter.max_queued).unwrap_or(usize::MAX).max(1),
            overflowed_unread: VecDeque::new(),
            arrival_unannounced: false,
        }
    }

    /// Задаёт глубину очереди `EveryFrame` (не меньше одного кадра). Зовётся при начале потока: глубина обязана
    /// помещаться в пул, с которым начат поток. Уже лежащие в очереди кадры не вытесняются задним числом: лишние уйдут
    /// при ближайшем приходе.
    pub(super) fn set_every_frame_capacity(&mut self, capacity: usize) {
        self.every_frame_capacity = capacity.max(1);
    }

    /// Забирает признак «пришёл новый кадр», чтобы хаб сообщил слушателю уже без замка. `true` — со времени прошлого
    /// вызова в очередь принят хотя бы один кадр.
    pub(super) fn take_arrival_notice(&mut self) -> bool {
        std::mem::take(&mut self.arrival_unannounced)
    }

    /// Забирает число переполнений `EveryFrame` с прошлого чтения и тут же сообщает глубину очереди: рендер на каждом
    /// пробуждении читает и то и другое, одним обращением к ячейке.
    pub(super) fn take_queue_state(&mut self) -> ViewfinderQueueState {
        ViewfinderQueueState {
            queued_frames: self.queue.len(),
            overflowed: self.overflowed_unread.drain(..).collect(),
        }
    }

    /// Забирает число переполнений `EveryFrame` с прошлого чтения: сами вытесненные кадры плюс потери камеры перед
    /// ними (для потребителя, которому важна лишь общая цифра, например фронтальная камера `Dual-Cam`).
    pub(super) fn take_overflow_count(&mut self) -> u64 {
        self.overflowed_unread
            .drain(..)
            .map(|frame| 1 + frame.camera_lost_before)
            .sum()
    }

    /// Сколько кадров лежит в ячейке сейчас.
    pub(super) fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Сколько кадров ячейка вмещает при действующей политике: `LatestWins` — один (следующий вытеснит его),
    /// буфер с запасом — `max_queued`, видеопуть — своя, более глубокая очередь.
    fn capacity(&self) -> usize {
        match self.pacing {
            ViewfinderPacing::LatestWins => 1,
            ViewfinderPacing::JitterBuffer => usize::try_from(self.jitter.max_queued).unwrap_or(usize::MAX).max(1),
            ViewfinderPacing::EveryFrame => self.every_frame_capacity,
        }
    }

    /// Сколько ещё кадров ячейка примет, ничего не вытеснив.
    pub(super) fn room(&self) -> usize {
        self.capacity().saturating_sub(self.queue.len())
    }

    /// Паспорт кадра, который очередь отдаст рендеру следующим (кадр остаётся в очереди, ничего не выдаётся и не
    /// считается). `None` — очередь пуста.
    pub(super) fn next_queued_passport(&self) -> Option<&RawFramePassport> {
        self.queue.front().map(RawFrameLease::passport)
    }

    /// Метка сенсора кадра, который очередь отдаст рендеру следующим; `None` — очередь пуста.
    pub(super) fn next_queued_sensor_timestamp_ns(&self) -> Option<i64> {
        self.next_queued_passport()
            .map(|passport| passport.sensor_timestamp.as_nanos())
    }

    pub(super) fn pacing(&self) -> ViewfinderPacing {
        self.pacing
    }

    /// Принимает долю нового кадра по действующей политике.
    pub(super) fn accept(&mut self, incoming: RawFrameLease, accounting: &StreamAccounting, deferred: &mut Deferred) {
        let sequence = incoming.passport().sequence;
        let older_than_shown = self.last_handed.is_some_and(|handed| sequence <= handed);
        let older_than_newest_in_latest_wins = self.pacing == ViewfinderPacing::LatestWins
            && self
                .queue
                .back()
                .is_some_and(|newest| newest.passport().sequence > sequence);
        if older_than_shown || older_than_newest_in_latest_wins {
            // Опоздавшая публикация: показ назад во времени запрещён, кадр «вытеснен» более новым.
            StreamAccounting::bump(&accounting.dropped_superseded);
            // `camera_frame` кадра записан этим же вызовом хаба раньше, поэтому название идёт после него.
            if self.pacing == ViewfinderPacing::EveryFrame {
                // Видеопуть ждёт каждый кадр, и этот ему уже не пригодится: называем его выброшенным.
                deferred
                    .journal_mut()
                    .note_viewfinder_frame_discarded(incoming.passport(), FrameDiscardCause::PublishedLate);
            } else {
                // Фото-видоискатель замещает старое новым как обычную работу: это намеренный пропуск, а не выброс.
                deferred
                    .journal_mut()
                    .note_viewfinder_frame_skipped(incoming.passport(), FrameSkipReason::Superseded);
            }
            deferred.release_unused_later(incoming);
            self.publish_gauge(accounting);
            return;
        }
        self.insert_in_order(incoming);
        self.arrival_unannounced = true;
        match self.pacing {
            ViewfinderPacing::LatestWins => self.keep_only_newest(accounting, deferred),
            ViewfinderPacing::JitterBuffer | ViewfinderPacing::EveryFrame => self.trim_overflow(accounting, deferred),
        }
        self.publish_gauge(accounting);
    }

    /// Опрос рендера раз в vsync: самый свежий (`LatestWins`) или старейший непоказанный (буфер).
    /// `stream_active` — идёт ли поток: счётчики заполнения и повторов ведутся только для живого потока.
    pub(super) fn take(&mut self, stream_active: bool, accounting: &StreamAccounting) -> CellTake {
        let taken = match self.pacing {
            ViewfinderPacing::LatestWins => self.queue.pop_back(),
            ViewfinderPacing::JitterBuffer => self.take_from_jitter_buffer(stream_active, accounting),
            // Без заполнения запаса: рендер вычерпывает очередь целиком, по шагу видео на кадр.
            ViewfinderPacing::EveryFrame => self.queue.pop_front(),
        };
        self.publish_gauge(accounting);
        match taken {
            Some(lease) => {
                self.last_handed = Some(lease.passport().sequence);
                StreamAccounting::bump(&accounting.viewfinder_delivered);
                CellTake::Frame(lease)
            }
            None => CellTake::Nothing,
        }
    }

    /// Сброс очереди (конец потока, новая эпоха, обмен ролей): всё отпускается нетронутым; нужно ли буферу набираться
    /// заново, решает `priming` (см. [`PrimingAfterFlush`]).
    /// Номер последнего выданного кадра сбрасывается всегда: у нового потока своя нумерация.
    ///
    /// Каждый кадр очереди рендер не забирал (забранный из очереди уже вышел), поэтому каждый называется в журнале
    /// под причиной `discard_cause`, по возрастанию номеров (очередь так и лежит). Название не зависит от политики:
    /// сброс случается на смене потока, а не на кадре, и в очереди не больше её глубины.
    pub(super) fn flush_with(
        &mut self,
        priming: PrimingAfterFlush,
        discard_cause: FrameDiscardCause,
        accounting: &StreamAccounting,
        deferred: &mut Deferred,
    ) {
        for lease in self.queue.drain(..) {
            StreamAccounting::bump(&accounting.viewfinder_flushed);
            deferred
                .journal_mut()
                .note_viewfinder_frame_discarded(lease.passport(), discard_cause);
            deferred.release_unused_later(lease);
        }
        if priming == PrimingAfterFlush::Refill {
            self.primed = false;
        }
        self.last_handed = None;
        self.publish_gauge(accounting);
    }

    /// Переключение политики на ходу (A/B на телефоне). Лизинги не теряются и не выдаются дважды:
    /// в `LatestWins` остаётся самый новый (прочие — вытеснены), в буфер переходит то, что было в ячейке.
    pub(super) fn switch_to(
        &mut self,
        pacing: ViewfinderPacing,
        accounting: &StreamAccounting,
        deferred: &mut Deferred,
    ) -> ViewfinderPacingSwitch {
        if pacing == self.pacing {
            return ViewfinderPacingSwitch::AlreadyActive;
        }
        self.pacing = pacing;
        // Новая политика начинает с заполнения (для `LatestWins` флаг не используется).
        self.primed = false;
        if pacing == ViewfinderPacing::LatestWins {
            self.keep_only_newest(accounting, deferred);
        }
        StreamAccounting::bump(&accounting.viewfinder_pacing_switches);
        self.publish_gauge(accounting);
        ViewfinderPacingSwitch::Switched
    }

    fn take_from_jitter_buffer(&mut self, stream_active: bool, accounting: &StreamAccounting) -> Option<RawFrameLease> {
        if !self.primed {
            let needed = usize::try_from(self.jitter.reserve)
                .unwrap_or(usize::MAX)
                .saturating_add(1);
            if self.queue.len() < needed {
                if stream_active {
                    StreamAccounting::bump(&accounting.viewfinder_polls_while_priming);
                }
                return None;
            }
            self.primed = true;
        }
        let taken = self.queue.pop_front();
        if taken.is_none() && stream_active {
            // Запас исчерпан: этот тик повторит прежний кадр. Пропущенный опрос сам поднимет
            // уровень очереди на кадр, поэтому заново ждать заполнения не нужно (см. модуль политики).
            StreamAccounting::bump(&accounting.viewfinder_underruns);
        }
        taken
    }

    /// Вставка по возрастанию `sequence` (публикация может идти не по порядку прихода).
    fn insert_in_order(&mut self, incoming: RawFrameLease) {
        let sequence = incoming.passport().sequence;
        let position = self
            .queue
            .iter()
            .rposition(|held| held.passport().sequence < sequence)
            .map_or(0, |index| index + 1);
        self.queue.insert(position, incoming);
    }

    /// `LatestWins`: всё, кроме самого нового, вытеснено.
    fn keep_only_newest(&mut self, accounting: &StreamAccounting, deferred: &mut Deferred) {
        while self.queue.len() > 1 {
            let Some(oldest) = self.queue.pop_front() else { break };
            StreamAccounting::bump(&accounting.dropped_superseded);
            deferred
                .journal_mut()
                .note_viewfinder_frame_skipped(oldest.passport(), FrameSkipReason::Superseded);
            deferred.release_unused_later(oldest);
        }
    }

    /// Буфер: сверх `max_queued` отпускается старейший (очередь не копит задержку).
    fn trim_overflow(&mut self, accounting: &StreamAccounting, deferred: &mut Deferred) {
        // Фото-буфер держит `max_queued` кадров, видеопуть — свою, более глубокую очередь.
        let capacity = self.capacity();
        while self.queue.len() > capacity {
            let Some(oldest) = self.queue.pop_front() else { break };
            self.overflow_out(oldest, accounting, deferred);
        }
    }

    /// Пошаговый прогон на ПК (E51): этот самый кадр телефон вытеснил из очереди. В неё он не становится (иначе
    /// вытеснил бы другой кадр), а сразу уходит переполнением: тот же учёт, что при настоящем, и уведомление рендера.
    #[cfg(not(target_os = "android"))]
    pub(super) fn accept_as_overflowed(
        &mut self,
        incoming: RawFrameLease,
        accounting: &StreamAccounting,
        deferred: &mut Deferred,
    ) {
        self.arrival_unannounced = true;
        self.overflow_out(incoming, accounting, deferred);
        self.publish_gauge(accounting);
    }

    /// Кадр уходит из ячейки переполнением: счётчик, название потери и возврат буфера камере.
    fn overflow_out(&mut self, frame: RawFrameLease, accounting: &StreamAccounting, deferred: &mut Deferred) {
        StreamAccounting::bump(&accounting.dropped_jitter_overflow);
        if self.pacing == ViewfinderPacing::EveryFrame {
            // Выброшенный кадр не дошёл до файла сам, и вместе с ним пропала запись «перед этим кадром камера
            // потеряла N»: рендер читает потери только у кадров, которые обработал. Запись о вытеснении несёт
            // оба числа, чтобы дыра в файле не осталась необъяснённой и не слилась в один счётчик.
            if self.overflowed_unread.len() >= MAX_UNREAD_OVERFLOW_RECORDS {
                self.overflowed_unread.pop_front();
            }
            self.overflowed_unread.push_back(OverflowedFrame {
                sequence: frame.passport().sequence.0,
                sensor_timestamp_ns: frame.passport().sensor_timestamp.as_nanos(),
                camera_lost_before: frame.camera_loss_before().lost_frames(),
            });
        } else {
            // У буфера видоискателя потеря файла невозможна; рендер этот кадр не увидит, поэтому называет поток.
            deferred
                .journal_mut()
                .note_viewfinder_frame_skipped(frame.passport(), FrameSkipReason::JitterOverflow);
        }
        // Только отладка (14c): момент каждого выброса сверяется по логу с работой снимка и т. п.
        tracing::debug!(
            target: "fasticamera::raw_stream",
            queued = self.queue.len(),
            "кадр видоискателя выброшен джиттер-буфером"
        );
        deferred.release_unused_later(frame);
    }

    fn publish_gauge(&self, accounting: &StreamAccounting) {
        accounting.set_viewfinder_queued(self.queue.len());
    }
}
