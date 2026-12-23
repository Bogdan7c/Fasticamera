//! Таблица сверки для человека. Только форматирование.

use std::fmt::Write as _;

use super::model_rule::{ModelRuleReport, Threshold};
use super::references::{ChannelReport, ReferenceStatus, ReferencesReport, ReferencesVerdict};
use super::report::{Gap, Outcome, ReconcileReport, Side, SystemReport, SystemVerdict};

/// Самое длинное значение в таблице: списки и объекты обрезаются, целиком они в JSON.
const VALUE_WIDTH: usize = 40;

/// Таблица по системам и оговорки под ней.
pub fn text_table(report: &ReconcileReport) -> String {
    let mut text = String::new();
    let boundary = report
        .warm_up_boundary
        .map_or_else(|| "полезной части нет".to_owned(), |frame| format!("с кадра {frame}"));
    // Запись в `String` не отказывает: результаты `writeln!` ничего не теряют.
    let _ = writeln!(
        text,
        "Сверка с телефоном: кадров сцены {}, подано прогоном {}, разгон кончается {boundary}",
        report.scene_frames, report.paired_frames
    );
    if !report.excluded_systems.is_empty() {
        let _ = writeln!(
            text,
            "  ! сверка сужена флагом --systems, не сверяются: {}",
            report.excluded_systems.join(", ")
        );
    }
    for note in &report.notes {
        let _ = writeln!(text, "  ! {note}");
    }
    let _ = writeln!(
        text,
        "\n{:<24} {:<22} {:>6} {:>8} {:>8} {:>11}  худшее поле: телефон | порт | допуск",
        "система", "вердикт", "кадров", "сошлась", "первый", "разошлись"
    );
    for system in &report.systems {
        let _ = writeln!(text, "{}", row(system));
    }
    let _ = writeln!(text, "\nразошлись: после разгона+внутри разгона");
    for system in &report.systems {
        if system.verdict == SystemVerdict::NotRun {
            let _ = writeln!(text, "  {}: стадия не работала ни на одной стороне", system.system);
        }
    }
    write_model_rule(&mut text, &report.model_rule);
    for system in &report.systems {
        for line in details(system) {
            let _ = writeln!(text, "  {}: {line}", system.system);
        }
    }
    write_references(&mut text, &report.reference_frames);
    if let Some(tail) = report.scene_tail {
        let _ = writeln!(
            text,
            "Хвост сцены: кадров {} с {} — телефон записал их благодаря кадрам после конца сцены; не расхождение и не пробел",
            tail.frames, tail.first_frame
        );
    }
    if let Some(tail) = report.phone_tail {
        let _ = writeln!(
            text,
            "Хвост журнала телефона: кадров {} с {} — журнал закрылся раньше, чем телефон дошёл до их записей; не расхождение и не пробел",
            tail.frames, tail.first_frame
        );
    }
    write_gaps(&mut text, &report.gaps);
    let _ = writeln!(text, "Итог: {}", outcome_words(report.outcome));
    text
}

/// Что правило выбора модели шумодава увидело на сцене.
fn write_model_rule(text: &mut String, rule: &ModelRuleReport) {
    if rule.frames_after_warm_up == 0 && rule.disputes.is_empty() && rule.unverified.is_empty() {
        return;
    }
    let first = |frames: &[usize]| {
        frames
            .first()
            .map_or_else(String::new, |frame| format!(", первый {frame}"))
    };
    let threshold = |one: Threshold| {
        let source = if one.from_header {
            "заголовок"
        } else {
            "настройки сборки"
        };
        format!("{} ({source})", one.value)
    };
    let f_difference = rule
        .max_f_difference
        .map_or_else(|| "—".to_owned(), |difference| format!("{difference:.2}"));
    // Запись в `String` не отказывает.
    let _ = writeln!(
        text,
        "Модель шумодава: порог F телефона {}, порта {}; спор у порога {} кадров{}; начал расхождения из-за неверного сравнения моделей телефоном {}{}, необъяснённых {}{}; нарушений правила {}{}; разная модель без F {}{}; след разной модели {} кадров; макс. |ΔF| {f_difference} (справочно)",
        threshold(rule.phone_threshold),
        threshold(rule.port_threshold),
        rule.disputes.len(),
        first(&rule.disputes),
        rule.broken_phone_fits.len(),
        first(&rule.broken_phone_fits.iter().copied().collect::<Vec<_>>()),
        rule.unexplained_starts.len(),
        first(&rule.unexplained_starts.iter().copied().collect::<Vec<_>>()),
        rule.violations.len(),
        first(&rule.violations),
        rule.unverified.len(),
        first(&rule.unverified),
        rule.consequences.len()
    );
}

/// Перечень обещанного, но не сверенного.
fn write_gaps(text: &mut String, gaps: &[Gap]) {
    if gaps.is_empty() {
        return;
    }
    // Запись в `String` не отказывает.
    let _ = writeln!(text, "Не сверено:");
    for gap in gaps {
        let side = match gap.side {
            Side::Phone => "у телефона",
            Side::Port => "у порта",
            Side::Both => "на обеих сторонах",
        };
        let first = gap
            .first_frame
            .map_or_else(String::new, |frame| format!(", первый кадр {frame}"));
        let _ = writeln!(text, "  {}: {} ({side}{first}) — {}", gap.what, gap.count, gap.reason);
    }
}

/// Раздел картинок: вердикт, счётчики и по строке на эталон.
fn write_references(text: &mut String, references: &ReferencesReport) {
    let verdict = match &references.verdict {
        ReferencesVerdict::Matched => "сошлись".to_owned(),
        ReferencesVerdict::Diverged => "РАЗОШЛИСЬ".to_owned(),
        ReferencesVerdict::Partial { reason } => format!("сверены частично ({reason})"),
        ReferencesVerdict::NothingToCompare { reason } => format!("нечем сверять ({reason})"),
        ReferencesVerdict::Incomparable { reason } => format!("сверить нельзя ({reason})"),
    };
    // Запись в `String` не отказывает.
    let _ = writeln!(
        text,
        "Кадры-эталоны: {verdict}; сравнено {}, вне допуска {}, порт не снял {}, телефон не сохранил {}",
        references.compared, references.diverged, references.port_missing, references.phone_skipped
    );
    if let Some(worst) = &references.worst {
        let _ = writeln!(text, "  худшее: {}", channel_words(worst));
    }
    for frame in &references.frames {
        let place = frame.frame.map_or_else(|| "—".to_owned(), |frame| frame.to_string());
        let words = match &frame.status {
            ReferenceStatus::Compared { exceeded, .. } if exceeded.is_empty() => "в допуске".to_owned(),
            ReferenceStatus::Compared { exceeded, .. } => exceeded.join("; "),
            ReferenceStatus::ModelConsequence { exceeded, .. } if exceeded.is_empty() => {
                "следствие разной модели; в допуске".to_owned()
            }
            ReferenceStatus::ModelConsequence { exceeded, .. } => {
                format!("следствие разной модели: {}", exceeded.join("; "))
            }
            ReferenceStatus::Outside { reason }
            | ReferenceStatus::PortMissing { reason }
            | ReferenceStatus::PhoneSkipped { reason }
            | ReferenceStatus::Unusable { reason } => reason.clone(),
        };
        let _ = writeln!(text, "  кадр {place} (номер {}): {words}", frame.sequence);
    }
}

fn channel_words(channel: &ChannelReport) -> String {
    let number = |value: Option<f64>| value.map_or_else(|| "—".to_owned(), |value| format!("{value:.3}"));
    format!(
        "средняя {:.3}, p99,9 {}, наибольшая {}, PSNR {} дБ, мелкая текстура {}",
        channel.mean_code,
        channel.p999_code,
        channel.max_code,
        number(channel.psnr_db),
        number(channel.detail_energy_ratio)
    )
}

fn row(system: &SystemReport) -> String {
    let frame = |frame: Option<usize>| frame.map_or_else(|| "—".to_owned(), |frame| frame.to_string());
    let worst = system.fields.first().map_or_else(String::new, |field| {
        format!(
            "{}: {} | {} | {}",
            field.field,
            shortened(&field.phone.to_string()),
            shortened(&field.port.to_string()),
            field.allowed
        )
    });
    format!(
        "{:<24} {:<22} {:>6} {:>8} {:>8} {:>11}  {worst}",
        system.system,
        verdict_words(&system.verdict),
        system.frames_compared,
        frame(system.converged_from),
        frame(system.first_diverged),
        format!("{}+{}", system.diverged_frames, system.warm_up_diverged_frames),
    )
}

/// Причины, объяснённые пределы и оговорки системы.
fn details(system: &SystemReport) -> Vec<String> {
    let mut lines = Vec::new();
    match &system.verdict {
        SystemVerdict::NothingToCompare { reason, .. }
        | SystemVerdict::Incomparable { reason, .. }
        | SystemVerdict::Partial { reason } => {
            lines.push(reason.clone());
        }
        SystemVerdict::Matched | SystemVerdict::Diverged | SystemVerdict::Explained | SystemVerdict::NotRun => {}
    }
    lines.extend(system.explained.iter().map(|one| {
        format!(
            "объяснено пределом «{}»: {}, кадров {}",
            one.explained_by, one.field, one.frames
        )
    }));
    if let Some(frames) = system.clean_frames {
        lines.push(format!(
            "чистых кадров {} из {} после разгона",
            frames.clean, frames.total
        ));
    }
    lines.extend(system.reference.iter().map(|one| {
        let number =
            |label: &str, value: Option<f64>| value.map_or_else(String::new, |value| format!(", {label} {value:.2e}"));
        format!(
            "справочно {}: макс. |Δ| {:.2e}{}{}{}",
            one.field,
            one.max_difference,
            number("за сцену отн.", one.scene_relative),
            number("p99", one.p99_difference),
            number("доля за порогом", one.share_over_limit)
        )
    }));
    lines.extend(system.model_consequence.iter().map(|consequence| {
        let worst = consequence.fields.first().map_or_else(String::new, |field| {
            format!(
                "; худшее {}: {} | {} | {}",
                field.field,
                shortened(&field.phone.to_string()),
                shortened(&field.port.to_string()),
                field.allowed
            )
        });
        format!(
            "следствие разной модели: {} кадров, вне допуска {}{worst}",
            consequence.frames, consequence.diverged_frames
        )
    }));
    lines.extend(system.notes.iter().cloned());
    lines
}

fn verdict_words(verdict: &SystemVerdict) -> String {
    match verdict {
        SystemVerdict::Matched => "сошлась".to_owned(),
        SystemVerdict::Diverged => "РАЗОШЛАСЬ".to_owned(),
        SystemVerdict::Explained => "объяснено пределом".to_owned(),
        SystemVerdict::Partial { .. } => "сверено частично".to_owned(),
        SystemVerdict::NotRun => "не работала нигде".to_owned(),
        SystemVerdict::NothingToCompare { .. } => "нечем сверять".to_owned(),
        SystemVerdict::Incomparable {
            from_frame: Some(frame),
            ..
        } => format!("несравнимо с {frame}"),
        SystemVerdict::Incomparable { from_frame: None, .. } => "несравнимо".to_owned(),
    }
}

fn outcome_words(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Matched => "сошлось",
        Outcome::Diverged => "разошлось",
        Outcome::Partial => "сверено частично",
        Outcome::Incomparable => "сверить нельзя",
    }
}

fn shortened(value: &str) -> String {
    if value.chars().count() <= VALUE_WIDTH {
        value.to_owned()
    } else {
        value.chars().take(VALUE_WIDTH - 1).chain(['…']).collect()
    }
}
