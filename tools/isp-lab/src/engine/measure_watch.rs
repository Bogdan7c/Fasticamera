//! Наблюдатель за очередью команд во время работы «посчитать меры»: решает, какие команды прерывают работу, и
//! показывает окну ход.
//!
//! Работа идёт в потоке движка кадр за кадром и между кадрами смотрит в очередь команд. Команды не теряются:
//! всё, что пришло за время работы, откладывается и выполняется после неё в том же порядке. Прерывают работу только
//! команды, которые меняют то, что меряется (серия, набор A, путь, память стадий, проигрывание), и сама просьба
//! остановиться. Движение мыши, размер окна, вид и приборы работу не трогают: они приходят на каждый кадр окна.

use std::sync::mpsc::Receiver;

use super::api::{EngineCommand, SettingsSlot};
use super::measure_api::{MeasureProgress, MeasuresState};
use super::measure_job::MeasureControl;
use super::{RepaintRequest, SharedSnapshot};

/// Прерывает ли команда работу над мерами.
pub(crate) fn cancels_measures(command: &EngineCommand) -> bool {
    match command {
        EngineCommand::OpenSeries(_)
        | EngineCommand::Playback(_)
        | EngineCommand::SetPath(_)
        | EngineCommand::ResetMemory
        | EngineCommand::StartMeasures(_)
        | EngineCommand::CancelMeasures
        | EngineCommand::Shutdown => true,
        // Набор A — то, что меряется; набор B на меры не влияет.
        EngineCommand::SetSettings { slot, .. } | EngineCommand::SetDemosaic { slot, .. } => *slot == SettingsSlot::A,
        EngineCommand::SetComparison(_)
        | EngineCommand::SetViewport(_)
        | EngineCommand::SetView(_)
        | EngineCommand::SetProbe(_)
        | EngineCommand::SetRemovedGain(_)
        | EngineCommand::SetScopes(_) => false,
    }
}

/// Наблюдатель: читает очередь команд, откладывает их и публикует ход работы.
pub(crate) struct InboxWatcher<'a> {
    inbox: &'a Receiver<EngineCommand>,
    snapshot: &'a SharedSnapshot,
    repaint: &'a RepaintRequest,
    deferred: Vec<EngineCommand>,
    stop_requested: bool,
}

impl<'a> InboxWatcher<'a> {
    /// Наблюдатель над очередью `inbox`. `already_received` — команды, которые движок успел взять из очереди до
    /// начала работы (они стоят после команды запуска): их тоже надо учесть, иначе «стоп», присланный сразу за
    /// «пуском», дождался бы конца работы.
    pub(crate) fn new(
        inbox: &'a Receiver<EngineCommand>,
        snapshot: &'a SharedSnapshot,
        repaint: &'a RepaintRequest,
        already_received: Vec<EngineCommand>,
    ) -> Self {
        let stop_requested = already_received.iter().any(cancels_measures);
        Self {
            inbox,
            snapshot,
            repaint,
            deferred: already_received,
            stop_requested,
        }
    }

    /// Команды, пришедшие за время работы, в порядке прихода: выполнить после работы.
    pub(crate) fn into_deferred(self) -> Vec<EngineCommand> {
        self.deferred
    }

    /// Забирает пришедшие команды: откладывает все, а если среди них есть прерывающая — запоминает «стоп».
    fn drain_inbox(&mut self) {
        for command in self.inbox.try_iter() {
            if cancels_measures(&command) {
                self.stop_requested = true;
            }
            self.deferred.push(command);
        }
    }
}

impl MeasureControl for InboxWatcher<'_> {
    fn should_stop(&mut self) -> bool {
        self.drain_inbox();
        self.stop_requested
    }

    fn report(&mut self, progress: MeasureProgress) {
        self.snapshot
            .update(|state| state.measures = MeasuresState::Running(progress));
        (self.repaint)();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::engine::api::{Comparison, ScopesTarget, SideSource};
    use crate::engine::measure_api::{MeasurePhase, MeasureRequest};
    use crate::playback::PlaybackCommand;
    use crate::removed_gain::RemovedGain;
    use crate::view::PixelExtent;

    #[test]
    fn only_commands_that_change_what_is_measured_cancel_the_work() {
        let settings = lab_stages::SettingsSet::defaults(&lab_stages::StageRegistry::builtin());
        let cancelling = [
            EngineCommand::OpenSeries("series".into()),
            EngineCommand::Playback(PlaybackCommand::Play),
            EngineCommand::SetPath(crate::engine::api::IspPath::Viewfinder),
            EngineCommand::ResetMemory,
            EngineCommand::CancelMeasures,
            EngineCommand::StartMeasures(MeasureRequest::default()),
            EngineCommand::Shutdown,
            EngineCommand::SetSettings {
                slot: SettingsSlot::A,
                settings: settings.clone(),
            },
        ];
        for command in &cancelling {
            assert!(cancels_measures(command), "{command:?} должна прерывать работу");
        }
        let harmless = [
            EngineCommand::SetComparison(Comparison::before_after()),
            EngineCommand::SetViewport(PixelExtent { width: 10, height: 10 }),
            EngineCommand::SetProbe(Some([1, 2])),
            EngineCommand::SetRemovedGain(RemovedGain::default()),
            EngineCommand::SetScopes(ScopesTarget::Side(SideSource::SetA)),
            EngineCommand::SetSettings {
                slot: SettingsSlot::B,
                settings,
            },
        ];
        for command in &harmless {
            assert!(!cancels_measures(command), "{command:?} не должна прерывать работу");
        }
    }

    #[test]
    fn commands_taken_from_the_queue_before_the_work_started_still_cancel_it_and_keep_their_place() {
        let (_sender, inbox) = channel();
        let snapshot = SharedSnapshot::default();
        let repaint: RepaintRequest = Box::new(|| {});
        let early = vec![EngineCommand::SetProbe(None), EngineCommand::CancelMeasures];
        let mut watcher = InboxWatcher::new(&inbox, &snapshot, &repaint, early);
        assert!(watcher.should_stop(), "«стоп» сразу за «пуском» не учтён");
        let deferred = watcher.into_deferred();
        assert!(matches!(
            deferred.as_slice(),
            [EngineCommand::SetProbe(None), EngineCommand::CancelMeasures]
        ));
    }

    #[test]
    fn mouse_commands_are_kept_in_order_without_stopping_and_a_cancelling_one_stops_and_is_kept_too() {
        let (sender, inbox) = channel();
        let snapshot = SharedSnapshot::default();
        let repaints = Arc::new(Mutex::new(0_u32));
        let counter = Arc::clone(&repaints);
        let repaint: RepaintRequest = Box::new(move || *counter.lock().unwrap() += 1);
        let mut watcher = InboxWatcher::new(&inbox, &snapshot, &repaint, Vec::new());

        sender.send(EngineCommand::SetProbe(Some([3, 4]))).unwrap();
        assert!(!watcher.should_stop(), "движение мыши остановило работу");
        sender.send(EngineCommand::SetProbe(None)).unwrap();
        sender.send(EngineCommand::CancelMeasures).unwrap();
        sender.send(EngineCommand::SetProbe(Some([9, 9]))).unwrap();
        assert!(watcher.should_stop());
        let progress = MeasureProgress {
            phase: MeasurePhase::Reference,
            done: 2,
            total: 6,
        };
        watcher.report(progress);
        assert!(matches!(snapshot.read().measures, MeasuresState::Running(p) if p == progress));
        assert_eq!(*repaints.lock().unwrap(), 1, "окно не разбужено");
        let deferred = watcher.into_deferred();
        assert!(
            matches!(
                deferred.as_slice(),
                [
                    EngineCommand::SetProbe(Some([3, 4])),
                    EngineCommand::SetProbe(None),
                    EngineCommand::CancelMeasures,
                    EngineCommand::SetProbe(Some([9, 9])),
                ]
            ),
            "{deferred:?}"
        );
    }
}
