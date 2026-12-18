//! Перевод состояния рекордера сцены в слова экрана: факты идущей сцены, причина конца и готовность к старту.
//!
//! Экран только показывает то, что ему сообщили (FR85): этап («не готово» или «идёт»), полезный остаток и причину
//! конца. Чистые функции без ввода-вывода — их проверяют таблицами.

use std::time::Duration;

use camera_screen::{RawSceneEndReason, RawSceneFacts, RawScenePhase};
use raw_series::scene::SceneEnding;
use raw_series_recorder::{NominalStream, ScenePhase, SceneRecorderConfig, SceneSnapshot, nominal_useful_capacity};

use super::ports::FrameBudget;

/// Причина конца сцены на языке экрана. Явный `match` без `_`: новая причина рекордера без решения о баннере не
/// соберётся.
pub fn end_reason_of(ending: &SceneEnding) -> RawSceneEndReason {
    match ending {
        SceneEnding::Stopped => RawSceneEndReason::Stopped,
        SceneEnding::SizeLimit => RawSceneEndReason::SizeLimit,
        SceneEnding::OutOfSpace => RawSceneEndReason::OutOfSpace,
        SceneEnding::RecorderLost { .. } => RawSceneEndReason::RecorderLost,
        SceneEnding::WriteFailed { .. } => RawSceneEndReason::WriteFailed,
        SceneEnding::CameraInterrupted { .. } => RawSceneEndReason::CameraInterrupted,
        SceneEnding::AppBackgrounded => RawSceneEndReason::AppPaused,
    }
}

/// Факты идущей сцены по снимку рекордера. `warm_up` — полная длина разгона (до первого кадра рекордер её не
/// знает по меткам кадров, а экрану нужно «осталось»).
pub fn facts_of(snapshot: &SceneSnapshot, warm_up: Duration) -> RawSceneFacts {
    let phase = match snapshot.phase {
        ScenePhase::AwaitingGate => RawScenePhase::WarmingUp {
            remaining_us: micros_of(warm_up),
        },
        ScenePhase::WarmingUp { remaining } => RawScenePhase::WarmingUp {
            remaining_us: micros_of(remaining),
        },
        // На паузе и в момент закрытия разгон либо кончился, либо его остаток не меняется: показываем «идёт».
        ScenePhase::Recording | ScenePhase::Paused | ScenePhase::Ended => RawScenePhase::Recording,
    };
    RawSceneFacts {
        phase,
        // Скорость потоков неизвестна — остаток неизвестен; экрану честнее показать 0, чем выдумать число.
        useful_remaining_us: snapshot.useful_remaining.map_or(0, micros_of),
    }
}

/// На сколько микросекунд полезной части хватит места и предела объёма при текущем режиме камеры; `None` — места
/// или скорости не знаем.
///
/// Формулу считает рекордер ([`nominal_useful_capacity`]): та же, по которой он проверяет место при подготовке
/// сцены. Здесь только перевод бюджета потоков платформы и единиц; показ «RAW · N s» ДО старта не расходится с
/// настоящим пределом.
pub fn useful_capacity_us(
    recorder: &SceneRecorderConfig,
    free_bytes: Option<u64>,
    budgets: &[FrameBudget],
) -> Option<u64> {
    let free_bytes = free_bytes?;
    let streams: Vec<NominalStream> = budgets
        .iter()
        .map(|budget| NominalStream {
            record_bytes_per_frame: budget.bytes_per_frame,
            frames_per_second: budget.frames_per_second,
        })
        .collect();
    nominal_useful_capacity(recorder, free_bytes, &streams).map(micros_of)
}

fn micros_of(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use camera_contract::capture_result::SensorTimestamp;
    use camera_contract::frame_passport::FrameSequence;
    use raw_series::scene::{SceneCapacity, SceneStream};
    use raw_series::{InterruptionCause, SkipReason};
    use raw_series_recorder::{GateStatus, RecorderCounters};

    use super::*;

    fn snapshot_in(phase: ScenePhase, useful_remaining: Option<Duration>) -> SceneSnapshot {
        SceneSnapshot {
            phase,
            gate: GateStatus::Closed,
            main: Default::default(),
            secondary: None,
            capacity: SceneCapacity {
                limit_bytes: 1,
                used_bytes: 0,
            },
            useful_remaining,
            warm_up_end: None,
            ending: None,
            counters: RecorderCounters::default(),
        }
    }

    #[test]
    fn every_recorder_ending_has_a_screen_reason() {
        let lost = SceneEnding::RecorderLost {
            stream: SceneStream::Main,
            sequence: Some(FrameSequence(5)),
            sensor_timestamp: Some(SensorTimestamp::from_nanos(1)),
            reason: SkipReason::QueueOverflow,
        };
        let table = [
            (SceneEnding::Stopped, RawSceneEndReason::Stopped),
            (SceneEnding::SizeLimit, RawSceneEndReason::SizeLimit),
            (SceneEnding::OutOfSpace, RawSceneEndReason::OutOfSpace),
            (lost, RawSceneEndReason::RecorderLost),
            (
                SceneEnding::WriteFailed { message: "x".into() },
                RawSceneEndReason::WriteFailed,
            ),
            (
                SceneEnding::CameraInterrupted {
                    cause: InterruptionCause::CameraDisconnected,
                },
                RawSceneEndReason::CameraInterrupted,
            ),
            (SceneEnding::AppBackgrounded, RawSceneEndReason::AppPaused),
        ];
        for (ending, expected) in table {
            assert_eq!(end_reason_of(&ending), expected, "{ending:?}");
        }
    }

    #[test]
    fn warm_up_shows_remaining_time_and_full_capacity() {
        let facts = facts_of(
            &snapshot_in(
                ScenePhase::WarmingUp {
                    remaining: Duration::from_millis(1_250),
                },
                Some(Duration::from_secs(19)),
            ),
            Duration::from_secs(3),
        );
        assert_eq!(
            facts.phase,
            RawScenePhase::WarmingUp {
                remaining_us: 1_250_000
            }
        );
        assert_eq!(facts.useful_remaining_us, 19_000_000);
    }

    #[test]
    fn before_the_first_frame_the_whole_warm_up_is_remaining() {
        let facts = facts_of(&snapshot_in(ScenePhase::AwaitingGate, None), Duration::from_secs(3));
        assert_eq!(
            facts.phase,
            RawScenePhase::WarmingUp {
                remaining_us: 3_000_000
            }
        );
        assert_eq!(
            facts.useful_remaining_us, 0,
            "скорость неизвестна — не выдумываем остаток"
        );
    }

    #[test]
    fn recording_and_paused_both_read_as_recording() {
        for phase in [ScenePhase::Recording, ScenePhase::Paused, ScenePhase::Ended] {
            let facts = facts_of(
                &snapshot_in(phase, Some(Duration::from_secs(4))),
                Duration::from_secs(3),
            );
            assert_eq!(facts.phase, RawScenePhase::Recording);
            assert_eq!(facts.useful_remaining_us, 4_000_000);
        }
    }

    #[test]
    fn capacity_is_limited_by_the_scene_limit_when_space_is_plentiful() {
        let recorder = SceneRecorderConfig::default();
        // 15,7 МБ × 60 = 942 МБ/с; предел 18 ГБ → ≈ 19,1 с; минус разгон 3 с.
        let budget = FrameBudget {
            bytes_per_frame: 15_728_640,
            frames_per_second: 60,
        };
        let capacity = useful_capacity_us(&recorder, Some(100_000_000_000), &[budget]).expect("ёмкость");
        let expected = 18_000_000_000_u128 * 1_000_000 / (15_728_640_u128 * 60) - 3_000_000;
        assert_eq!(u128::from(capacity), expected);
    }

    #[test]
    fn capacity_is_limited_by_free_space_minus_the_reserve() {
        let recorder = SceneRecorderConfig::default();
        let budget = FrameBudget {
            bytes_per_frame: 1_000_000,
            frames_per_second: 10,
        };
        let free = recorder.free_space_reserve_bytes + 50_000_000;
        // 50 МБ при 10 МБ/с — 5 с, минус разгон 3 с.
        assert_eq!(useful_capacity_us(&recorder, Some(free), &[budget]), Some(2_000_000));
    }

    #[test]
    fn capacity_adds_the_second_stream_and_is_unknown_without_data() {
        let recorder = SceneRecorderConfig::default();
        let budget = FrameBudget {
            bytes_per_frame: 1_000_000,
            frames_per_second: 10,
        };
        let free = recorder.free_space_reserve_bytes + 60_000_000;
        assert_eq!(
            useful_capacity_us(&recorder, Some(free), &[budget, budget]),
            Some(0),
            "два потока по 10 МБ/с: 60 МБ — это 3 с, а разгон их съедает"
        );
        assert_eq!(useful_capacity_us(&recorder, None, &[budget]), None);
        assert_eq!(useful_capacity_us(&recorder, Some(free), &[]), None);
    }
}
