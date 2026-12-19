//! Поток камеры при взводе видео и тумблер «RAW Scene»: если поток уже нужного режима, но собран без чтения кадров
//! процессором (тумблер включили, а настройки ещё не закрывались, или закрытие не успело), взвод пересобирает поток
//! под тумблер. Иначе кнопка записи снимала бы обычное видео вместо сцены.
//!
//! Тумблер выключен или поток собран как надо — этот модуль ничего не делает и ничего не стоит.

use std::sync::Arc;

use super::arming_pool::StreamChange;
use crate::scene_platform::{EnsureOutcome, RawSceneStreamPort, ReconcileOutcome};

const LOG_TARGET: &str = "fasticamera::video_arming";

/// Связь взвода с потоками кадров сцены. Пустая — сборка без службы сцены.
#[derive(Clone, Default)]
pub(super) struct SceneStreamGate {
    port: Option<Arc<dyn RawSceneStreamPort>>,
}

impl SceneStreamGate {
    pub(super) fn connect(&mut self, port: Arc<dyn RawSceneStreamPort>) {
        self.port = Some(port);
    }

    /// Сцена кончилась: сверяет поток с тумблером и, если он собран иначе, просит пересборку, не дожидаясь её.
    pub(super) fn settle_after_scene(&self) {
        let Some(port) = &self.port else { return };
        match port.reconcile() {
            ReconcileOutcome::AlreadyMatches | ReconcileOutcome::RestartRequested => {}
            // Следующая сцена откажет в старте понятной причиной, а взвод или закрытие настроек сверит поток снова.
            ReconcileOutcome::RestartNotPossible(refused) => {
                tracing::warn!(target: LOG_TARGET, ?refused, "поток камеры после сцены не пересобран под тумблер RAW Scene");
            }
        }
    }

    /// Что стало с потоком, режим которого взвод уже признал нужным.
    pub(super) fn settle_matching_stream(&self) -> StreamChange {
        let Some(port) = &self.port else {
            return StreamChange::KeptAsIs;
        };
        match port.ensure_matches() {
            EnsureOutcome::AlreadyMatches => StreamChange::KeptAsIs,
            // Поток начат заново: потребность пула, поставленная взводом до этого, вступила в силу.
            EnsureOutcome::Rebuilt => StreamChange::Restarted,
            // Взвод не падает: сцену, которую поток не держит, служба откажет сама понятным отказом.
            failed @ (EnsureOutcome::NotRestarted(_) | EnsureOutcome::TimedOut) => {
                tracing::warn!(target: LOG_TARGET, ?failed, "поток камеры не пересобран под тумблер RAW Scene при взводе");
                StreamChange::KeptAsIs
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use settings_contract::RawSceneSwitch;

    use super::*;
    use crate::scene_platform::RestartRequest;

    struct ScriptedPort(EnsureOutcome, Mutex<usize>);

    impl RawSceneStreamPort for ScriptedPort {
        fn set_wanted(&self, _switch: RawSceneSwitch) {}
        fn reconcile(&self) -> ReconcileOutcome {
            ReconcileOutcome::AlreadyMatches
        }
        fn ensure_matches(&self) -> EnsureOutcome {
            *self.1.lock().expect("замок") += 1;
            self.0
        }
    }

    fn gate_with(outcome: EnsureOutcome) -> (SceneStreamGate, Arc<ScriptedPort>) {
        let port = Arc::new(ScriptedPort(outcome, Mutex::new(0)));
        let mut gate = SceneStreamGate::default();
        gate.connect(port.clone());
        (gate, port)
    }

    #[test]
    fn a_rebuilt_stream_counts_as_restarted_and_everything_else_as_kept() {
        let cases = [
            (EnsureOutcome::AlreadyMatches, StreamChange::KeptAsIs),
            (EnsureOutcome::Rebuilt, StreamChange::Restarted),
            (EnsureOutcome::TimedOut, StreamChange::KeptAsIs),
            (
                EnsureOutcome::NotRestarted(RestartRequest::EngineGone),
                StreamChange::KeptAsIs,
            ),
        ];
        for (outcome, expected) in cases {
            let (gate, port) = gate_with(outcome);
            assert_eq!(gate.settle_matching_stream(), expected, "{outcome:?}");
            assert_eq!(*port.1.lock().expect("замок"), 1, "порт спрошен один раз");
        }
    }

    #[test]
    fn a_gate_without_a_port_changes_nothing() {
        assert_eq!(
            SceneStreamGate::default().settle_matching_stream(),
            StreamChange::KeptAsIs
        );
    }
}
