//! Тексты исходов стадий (временной слой и будущие): «сложен», «начат заново — почему», «отказ», сколько кадров в
//! памяти, нет ли модели шума у серии. Чистые функции без egui: окно и текст снимка (`--snapshot`) берут одни строки.

use denoise_model::{MemoryResetCause, RestartReason};
use lab_stages::{StageFrameOutcome, StageMemoryState, StageRestart};
use noise_model::NoModelReason;

use super::alignment_format::no_motion_text;
use super::format::{plural, source_title};
use crate::engine::api::EngineSnapshot;

/// Легенда вида «Сложилось кадров» (под кадром окна и в тексте снимка).
pub(super) const COUNT_MAP_LEGEND: &str = "Сложилось кадров: чёрный — 1 кадр (память здесь сброшена или только \
     начата), белый — предел накопления стадии, серый — между ними (линейно по числу кадров); красный — насыщенные \
     отсчёты; тёмно-синий — памяти нет.";

/// Исход кадра стадии словами (`None` — стадия о кадрах не рассказывает).
pub(super) fn stage_outcome_text(outcome: &StageFrameOutcome) -> Option<String> {
    Some(match outcome {
        StageFrameOutcome::NotReported => return None,
        StageFrameOutcome::NoFrameYet => "кадров ещё не было".to_owned(),
        StageFrameOutcome::Folded { skipped_frames: 0 } => "кадр сложен с памятью".to_owned(),
        StageFrameOutcome::Folded { skipped_frames } => format!(
            "кадр сложен с памятью через пропуск записи ({skipped_frames} {})",
            plural(*skipped_frames, "кадр", "кадра", "кадров")
        ),
        StageFrameOutcome::Restarted(StageRestart::Memory(reason)) => {
            format!("память начата заново: {}", restart_reason_text(reason))
        }
        StageFrameOutcome::Restarted(StageRestart::FactsGap(reason)) => format!("память начата заново: {reason}"),
        StageFrameOutcome::Applied { detail } => format!("применена: {detail}"),
        StageFrameOutcome::Bypassed { reason } => format!("пропущена: {reason}"),
        StageFrameOutcome::Refused { reason } => format!("кадр не записан стадией: {reason}"),
        StageFrameOutcome::Failed => "запись кадра не удалась — следующий кадр начнёт память заново".to_owned(),
    })
}

/// Причина учёта памяти словами.
pub(super) fn restart_reason_text(reason: &RestartReason) -> String {
    match reason {
        RestartReason::FirstFrame => {
            "первый кадр — инициализация памяти (до = после; перейдите на кадр 2+ или нажмите Пробел)".to_owned()
        }
        RestartReason::Requested(cause) => format!("сброс — {}", reset_cause_text(*cause)),
        RestartReason::StreamChanged => "другой поток камеры".to_owned(),
        RestartReason::OutOfOrder { memory, frame } => {
            format!("кадр {} не после памяти (память до кадра {})", frame.0, memory.0)
        }
        RestartReason::NoNoiseModel(reason) => format!("нет модели шума — {}", no_noise_model_text(reason)),
        RestartReason::ExposureUnreported => "у кадра или памяти нет выдержки или ISO".to_owned(),
        RestartReason::MotionUnavailable(reason) => format!("движение камеры не известно — {}", no_motion_text(reason)),
        RestartReason::MotionUnreliable {
            expected_error,
            tolerance,
        } => format!(
            "совмещение ненадёжно — модуль движения ошибается до {:.2} px, допуск {:.2} px",
            expected_error.pixels(),
            tolerance.pixels()
        ),
    }
}

fn reset_cause_text(cause: MemoryResetCause) -> &'static str {
    match cause {
        MemoryResetCause::Seek => "перемотка",
        MemoryResetCause::Reenabled => "стадия включена заново",
        MemoryResetCause::LensChanged => "смена объектива",
        MemoryResetCause::ModeChanged => "смена режима",
        MemoryResetCause::StreamRestarted => "поток перезапущен",
        MemoryResetCause::ReturnedFromBackground => "возврат из фона",
        MemoryResetCause::SurfaceLost => "поверхность пересоздана",
        MemoryResetCause::ProcessingFailed => "прошлый кадр не записан",
        MemoryResetCause::Explicit => "по просьбе",
        // Начало RAW-сцены (sim-04, E99): память начинается заново перед первым кадром сцены.
        MemoryResetCause::SceneStart => "начало сцены",
    }
}

fn no_noise_model_text(reason: &NoModelReason) -> String {
    match reason {
        NoModelReason::ProfileAbsent => "в кадре нет профиля шума телефона".to_owned(),
        NoModelReason::ProfileRejected(rejection) => {
            format!("профиль шума телефона отвергнут ({rejection:?})")
        }
        NoModelReason::CameraNotInTable => "камеры нет в таблице шума".to_owned(),
        NoModelReason::IsoOutsideTable { min, max } => format!("ISO кадра вне таблицы ({min}…{max})"),
    }
}

/// Подпись стадии по её имени из встроенного реестра (нет такой — имя как есть).
pub(super) fn builtin_stage_title(stage: &str) -> String {
    lab_stages::StageRegistry::builtin()
        .find(stage)
        .map_or_else(|| stage.to_owned(), |factory| factory.descriptor.title.to_owned())
}

/// Строки «стадии наборов» для окна и снимка: исход последнего кадра и сколько кадров в памяти, плюс причина, если у
/// серии нет модели шума.
pub(super) fn stage_report_lines(snapshot: &EngineSnapshot, stage_title: impl Fn(&str) -> String) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(problem) = &snapshot.noise_model_problem {
        lines.push(format!("Модель шума для стадий: нет — {problem}"));
    }
    for (source, stage, outcome) in &snapshot.stage_outcomes {
        let Some(outcome_text) = stage_outcome_text(outcome) else {
            continue;
        };
        let held = snapshot
            .memory
            .iter()
            .find(|(memory_source, memory_stage, _)| memory_source == source && memory_stage == stage)
            .map(|(_, _, state)| *state);
        let held_text = match held {
            Some(StageMemoryState::Holding { frames }) => {
                format!("; в памяти {frames} {}", plural(frames, "кадр", "кадра", "кадров"))
            }
            Some(StageMemoryState::Empty) => "; память пуста".to_owned(),
            Some(StageMemoryState::Stateless) | None => String::new(),
        };
        lines.push(format!(
            "{} · {}: {outcome_text}{held_text}",
            source_title(*source),
            stage_title(stage.0)
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use camera_contract::frame_passport::FrameSequence;
    use camera_motion::NoMotionReason;
    use lab_stages::{StageId, StageMemoryState};

    use super::*;
    use crate::engine::api::SideSource;

    #[test]
    fn every_outcome_reads_as_words_with_its_reason() {
        assert_eq!(stage_outcome_text(&StageFrameOutcome::NotReported), None);
        assert_eq!(
            stage_outcome_text(&StageFrameOutcome::Folded { skipped_frames: 0 }).as_deref(),
            Some("кадр сложен с памятью")
        );
        assert_eq!(
            stage_outcome_text(&StageFrameOutcome::Folded { skipped_frames: 2 }).as_deref(),
            Some("кадр сложен с памятью через пропуск записи (2 кадра)")
        );
        let iso = StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::NoNoiseModel(
            NoModelReason::IsoOutsideTable { min: 100, max: 6400 },
        )));
        assert_eq!(
            stage_outcome_text(&iso).as_deref(),
            Some("память начата заново: нет модели шума — ISO кадра вне таблицы (100…6400)")
        );
        let seek = StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::Requested(MemoryResetCause::Seek)));
        assert_eq!(
            stage_outcome_text(&seek).as_deref(),
            Some("память начата заново: сброс — перемотка")
        );
        let motion = StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::MotionUnavailable(
            NoMotionReason::DifferentStream,
        )));
        assert!(
            stage_outcome_text(&motion).unwrap().contains("разных потоков"),
            "{motion:?}"
        );
        let unreliable = StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::MotionUnreliable {
            expected_error: camera_motion::PixelDistance(3.456),
            tolerance: denoise_model::AlignmentTolerance::DEFAULT,
        }));
        assert_eq!(
            stage_outcome_text(&unreliable).as_deref(),
            Some("память начата заново: совмещение ненадёжно — модуль движения ошибается до 3.46 px, допуск 0.60 px")
        );
        let order = RestartReason::OutOfOrder {
            memory: FrameSequence(9),
            frame: FrameSequence(4),
        };
        assert_eq!(
            restart_reason_text(&order),
            "кадр 4 не после памяти (память до кадра 9)"
        );
        let gap = StageFrameOutcome::Restarted(StageRestart::FactsGap("нет модели шума — у кадра нет ISO".to_owned()));
        assert_eq!(
            stage_outcome_text(&gap).as_deref(),
            Some("память начата заново: нет модели шума — у кадра нет ISO")
        );
    }

    #[test]
    fn report_lines_join_outcome_with_frames_held_and_name_the_noise_problem() {
        let stage = StageId("temporal_noise_check");
        let snapshot = EngineSnapshot {
            stage_outcomes: vec![
                (SideSource::SetA, stage, StageFrameOutcome::Folded { skipped_frames: 0 }),
                (
                    SideSource::SetA,
                    StageId("teaching_echo"),
                    StageFrameOutcome::NotReported,
                ),
            ],
            memory: vec![(SideSource::SetA, stage, StageMemoryState::Holding { frames: 12 })],
            noise_model_problem: Some("таблица шума /x не прочитана".to_owned()),
            ..EngineSnapshot::default()
        };
        let lines = stage_report_lines(&snapshot, |id| format!("«{id}»"));
        assert_eq!(
            lines,
            vec![
                "Модель шума для стадий: нет — таблица шума /x не прочитана".to_owned(),
                "Набор A · «temporal_noise_check»: кадр сложен с памятью; в памяти 12 кадров".to_owned(),
            ]
        );
    }
}
