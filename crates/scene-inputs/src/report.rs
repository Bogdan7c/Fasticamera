//! Человекочитаемый отчёт о входах сцены для приёмки: что в сцене, что в журнале и где каждое действие человека.
//!
//! Модуль только форматирует: читает сцену через [`SceneInputs`] и возвращает текст и вердикт. Печать и код выхода —
//! в бинаре `scene-inputs-report`.

use std::fmt::Write as _;

use frame_journal::input_reader::PaceRecords;
use frame_journal::record::{InputCause, InputKind};

use crate::brief::{FramePhase, SceneClosure, WarmUpBoundary};
use crate::input_view::{FrameKeySource, cause_of, is_human_action, kind_label};
use crate::journal_state::{AvailableInputs, JournalAbsence, JournalInputsState};
use crate::placement::{InputPlacement, PlacedInput, SequenceCheck};
use crate::scene_inputs::SceneInputs;
use raw_series::scene::SealCheck;

/// Можно ли опираться на сцену и её журнал как на входы порта.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportVerdict {
    /// Сцена читается, журнал либо прочитан, либо честно отсутствует или старой схемы (это читаемые состояния).
    Readable,
    /// Сцена или журнал прочитать нельзя: входы порту отдавать нельзя.
    Problem,
}

/// Готовый отчёт.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub text: String,
    pub verdict: ReportVerdict,
}

/// Виды, которые отчёт только считает, а не перечисляет: их на кадр и потребителя по записи, список бесполезен.
const COUNTED_ONLY: [InputKind; 2] = [InputKind::SettingsChange, InputKind::SettingsState];

/// Собирает отчёт о сцене.
pub fn build_report(scene: &SceneInputs) -> Report {
    let mut text = String::new();
    let mut verdict = ReportVerdict::Readable;
    write_scene_section(&mut text, scene);
    write_config_section(&mut text, scene, &mut verdict);
    write_journal_section(&mut text, scene, &mut verdict);
    Report { text, verdict }
}

// Запись в `String` не бывает неудачной; `write!` возвращает `Result` только из-за общего трейта.
macro_rules! line {
    ($text:expr, $($arg:tt)*) => {{
        let _ = writeln!($text, $($arg)*);
    }};
}

fn write_scene_section(text: &mut String, scene: &SceneInputs) {
    let brief = scene.brief();
    line!(text, "Сцена: {}", brief.scene_id);
    line!(
        text,
        "Формат: версия {}; ревизия сборки: {}; {}",
        brief.format_version,
        brief.build_revision.as_deref().unwrap_or("не названа"),
        closure_text(brief.closure)
    );
    for stream in &brief.streams {
        match scene.frame_count(*stream) {
            Ok(count) => line!(text, "Поток {stream}: {count} кадров"),
            Err(error) => line!(text, "Поток {stream}: не прочитан ({error})"),
        }
    }
    line!(text, "Камеры с описанием: {}", join_or_none(&brief.described_cameras));
    line!(text, "Разгон: {}", warm_up_text(&brief.warm_up));
}

fn write_config_section(text: &mut String, scene: &SceneInputs, verdict: &mut ReportVerdict) {
    let parts = scene.config_parts();
    line!(text, "Части конфигурации ({}):", parts.len());
    for part in parts {
        match scene.config_text(&part) {
            Ok(Some(config)) => line!(
                text,
                "  {part}: {} байт, {}",
                config.bytes.len(),
                seal_text(config.check)
            ),
            Ok(None) => line!(text, "  {part}: в списке есть, а файла нет"),
            Err(error) => {
                line!(text, "  {part}: НЕ ЧИТАЕТСЯ ({error})");
                *verdict = ReportVerdict::Problem;
            }
        }
    }
}

fn write_journal_section(text: &mut String, scene: &SceneInputs, verdict: &mut ReportVerdict) {
    match scene.journal() {
        JournalInputsState::Available(inputs) => {
            write_available_summary(text, inputs);
            match scene.placed_inputs() {
                Ok(placed) => write_placed_inputs(text, &placed),
                Err(error) => {
                    line!(text, "Размещение входов среди кадров НЕ ВЫПОЛНЕНО: {error}");
                    *verdict = ReportVerdict::Problem;
                }
            }
        }
        JournalInputsState::PredatesInputs { schema, file_check } => line!(
            text,
            "Журнал: схема {schema}, записей-входов в нём нет ({}); кадры, датчики и снимки сцены читаются",
            seal_text(*file_check)
        ),
        JournalInputsState::Absent(reason) => line!(text, "Журнала нет: {}", absence_text(reason)),
        JournalInputsState::Unreadable(problem) => {
            line!(text, "Журнал НЕ ЧИТАЕТСЯ: {problem}");
            *verdict = ReportVerdict::Problem;
        }
    }
}

fn write_available_summary(text: &mut String, inputs: &AvailableInputs) {
    line!(
        text,
        "Журнал: схема {}, {}; входов: {}",
        inputs.schema,
        seal_text(inputs.file_check),
        inputs.lines.len()
    );
    // Без этой строки нули ниже у старой сборки выглядели бы как «потерь и ответов не было».
    match inputs.pace_records {
        PaceRecords::Written { version } => line!(text, "Набор «время железа»: {version}"),
        PaceRecords::NotWritten => line!(text, "Набор «время железа»: сборка его не писала"),
    }
    let counts = inputs.counts_by_kind();
    for (label, count) in &counts {
        line!(text, "  {label}: {count}");
    }
    if inputs.ordinal_gaps.is_empty() {
        line!(text, "Дыры в номерах n: нет");
    } else {
        for gap in &inputs.ordinal_gaps {
            line!(
                text,
                "Дыра в номерах n: {}..{} (потеряно записей: {})",
                gap.first_missing,
                gap.last_missing,
                gap.missing_count()
            );
        }
    }
    line!(
        text,
        "Нечитаемых строк: {}; хвост файла оборван: {}",
        inputs.unreadable_lines,
        if inputs.truncated_tail { "да" } else { "нет" }
    );
    let pace_kinds = [
        InputKind::SensorDelivery,
        InputKind::AnswersTaken,
        InputKind::WhiteExchange,
        InputKind::QueueOverflow,
        InputKind::ScreenColor,
    ];
    for kind in COUNTED_ONLY.iter().chain(&pace_kinds) {
        let label = kind_label(*kind);
        line!(text, "Записей {label}: {}", counts.get(label).copied().unwrap_or(0));
    }
}

fn write_placed_inputs(text: &mut String, placed: &[PlacedInput]) {
    line!(text, "Действия человека (каждое с кадром):");
    let actions = placed.iter().filter(|input| is_reported_action(input));
    let mut action_count = 0_u64;
    for input in actions {
        action_count += 1;
        line!(
            text,
            "  n={} {}: {}",
            input.line.n,
            kind_label(input.line.input.kind()),
            placement_text(&input.placement)
        );
    }
    if action_count == 0 {
        line!(text, "  нет");
    }
    line!(text, "Состояние в силе на начало файла журнала (journal_file_start):");
    let states = placed
        .iter()
        .filter(|input| cause_of(&input.line.input) == InputCause::JournalFileStart);
    let mut state_count = 0_u64;
    for input in states {
        state_count += 1;
        line!(
            text,
            "  n={} {}: {}",
            input.line.n,
            kind_label(input.line.input.kind()),
            placement_text(&input.placement)
        );
    }
    if state_count == 0 {
        line!(text, "  нет");
    }
}

/// Действие человека, которое отчёт перечисляет: случилось по команде, а не повторено в начале файла.
fn is_reported_action(input: &PlacedInput) -> bool {
    let kind = input.line.input.kind();
    is_human_action(kind) && !COUNTED_ONLY.contains(&kind) && cause_of(&input.line.input) == InputCause::Command
}

fn placement_text(placement: &InputPlacement) -> String {
    match placement {
        InputPlacement::OnFrame {
            frame,
            key_source,
            sequence_check,
        } => format!(
            "кадр {} #{} seq={} t={} нс, {} ({}{})",
            frame.stream,
            frame.index.0,
            frame.sequence.0,
            frame.sensor_timestamp.as_nanos(),
            phase_text(frame.phase),
            key_source_text(*key_source),
            sequence_check_text(*sequence_check)
        ),
        InputPlacement::BeforeFirstFrame => "до первого кадра".to_owned(),
        InputPlacement::BetweenFrames {
            key,
            key_source,
            previous,
            next,
        } => format!(
            "кадра с ключом нет в сцене (t={} нс, seq={:?}; {}), по метке — между {} #{} и {} #{}: действует с {} #{}",
            key.sensor_ns,
            key.seq,
            key_source_text(*key_source),
            previous.stream,
            previous.index.0,
            next.stream,
            next.index.0,
            next.stream,
            next.index.0
        ),
        InputPlacement::FrameNotInScene { key, key_source } => format!(
            "кадра нет в сцене (ключ: t={} нс, seq={:?}; {})",
            key.sensor_ns,
            key.seq,
            key_source_text(*key_source)
        ),
    }
}

fn closure_text(closure: SceneClosure) -> &'static str {
    match closure {
        SceneClosure::Closed => "сцена закрыта",
        SceneClosure::NotClosed => "сцена НЕ закрыта (оборвана)",
        SceneClosure::LegacySeries => "серия версии 1",
    }
}

fn warm_up_text(warm_up: &WarmUpBoundary) -> String {
    match warm_up {
        WarmUpBoundary::Unknown { planned_nanos } => {
            format!("конец неизвестен (план: {} нс)", optional_nanos(*planned_nanos))
        }
        WarmUpBoundary::EndsAt {
            planned_nanos,
            first_useful_frame,
        } => format!(
            "кончается на кадре {} seq={} t={} нс (план: {planned_nanos} нс)",
            first_useful_frame.stream,
            first_useful_frame.sequence.0,
            first_useful_frame.sensor_timestamp.as_nanos()
        ),
        WarmUpBoundary::NeverEnds { planned_nanos } => {
            format!("не кончился, вся сцена — разгон (план: {planned_nanos} нс)")
        }
    }
}

fn optional_nanos(nanos: Option<u64>) -> String {
    nanos.map_or_else(|| "не сохранён".to_owned(), |value| value.to_string())
}

fn phase_text(phase: FramePhase) -> &'static str {
    match phase {
        FramePhase::WarmUp => "разгон",
        FramePhase::Useful => "полезная часть",
        FramePhase::NotSplit => "разгон не размечен",
    }
}

fn key_source_text(source: FrameKeySource) -> String {
    match source {
        FrameKeySource::OwnersAnchor => "кадр назвал владелец".to_owned(),
        FrameKeySource::RecordItself => "запись про сам кадр".to_owned(),
        FrameKeySource::PrecedingCameraFrame { camera_frame_n } => {
            format!("по порядку, после camera_frame n={camera_frame_n}")
        }
    }
}

fn sequence_check_text(check: SequenceCheck) -> String {
    match check {
        SequenceCheck::Agrees | SequenceCheck::NotNamed => String::new(),
        SequenceCheck::Differs { named } => format!("; номер в журнале {named} расходится с кадром сцены"),
    }
}

fn seal_text(check: SealCheck) -> &'static str {
    match check {
        SealCheck::Verified => "сверено с печатью манифеста",
        SealCheck::NotSealedSceneUnclosed => "НЕ сверено: сцена не закрыта, печати нет",
    }
}

fn absence_text(reason: &JournalAbsence) -> String {
    match reason {
        JournalAbsence::NotLinkedAtClosing { reason } => format!("приложение записало при закрытии: {reason}"),
        JournalAbsence::NoFileInSceneDirectory => "сцена оборвана, файла журнала в каталоге нет".to_owned(),
        JournalAbsence::LegacySeriesHasNoJournal => "серия версии 1 журнала не имеет".to_owned(),
    }
}

fn join_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "нет".to_owned()
    } else {
        items.join(", ")
    }
}
