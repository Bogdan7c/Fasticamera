//! Учёт команд видеорекордеру на стороне экрана: какие команды затвора отправлены и чего экран ещё ждёт.
//!
//! Экран меняет затвор оптимистично (тап «пауза» сразу рисует паузу), а правду узнаёт позже: исход команды
//! событием и снимок состояния с водяным знаком. Здесь живут ровно два факта, нужных, чтобы правда не путалась
//! с устаревшими новостями:
//! * номер последней отправленной команды затвора — снимок, снятый ДО её исполнения, не имеет права двигать
//!   затвор (иначе запоздалое «идёт запись» отменяет только что нажатую паузу или стоп);
//! * ожидаемый старт — таймер записи пускается только когда рекордер подтвердил старт (`Accepted`).

use super::contract::{VideoCommandId, VideoCommandKind, VideoFactsSnapshot, VideoSnapshotSequence};

/// Где находится запрошенный старт записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PendingStart {
    /// Старт не ожидается.
    #[default]
    None,
    /// Экран попросил старт, номер команды ещё не выдан (тот же проход исполнителя эффектов его вернёт).
    Submitting,
    /// Старт поставлен в очередь под номером; ждём `Accepted / Refused / Failed`.
    Awaiting(VideoCommandId),
}

/// Можно ли снимку двигать затвор.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotFreshness {
    /// Снимок учёл все отправленные экраном команды затвора — это правда.
    Fresh,
    /// Снимок снят до исполнения последней команды затвора — затвор не трогаем, только носитель и прочее.
    StaleForShutter,
    /// Снимок старее уже применённого (номер последовательности не вырос) — игнорируется целиком.
    Outdated,
}

/// Учёт команд видеорекордеру одного экрана.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoCommandLedger {
    latest_shutter_command: Option<VideoCommandId>,
    pending_start: PendingStart,
    last_snapshot: Option<VideoSnapshotSequence>,
}

impl VideoCommandLedger {
    /// Экран отправил эффект старта; номер придёт следом.
    pub(crate) fn start_requested(&mut self) {
        self.pending_start = PendingStart::Submitting;
    }

    /// Команда получила номер. Для команд затвора номер становится порогом свежести снимков.
    pub(crate) fn command_submitted(&mut self, kind: VideoCommandKind, id: VideoCommandId) {
        if kind.drives_shutter() {
            self.latest_shutter_command = Some(self.latest_shutter_command.map_or(id, |prev| prev.max(id)));
        }
        if kind == VideoCommandKind::StartRecording && self.pending_start == PendingStart::Submitting {
            self.pending_start = PendingStart::Awaiting(id);
        }
    }

    /// Команду поставить в очередь не удалось: ожидание старта снимается (ждать нечего).
    pub(crate) fn command_rejected(&mut self, kind: VideoCommandKind) {
        if kind == VideoCommandKind::StartRecording {
            self.pending_start = PendingStart::None;
        }
    }

    /// Исход команды `id` получен. `true` — это был ожидаемый старт (его ожидание снято).
    pub(crate) fn resolve_start(&mut self, id: VideoCommandId) -> bool {
        if self.pending_start == PendingStart::Awaiting(id) {
            self.pending_start = PendingStart::None;
            true
        } else {
            false
        }
    }

    /// Ждёт ли экран подтверждения старта (затвор «запускается», таймер стоит).
    pub(crate) const fn is_start_pending(&self) -> bool {
        !matches!(self.pending_start, PendingStart::None)
    }

    /// Насколько снимку можно верить, и запоминает его номер, если он новый.
    pub(crate) fn classify_snapshot(&mut self, snapshot: &VideoFactsSnapshot) -> SnapshotFreshness {
        if self.last_snapshot.is_some_and(|last| snapshot.sequence <= last) {
            return SnapshotFreshness::Outdated;
        }
        self.last_snapshot = Some(snapshot.sequence);
        match self.latest_shutter_command {
            Some(latest) if !snapshot.processed_through.covers(latest) => SnapshotFreshness::StaleForShutter,
            Some(_) | None => SnapshotFreshness::Fresh,
        }
    }

    /// Служба управления пропала: ждать нечего, номера больше не придут.
    pub(crate) fn forget_pending(&mut self) {
        self.pending_start = PendingStart::None;
        self.latest_shutter_command = None;
    }
}
