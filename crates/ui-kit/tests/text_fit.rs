#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Подгонка подписей: сокращение «…», перенос по словам, приоритет значения над названием.
//! Каждый тест проверяет итоговые строки и их ширину настоящей вёрсткой, а не вызов функции.

use ui_core::time::MotionPreference;
use ui_kit::text_fit::{FitOutcome, LabelValueBudget, TextFitter};
use ui_kit::tokens::{TextRoleKind, UiKitTokens};
use ui_kit::view::ViewError;

mod common;
use common::*;

const ROLE: TextRoleKind = TextRoleKind::ListBody;

fn fitter(tokens: &UiKitTokens) -> TextFitter<'_> {
    page_env(tokens, MotionPreference::Full).fitter()
}

const LONG: &str = "A very long label that cannot possibly fit in the row";

#[test]
fn long_label_is_cut_with_an_ellipsis_and_fits_the_width() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    let max = 120.0;
    let line = fitter.fit_line(LONG, ROLE, max).unwrap();
    assert_eq!(line.outcome, FitOutcome::Ellipsized);
    assert!(line.text.ends_with('…'), "{:?}", line.text);
    assert!(line.width_pt <= max, "ширина {} > {max}", line.width_pt);
    // Ширина в результате — настоящая ширина итогового текста.
    assert!((line.width_pt - fitter.measure_pt(&line.text, ROLE).unwrap()).abs() < 1e-9);
    // Остаток — начало исходной строки: ничего не переставлено.
    let kept = line.text.trim_end_matches('…');
    assert!(LONG.starts_with(kept));
    // Максимальность: ещё один символ сверх сохранённых уже не влез бы.
    let one_more: String = LONG.chars().take(kept.chars().count() + 1).collect();
    let wider = fitter.measure_pt(&format!("{}…", one_more.trim_end()), ROLE).unwrap();
    assert!(wider > max, "можно было сохранить ещё символ: {wider} <= {max}");
}

#[test]
fn short_and_empty_labels_stay_unchanged() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    let short = fitter.fit_line("Format", ROLE, 200.0).unwrap();
    assert_eq!((short.text.as_str(), short.outcome), ("Format", FitOutcome::Whole));
    let empty = fitter.fit_line("", ROLE, 0.0).unwrap();
    assert_eq!((empty.text.as_str(), empty.outcome), ("", FitOutcome::Whole));
    assert!(empty.run.glyphs.is_empty());
}

#[test]
fn width_below_the_ellipsis_gives_an_empty_line_and_exact_width_gives_only_the_ellipsis() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    let ellipsis_width = fitter.measure_pt("…", ROLE).unwrap();
    let none = fitter.fit_line(LONG, ROLE, ellipsis_width - 0.5).unwrap();
    assert_eq!((none.text.as_str(), none.outcome), ("", FitOutcome::NoRoom));
    let exact = fitter.fit_line(LONG, ROLE, ellipsis_width).unwrap();
    assert_eq!((exact.text.as_str(), exact.outcome), ("…", FitOutcome::Ellipsized));
    for bad in [0.0, -5.0, f64::NAN] {
        assert_eq!(
            fitter.fit_line(LONG, ROLE, bad).unwrap().outcome,
            FitOutcome::NoRoom,
            "{bad}"
        );
    }
}

#[test]
fn a_glyph_outside_the_baked_set_is_an_error_not_a_silent_drop() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    let error = fitter.fit_line("日本語", ROLE, 100.0).unwrap_err();
    assert!(matches!(error, ViewError::Text(_)), "{error:?}");
    // Явный перевод строки тоже вне набора: переносы только автоматические.
    assert!(fitter.wrap("one\ntwo", ROLE, 100.0).is_err());
}

#[test]
fn trailing_spaces_before_the_ellipsis_are_dropped() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    // Места хватает ровно на «Hello …» (с пробелом), но «Hello w…» уже не влезает: срез приходится сразу
    // после пробела, и пробел перед «…» должен быть убран.
    let target = fitter.measure_pt("Hello …", ROLE).unwrap() + 0.01;
    let line = fitter.fit_line("Hello world again", ROLE, target).unwrap();
    assert_eq!(line.text, "Hello…");
}

fn budget(available: f64) -> LabelValueBudget {
    LabelValueBudget {
        available_width_pt: available,
        min_gap_pt: 12.0,
        value_max_share: 0.6,
    }
}

#[test]
fn value_keeps_priority_and_the_label_is_cut_first() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    let pair = fitter
        .fit_label_and_value(LONG, Some("HEIF"), (ROLE, ROLE), budget(250.0))
        .unwrap();
    let value = pair.value.unwrap();
    assert_eq!((value.text.as_str(), value.outcome), ("HEIF", FitOutcome::Whole));
    assert_eq!(pair.label.outcome, FitOutcome::Ellipsized);
    assert!(pair.label.width_pt + 12.0 + value.width_pt <= 250.0 + 1e-9);
}

#[test]
fn a_long_value_over_the_cap_is_cut_but_may_use_space_a_short_label_leaves() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    // Короткое название: значение растёт сверх доли 0,6, пока влезает.
    let short_label = fitter
        .fit_label_and_value("On", Some(LONG), (ROLE, ROLE), budget(250.0))
        .unwrap();
    let value = short_label.value.unwrap();
    assert_eq!(short_label.label.outcome, FitOutcome::Whole);
    assert_eq!(value.outcome, FitOutcome::Ellipsized);
    assert!(
        value.width_pt > 0.6 * 250.0,
        "значение осталось в доле: {}",
        value.width_pt
    );
    assert!(short_label.label.width_pt + 12.0 + value.width_pt <= 250.0 + 1e-9);
    // Оба длинные: название ужато до остатка, значение — не меньше своей доли.
    let both = fitter
        .fit_label_and_value(LONG, Some(LONG), (ROLE, ROLE), budget(250.0))
        .unwrap();
    let value = both.value.unwrap();
    assert!(value.width_pt >= 0.6 * 250.0 - 15.0, "значение {}", value.width_pt);
    assert!(both.label.width_pt + 12.0 + value.width_pt <= 250.0 + 1e-9);
    assert_eq!(both.label.outcome, FitOutcome::Ellipsized);
}

#[test]
fn an_empty_value_is_no_value_and_takes_no_gap() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    let natural = fitter.measure_pt("Format", ROLE).unwrap();
    for value in [None, Some("")] {
        let pair = fitter
            .fit_label_and_value("Format", value, (ROLE, ROLE), budget(natural + 0.1))
            .unwrap();
        assert!(pair.value.is_none());
        assert_eq!(pair.label.outcome, FitOutcome::Whole);
    }
}

const FOOTNOTE: &str = "Lamps on 50 Hz mains flicker; protection keeps exposure a multiple of 10 ms. Off by default.";

#[test]
fn wrap_splits_on_spaces_within_the_width_and_keeps_word_order() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    let max = 180.0;
    let lines = fitter.wrap(FOOTNOTE, TextRoleKind::ListFootnote, max).unwrap();
    assert!(lines.len() >= 2, "ожидали перенос, получили {}", lines.len());
    for line in &lines {
        assert!(line.width_pt <= max, "{:?} шире {max}", line.text);
        assert_eq!(line.outcome, FitOutcome::Whole);
    }
    let rejoined: Vec<&str> = lines.iter().flat_map(|line| line.text.split(' ')).collect();
    let original: Vec<&str> = FOOTNOTE.split(' ').collect();
    assert_eq!(rejoined, original);
    // Жадность: первое слово следующей строки не влезло бы в предыдущую.
    for pair in lines.windows(2) {
        let first_next = pair[1].text.split(' ').next().unwrap();
        let widened = fitter
            .measure_pt(&format!("{} {first_next}", pair[0].text), TextRoleKind::ListFootnote)
            .unwrap();
        assert!(widened > max);
    }
}

#[test]
fn wrap_ellipsizes_a_single_word_wider_than_the_line_and_collapses_spaces() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    let role = TextRoleKind::ListFootnote;
    let lines = fitter
        .wrap("short Supercalifragilisticexpialidocious  end", role, 90.0)
        .unwrap();
    let texts: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(texts.first(), Some(&"short"));
    assert_eq!(texts.last(), Some(&"end"));
    let cut = lines
        .iter()
        .find(|line| line.outcome == FitOutcome::Ellipsized)
        .unwrap();
    assert!(cut.text.ends_with('…') && cut.width_pt <= 90.0);
    assert!(cut.text.starts_with("Super"));
    assert!(texts.iter().all(|text| !text.contains("  ")));
}

#[test]
fn wrap_of_empty_text_or_no_width_has_no_lines() {
    let tokens = UiKitTokens::default();
    let fitter = fitter(&tokens);
    let role = TextRoleKind::ListFootnote;
    assert!(fitter.wrap("", role, 100.0).unwrap().is_empty());
    assert!(fitter.wrap("   ", role, 100.0).unwrap().is_empty());
    assert!(fitter.wrap("word", role, 0.0).unwrap().is_empty());
}
