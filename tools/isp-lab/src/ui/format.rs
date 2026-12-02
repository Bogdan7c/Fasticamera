//! Русские подписи для окна: числа с запятой, склонения, строки фактов о кадре, пробы, времени и различий
//! наборов. Чистые функции без egui: проверяются тестами без экрана.

use lab_stages::{
    ChoiceId, ChoiceKnobSpec, KnobSpec, SettingDifference, SettingsSet, StageActivity, StageInput, StageKnob,
    StageMemoryState,
};

use crate::engine::alignment_api::AlignmentDisplay;
use crate::engine::api::{
    FrameReport, GapNote, NeutralSource, PlaybackReport, ProbeReport, SeriesSummary, SettingsSlot, SideSource,
    SideTiming, TimingCoverage,
};
use crate::playback::{PlayState, Tempo};

use super::comparison_mode::SideLabels;

/// Число с фиксированным числом знаков после запятой (десятичный разделитель — запятая).
pub(super) fn decimal(value: f64, digits: usize) -> String {
    format!("{value:.digits$}").replace('.', ",")
}

/// Число до `max_digits` знаков, без хвоста нулей: `0,5`, `0,125`, `2`.
pub(super) fn decimal_trimmed(value: f64, max_digits: usize) -> String {
    let fixed = format!("{value:.max_digits$}");
    let trimmed = if fixed.contains('.') {
        fixed.trim_end_matches('0').trim_end_matches('.')
    } else {
        fixed.as_str()
    };
    trimmed.replace('.', ",")
}

/// Форма слова для числа: «1 кадр», «2 кадра», «5 кадров», «11 кадров», «21 кадр».
pub(super) fn plural<'a>(count: u64, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    let last_two = count % 100;
    let last = count % 10;
    if (11..=14).contains(&last_two) {
        many
    } else if last == 1 {
        one
    } else if (2..=4).contains(&last) {
        few
    } else {
        many
    }
}

/// Подпись темпа: «1×», «0,5×».
pub(super) fn tempo_label(tempo: Tempo) -> String {
    format!("{}×", decimal_trimmed(tempo.fraction(), 3))
}

/// Счётчик кадров для человека: номер считается с 1 («кадр 1 / 181» — первый).
pub(super) fn frame_counter(index: u64, frame_count: u64) -> String {
    format!("кадр {} / {}", index + 1, frame_count)
}

/// Скорость проигрывания: «играет 31,2 к/с (0,52× жизни)» или «стоит».
/// `capture_fps` — частота съёмки серии: по ней считается доля скорости «как снято».
pub(super) fn playback_speed(report: Option<&PlaybackReport>, capture_fps: f64) -> String {
    let Some(report) = report else {
        return "—".to_owned();
    };
    match report.state {
        PlayState::Paused => "стоит".to_owned(),
        PlayState::Playing if capture_fps > 0.0 => format!(
            "играет {} к/с ({}× жизни)",
            decimal(report.achieved_fps, 1),
            decimal(report.achieved_fps / capture_fps, 2)
        ),
        PlayState::Playing => format!("играет {} к/с", decimal(report.achieved_fps, 1)),
    }
}

/// Факты о кадре: «кадр камеры 1234 · выдержка 8,33 мс · ISO 100».
pub(super) fn frame_facts(frame: &FrameReport) -> String {
    let exposure = frame.exposure_ms.map_or_else(
        || "выдержка —".to_owned(),
        |ms| format!("выдержка {} мс", decimal(ms, 2)),
    );
    let iso = frame.iso.map_or_else(|| "ISO —".to_owned(), |iso| format!("ISO {iso}"));
    format!("кадр камеры {} · {exposure} · {iso}", frame.sequence)
}

/// Откуда белое кадра, по-русски.
pub(super) fn neutral_label(source: NeutralSource) -> String {
    match source {
        NeutralSource::PhoneThisFrame => "белое: телефон, этот кадр".to_owned(),
        NeutralSource::PhonePreviousFrame { from_index } => format!("белое: телефон, кадр {from_index}"),
        NeutralSource::ProfileFallback => "белое: профиль камеры (подсказок нет)".to_owned(),
    }
}

/// Пропуск записи перед кадром: «перед кадром пропущено 3 кадра: причина; причина».
pub(super) fn gap_label(gap: &GapNote) -> String {
    let noun = plural(gap.missing_frames, "кадр", "кадра", "кадров");
    if gap.reasons.is_empty() {
        format!(
            "перед кадром пропущено {} {noun} (причины не записаны)",
            gap.missing_frames
        )
    } else {
        format!(
            "перед кадром пропущено {} {noun}: {}",
            gap.missing_frames,
            gap.reasons.join("; ")
        )
    }
}

/// Значение канала 0…1 в код 0…255 для показа (значения выхода после OETF).
fn channel_code(value: f32) -> u8 {
    // Зажато в 0…255 до приведения: приведение безопасно.
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rgb_text(rgb: Option<[f32; 3]>) -> String {
    match rgb {
        Some([red, green, blue]) => format!("{} {} {}", channel_code(red), channel_code(green), channel_code(blue)),
        None => "—".to_owned(),
    }
}

/// Проба под курсором: «пиксель (x, y) · RAW 412 (G) · до: 12 34 56 · после: …» (RGB — коды 0…255).
pub(super) fn probe_line(probe: &ProbeReport, labels: SideLabels) -> String {
    let raw = match probe.raw {
        Some((code, color)) => format!("RAW {code} ({color})"),
        None => "RAW —".to_owned(),
    };
    format!(
        "пиксель ({}, {}) · {raw} · {}: {} · {}: {}  (RGB 0–255)",
        probe.frame_pixel[0],
        probe.frame_pixel[1],
        labels.left,
        rgb_text(probe.left_rgb),
        labels.right,
        rgb_text(probe.right_rgb),
    )
}

/// Название источника стороны.
pub(super) fn source_title(source: SideSource) -> &'static str {
    match source {
        SideSource::Product => "Продукт",
        SideSource::SetA => "Набор A",
        SideSource::SetB => "Набор B",
        SideSource::Removed(SettingsSlot::A) => "Убрано (A)",
        SideSource::Removed(SettingsSlot::B) => "Убрано (B)",
        SideSource::Alignment(AlignmentDisplay::Aligned) => "Совмещение: с совмещением",
        SideSource::Alignment(AlignmentDisplay::Unaligned) => "Совмещение: без совмещения",
        SideSource::Alignment(AlignmentDisplay::Overlay) => "Совмещение: наложение",
        SideSource::CountMap(SettingsSlot::A) => "Сложилось кадров (A)",
        SideSource::CountMap(SettingsSlot::B) => "Сложилось кадров (B)",
    }
}

/// Итог времени стороны: «Продукт: 30,1 мс (ПК, не Adreno)».
pub(super) fn timing_line(timing: &SideTiming) -> String {
    let coverage = match timing.coverage {
        TimingCoverage::WholeSide => "",
        TimingCoverage::PlaneViewfinderPassOnly => {
            ", только видоискатель из плоскости: передний проход и стадии не мерены"
        }
    };
    format!(
        "{}: {} мс (ПК, не Adreno{coverage})",
        source_title(timing.source),
        decimal(timing.total_ms, 1)
    )
}

/// Строка одного прохода: «Menon: 12,3 мс».
pub(super) fn pass_line(label: &str, milliseconds: f64) -> String {
    format!("{label}: {} мс", decimal(milliseconds, 2))
}

/// Состояние памяти стадии; стадии без памяти показывать нечего (`None`).
pub(super) fn memory_line(stage_title: &str, state: StageMemoryState) -> Option<String> {
    match state {
        StageMemoryState::Stateless => None,
        StageMemoryState::Empty => Some(format!("{stage_title}: память пуста")),
        StageMemoryState::Holding { frames } => Some(format!(
            "{stage_title}: {frames} {} в памяти",
            plural(frames, "кадр", "кадра", "кадров")
        )),
    }
}

/// Строки сводки об открытой серии.
pub(super) fn series_lines(series: &SeriesSummary) -> Vec<String> {
    let mut lines = vec![
        format!(
            "камера {} · {}×{}",
            series.camera, series.frame.width, series.frame.height
        ),
        format!(
            "{} {} · пропусков записи: {}",
            series.frames_written,
            plural(series.frames_written, "кадр", "кадра", "кадров"),
            series.frames_skipped
        ),
        format!(
            "съёмка {} к/с · запись: {}",
            decimal(series.capture_fps, 1),
            series.outcome
        ),
    ];
    if series.is_crop {
        lines.push("вырезка: виньетирование выключено".to_owned());
    }
    lines
}

/// Значение ручки с единицей: «0,5 доля».
pub(super) fn knob_value_text(spec: &KnobSpec, value: f64) -> String {
    format!("{} {}", decimal_trimmed(value, 3), spec.unit.label())
}

/// Что стадия берёт на вход сверх мозаики (для подсказки к стадии).
pub(super) fn stage_input_label(input: StageInput) -> &'static str {
    match input {
        StageInput::FramePassport => "паспорт кадра",
        StageInput::CameraMotion => "движение камеры",
        StageInput::PreviousFrames => "память прошлых кадров",
        StageInput::AccumulationMap => "карта накопления",
    }
}

fn activity_text(activity: StageActivity) -> &'static str {
    match activity {
        StageActivity::Enabled => "включена",
        StageActivity::Disabled => "выключена",
    }
}

/// Различие наборов A и B человеческим языком. Названия стадии и ручки берутся из описаний набора `names`.
pub(super) fn describe_difference(difference: &SettingDifference, names: &SettingsSet) -> String {
    match difference {
        SettingDifference::Activity { stage, first, second } => {
            let title = names
                .stage(*stage)
                .map_or(stage.0, |settings| settings.descriptor().title);
            format!(
                "«{title}»: в A {}, в B {}",
                activity_text(*first),
                activity_text(*second)
            )
        }
        SettingDifference::Knob {
            stage,
            knob,
            first,
            second,
        } => {
            let descriptor = names.stage(*stage).map(|settings| settings.descriptor());
            let stage_title = descriptor.map_or(stage.0, |descriptor| descriptor.title);
            match descriptor.and_then(|descriptor| descriptor.knob(knob.0)) {
                Some(StageKnob::Number(spec)) => format!(
                    "«{stage_title}» · {}: A {}, B {}",
                    spec.title,
                    knob_value_text(spec, first.get()),
                    knob_value_text(spec, second.get())
                ),
                Some(StageKnob::Choice(_)) | None => format!(
                    "«{stage_title}» · {knob}: A {}, B {}",
                    decimal_trimmed(first.get(), 3),
                    decimal_trimmed(second.get(), 3)
                ),
            }
        }
        SettingDifference::Choice {
            stage,
            knob,
            first,
            second,
        } => {
            let descriptor = names.stage(*stage).map(|settings| settings.descriptor());
            let stage_title = descriptor.map_or(stage.0, |descriptor| descriptor.title);
            match descriptor
                .and_then(|descriptor| descriptor.knob(knob.0))
                .and_then(StageKnob::as_choice)
            {
                Some(spec) => format!(
                    "«{stage_title}» · {}: A «{}», B «{}»",
                    spec.title,
                    choice_title(spec, *first),
                    choice_title(spec, *second)
                ),
                None => format!("«{stage_title}» · {knob}: A {first}, B {second}"),
            }
        }
    }
}

/// Подпись возможности выбора (нет такой у описания — её имя из набора).
pub(super) fn choice_title(spec: &ChoiceKnobSpec, option: ChoiceId) -> &'static str {
    spec.option(option).map_or(option.0, |found| found.title)
}

#[cfg(test)]
mod tests {
    use lab_stages::{KnobId, StageId, StageRegistry};

    use super::*;
    use crate::playback::LoopMode;
    use crate::view::PixelExtent;

    #[test]
    fn decimals_use_comma_and_trimmed_form_drops_zero_tail() {
        assert_eq!(decimal(31.24, 1), "31,2");
        assert_eq!(decimal_trimmed(0.5, 3), "0,5");
        assert_eq!(decimal_trimmed(0.125, 3), "0,125");
        assert_eq!(decimal_trimmed(2.0, 3), "2");
        assert_eq!(decimal_trimmed(100.0, 0), "100");
    }

    #[test]
    fn plural_follows_russian_rules() {
        let forms = |count| plural(count, "кадр", "кадра", "кадров");
        assert_eq!(forms(1), "кадр");
        assert_eq!(forms(2), "кадра");
        assert_eq!(forms(5), "кадров");
        assert_eq!(forms(11), "кадров");
        assert_eq!(forms(12), "кадров");
        assert_eq!(forms(21), "кадр");
        assert_eq!(forms(104), "кадра");
    }

    #[test]
    fn tempo_choices_read_as_in_the_window() {
        let labels: Vec<String> = Tempo::CHOICES.iter().map(|tempo| tempo_label(*tempo)).collect();
        assert_eq!(labels, ["1×", "0,5×", "0,25×", "0,1×"]);
    }

    #[test]
    fn speed_line_names_state_rate_and_share_of_life() {
        let mut report = PlaybackReport {
            state: PlayState::Playing,
            loop_mode: LoopMode::Loop,
            tempo: Tempo::REAL_TIME,
            achieved_fps: 31.2,
        };
        assert_eq!(playback_speed(Some(&report), 60.0), "играет 31,2 к/с (0,52× жизни)");
        report.state = PlayState::Paused;
        assert_eq!(playback_speed(Some(&report), 60.0), "стоит");
        assert_eq!(playback_speed(None, 60.0), "—");
        assert_eq!(frame_counter(36, 181), "кадр 37 / 181");
    }

    #[test]
    fn frame_facts_show_sequence_exposure_and_iso_or_dashes() {
        let mut frame = FrameReport {
            index: 3,
            sequence: 1234,
            exposure_ms: Some(8.333),
            iso: Some(100),
            gap_before: None,
            neutral: NeutralSource::PhoneThisFrame,
        };
        assert_eq!(frame_facts(&frame), "кадр камеры 1234 · выдержка 8,33 мс · ISO 100");
        frame.exposure_ms = None;
        frame.iso = None;
        assert_eq!(frame_facts(&frame), "кадр камеры 1234 · выдержка — · ISO —");
    }

    #[test]
    fn neutral_and_gap_labels_carry_their_numbers() {
        assert_eq!(
            neutral_label(NeutralSource::PhoneThisFrame),
            "белое: телефон, этот кадр"
        );
        assert_eq!(
            neutral_label(NeutralSource::PhonePreviousFrame { from_index: 7 }),
            "белое: телефон, кадр 7"
        );
        assert_eq!(
            neutral_label(NeutralSource::ProfileFallback),
            "белое: профиль камеры (подсказок нет)"
        );
        let gap = GapNote {
            missing_frames: 3,
            reasons: vec!["нет места".to_owned(), "перегрев".to_owned()],
        };
        assert_eq!(gap_label(&gap), "перед кадром пропущено 3 кадра: нет места; перегрев");
        let silent = GapNote {
            missing_frames: 1,
            reasons: Vec::new(),
        };
        assert_eq!(
            gap_label(&silent),
            "перед кадром пропущено 1 кадр (причины не записаны)"
        );
    }

    #[test]
    fn probe_line_shows_pixel_raw_and_both_sides_in_codes() {
        let probe = ProbeReport {
            frame_pixel: [10, 20],
            raw: Some((412, 'G')),
            left_rgb: Some([0.0, 0.5, 1.0]),
            right_rgb: None,
        };
        let labels = SideLabels {
            left: "до",
            right: "после",
        };
        assert_eq!(
            probe_line(&probe, labels),
            "пиксель (10, 20) · RAW 412 (G) · до: 0 128 255 · после: —  (RGB 0–255)"
        );
    }

    #[test]
    fn timing_and_memory_lines_follow_the_spec() {
        let timing = SideTiming {
            source: SideSource::Product,
            passes: vec![("Menon".to_owned(), 12.3)],
            total_ms: 30.14,
            coverage: TimingCoverage::WholeSide,
        };
        assert_eq!(timing_line(&timing), "Продукт: 30,1 мс (ПК, не Adreno)");
        let plane = SideTiming {
            source: SideSource::SetA,
            passes: vec![("viewfinder_from_plane".to_owned(), 2.0)],
            total_ms: 2.0,
            coverage: TimingCoverage::PlaneViewfinderPassOnly,
        };
        assert_eq!(
            timing_line(&plane),
            "Набор A: 2,0 мс (ПК, не Adreno, только видоискатель из плоскости: передний проход и стадии не мерены)"
        );
        assert_eq!(pass_line("Menon", 12.345), "Menon: 12,35 мс");
        assert_eq!(
            memory_line("Эхо", StageMemoryState::Holding { frames: 12 }).as_deref(),
            Some("Эхо: 12 кадров в памяти")
        );
        assert_eq!(
            memory_line("Эхо", StageMemoryState::Empty).as_deref(),
            Some("Эхо: память пуста")
        );
        assert_eq!(memory_line("Пустая", StageMemoryState::Stateless), None);
    }

    #[test]
    fn series_lines_mention_crop_only_for_crops() {
        let mut series = SeriesSummary {
            id: "s".to_owned(),
            camera: "0".to_owned(),
            frame: PixelExtent {
                width: 4000,
                height: 3000,
            },
            frames_written: 181,
            frames_skipped: 2,
            capture_fps: 30.0,
            upright_rotation: crate::view::Rotation::None,
            outcome: "целая".to_owned(),
            is_crop: false,
        };
        let whole = series_lines(&series);
        assert_eq!(whole[0], "камера 0 · 4000×3000");
        assert!(whole[1].starts_with("181 кадр "));
        assert!(!whole.iter().any(|line| line.contains("вырезка")));
        series.is_crop = true;
        assert!(series_lines(&series).iter().any(|line| line.contains("вырезка")));
    }

    #[test]
    fn stage_inputs_have_russian_names() {
        let names: Vec<&str> = [
            StageInput::FramePassport,
            StageInput::CameraMotion,
            StageInput::PreviousFrames,
            StageInput::AccumulationMap,
        ]
        .into_iter()
        .map(stage_input_label)
        .collect();
        assert_eq!(
            names,
            [
                "паспорт кадра",
                "движение камеры",
                "память прошлых кадров",
                "карта накопления",
            ]
        );
    }

    #[test]
    fn differences_are_described_with_titles_values_and_units() {
        let registry = StageRegistry::builtin();
        let mut first = SettingsSet::defaults(&registry);
        let mut second = first.clone();
        let stage = StageId("teaching_echo");
        second.set_activity(stage, StageActivity::Enabled).expect("стадия есть");
        second
            .set_knob(stage, KnobId("history_weight"), 0.7)
            .expect("значение в диапазоне");
        first
            .set_knob(stage, KnobId("history_weight"), 0.25)
            .expect("значение в диапазоне");
        let lines: Vec<String> = first
            .differences(&second)
            .iter()
            .map(|difference| describe_difference(difference, &first))
            .collect();
        assert_eq!(
            lines,
            [
                "«Учебная: эхо прошлого кадра»: в A выключена, в B включена",
                "«Учебная: эхо прошлого кадра» · Доля прошлого кадра: A 0,25 доля, B 0,7 доля",
            ]
        );
    }
}
