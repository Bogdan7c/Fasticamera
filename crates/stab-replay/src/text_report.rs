//! Короткий текстовый отчёт: итог по экземплярам и худшие кадры.

use std::fmt::Write as _;

use crate::compare::{FrameComparison, FrameFlag, PushFlag};
use crate::engine::StartKind;
use crate::policy::{MemoryRestore, ReplayMode};
use crate::report::{InstanceReport, ReplayReport};

fn seconds(ns: i64) -> f64 {
    ns as f64 / 1e9
}

fn frame_line(comparison: &FrameComparison) -> String {
    let mut parts: Vec<String> = comparison
        .exceeded
        .iter()
        .map(|quantity| {
            let diff = comparison
                .diffs
                .quantities()
                .into_iter()
                .find(|(candidate, _)| candidate == quantity)
                .map_or(f64::NAN, |(_, diff)| diff);
            format!("{} +{diff:.3e}", quantity.label())
        })
        .collect();
    parts.extend(comparison.flags.iter().map(|flag| flag_label(*flag).to_owned()));
    if parts.is_empty() {
        parts.push("в допуске".to_owned());
    }
    format!(
        "    кадр {} (seq {}, t={:.3} с): {}",
        comparison.frame_id,
        comparison.seq,
        seconds(comparison.sensor_ns),
        parts.join("; ")
    )
}

fn flag_label(flag: FrameFlag) -> &'static str {
    match flag {
        FrameFlag::Mode => "режим не совпал",
        FrameFlag::Outcome => "исход не совпал",
        FrameFlag::Reason => "причина деградации не совпала",
        FrameFlag::Gap => "границы дыры не совпали",
        FrameFlag::Clamped => "упор в край не совпал",
        FrameFlag::GridBoundary => "признак «сетка в границе» не совпал",
        FrameFlag::GridSource => "источник сетки не совпал",
        FrameFlag::AtLimit => "предел выравнивания не совпал",
        FrameFlag::HorizonBehavior => "удержание горизонта не совпало",
        FrameFlag::HorizonReference => "опора горизонта не совпала",
        FrameFlag::LookAheadWindow => "окно фильтра не совпало",
        FrameFlag::GridShape => "размер полной сетки не совпал",
        FrameFlag::MissingInReplay => "повтор не выдал этот кадр",
    }
}

fn push_flag_label(flag: PushFlag) -> &'static str {
    match flag {
        PushFlag::Coverage => "покрытие гироскопом",
        PushFlag::Gap => "границы дыры",
        PushFlag::WindowBounds => "интервал окна",
        PushFlag::SampleCount => "число отсчётов в окне",
        PushFlag::FirstLast => "первый/последний отсчёт окна",
        PushFlag::MaxSpacing => "наибольший промежуток отсчётов",
        PushFlag::StepDt => "время между кадрами",
        PushFlag::GravityGate => "исход гравитации",
        PushFlag::GravityAge => "возраст гравитации",
        PushFlag::StepRotation => "поворот между кадрами",
    }
}

fn write_instance(text: &mut String, report: &ReplayReport, instance: &InstanceReport) {
    let _ = writeln!(
        text,
        "\nЭкземпляр {} (режим {:?}, версия алгоритма {}): {}",
        instance.instance,
        instance.mode,
        instance.algorithm_version,
        instance.verdict.label()
    );
    match instance.start {
        StartKind::InstanceStart => {
            let _ = writeln!(
                text,
                "  начало: журнал держит начало жизни стабилизатора, прогрев не нужен"
            );
        }
        StartKind::MidRun => {
            let memory = match report.policy.memory {
                MemoryRestore::FromJournal => "память телефона возвращается после каждого вызова",
                MemoryRestore::Disabled => "память НЕ восстанавливается (отладка)",
            };
            let _ = writeln!(
                text,
                "  начало: журнал начался посреди съёмки; прогрев {:.2} с + look-ahead, {memory}",
                seconds(report.policy.warm_up_past_ns)
            );
        }
    }
    let first = instance.first_pushed;
    let _ = writeln!(
        text,
        "  первый поданный кадр: id {} (seq {}, t={:.3} с)",
        first.frame_id,
        first.seq,
        seconds(first.sensor_ns)
    );
    match instance.first_comparable {
        Some(frame) => {
            let _ = writeln!(
                text,
                "  первый сравнимый кадр: id {} (seq {}, t={:.3} с)",
                frame.frame_id,
                frame.seq,
                seconds(frame.sensor_ns)
            );
        }
        None => {
            let _ = writeln!(text, "  первый сравнимый кадр: нет");
        }
    }
    let frames = &instance.frames;
    let _ = writeln!(
        text,
        "  кадров: записано {}, повторено {}, сравнено {} (совпало {}, не совпало {}); без входа {}, без записи {}, не выдано повтором {}",
        frames.recorded,
        frames.replayed,
        frames.compared,
        frames.matched,
        frames.mismatched,
        frames.without_input,
        frames.missing_in_journal,
        frames.missing_in_replay
    );
    let _ = writeln!(
        text,
        "  вызовы: подано {}, без геометрии {}, с плохим временем {}, отсчётов гироскопа {}, восстановлений памяти {}",
        instance.counts.pushed,
        instance.counts.no_geometry,
        instance.counts.bad_timing,
        instance.counts.gyro_samples_fed,
        instance.counts.memory_restores
    );
    if instance.config_overridden {
        let _ = writeln!(text, "  настройки изменены --spec-override: расхождения ожидаемы");
    }
    if instance.config_changed_during_life {
        let _ = writeln!(
            text,
            "  внимание: записи stab_config экземпляра различаются, взята первая"
        );
    }
    if !instance.worst.is_empty() {
        let _ = writeln!(text, "  наибольшие расхождения (допуск):");
        for worst in &instance.worst {
            let _ = writeln!(
                text,
                "    {}: {:.3e} (допуск {:.1e}) на кадре {}, вышло за допуск {} кадр.",
                worst.quantity.label(),
                worst.max_diff,
                worst.tolerance,
                worst.frame_id,
                worst.exceeded_frames
            );
        }
    }
    if !instance.worst_frames.is_empty() {
        let _ = writeln!(text, "  худшие кадры:");
        for comparison in &instance.worst_frames {
            let _ = writeln!(text, "{}", frame_line(comparison));
        }
    }
    let push = &instance.push;
    let _ = writeln!(
        text,
        "  отчёты о подаче: сравнено {}, не совпало {}, пропущено из-за начала журнала {}",
        push.compared, push.mismatched, push.skipped_without_gyro_history
    );
    if let Some(first_mismatch) = &push.first_mismatch {
        let names: Vec<&str> = first_mismatch.flags.iter().map(|flag| push_flag_label(*flag)).collect();
        let _ = writeln!(
            text,
            "    первое расхождение входа: кадр {} (seq {}): {}",
            first_mismatch.frame_id,
            first_mismatch.seq,
            names.join(", ")
        );
    }
    let gaps = &instance.input_gaps;
    if gaps.any() {
        let _ = writeln!(text, "  ВХОД ЖУРНАЛА НЕПОЛОН:");
        if gaps.lane_lost_records > 0 {
            let _ = writeln!(
                text,
                "    потеряно записей на полосе stabilization: {}",
                gaps.lane_lost_records
            );
        }
        for finding in &gaps.unexplained_gyro_holes.items {
            let _ = writeln!(
                text,
                "    дыра гироскопа {:.3}..{:.3} с (кадр {} и далее), телефон её не видел",
                seconds(finding.hole.from_ns),
                seconds(finding.hole.to_ns),
                finding.first_frame_id
            );
        }
        if !gaps.gyro_window_differs.is_empty() {
            let _ = writeln!(
                text,
                "    отсчёты гироскопа в окне не те, что у телефона: {} кадр., первый — {}",
                gaps.gyro_window_differs.total,
                gaps.gyro_window_differs.items.first().copied().unwrap_or_default()
            );
        }
        if !gaps.frames_without_input.is_empty() {
            let _ = writeln!(
                text,
                "    записей stab_frame без stab_input: {}",
                gaps.frames_without_input.total
            );
        }
        if !gaps.frames_missing_in_journal.is_empty() {
            let _ = writeln!(
                text,
                "    кадров без записи stab_frame: {}",
                gaps.frames_missing_in_journal.total
            );
        }
    }
}

/// Текстовый отчёт.
pub fn render_text(report: &ReplayReport) -> String {
    let mut text = String::new();
    let journal = &report.journal;
    let mode = match report.mode {
        ReplayMode::Verify => "проверка",
        ReplayMode::Tune => "настройка",
    };
    let _ = writeln!(text, "Повтор стабилизатора ({mode}): {}", report.verdict.label());
    let _ = writeln!(
        text,
        "Журнал: итог footer {}, оборванный хвост {}, отсчётов гироскопа {}, дыр шире допуска {}, потерь полосы {}",
        if journal.footer_present {
            "есть"
        } else {
            "НЕТ (журнал оборван)"
        },
        if journal.truncated_tail {
            "пропущен"
        } else {
            "нет"
        },
        journal.gyro_samples,
        journal.gyro_holes,
        journal.lane_losses.iter().map(|loss| loss.count).sum::<u64>()
    );
    let tolerances = &report.tolerances;
    let _ = writeln!(
        text,
        "Допуски: углы {:.1e} рад, доли {:.1e}, угловая скорость {:.1e} рад/с, пиксели {:.1e}",
        tolerances.angle_rad, tolerances.ratio, tolerances.rate_rad_s, tolerances.pixels
    );
    for instance in &report.instances {
        write_instance(&mut text, report, instance);
    }
    text
}
