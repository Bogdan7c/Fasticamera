//! Тесты переходов состояния окна: что уходит движку и что остаётся на месте.

use std::fs;

use lab_stages::{KnobId, StageActivity, StageId};

use super::*;
use crate::engine::api::{ScopesTarget, SeriesSummary, SideSource};
use crate::view::{ComparisonLayout, Side};

const ECHO: StageId = StageId("teaching_echo");
const WEIGHT: KnobId = KnobId("history_weight");
const FRAME: PixelExtent = PixelExtent {
    width: 4000,
    height: 3000,
};
const AREA: PixelExtent = PixelExtent {
    width: 1000,
    height: 800,
};

/// Временный корень с каталогами серий и наборов; удаляется при выходе.
struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("isp-lab-state-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn state_in(root: &TempRoot) -> UiState {
    let mut state = UiState::new(root.0.join("series"), root.0.join("sets"));
    state.drain_commands();
    state
}

fn snapshot_with_series(id: &str) -> EngineSnapshot {
    EngineSnapshot {
        series: Some(SeriesSummary {
            id: id.to_owned(),
            camera: "0".to_owned(),
            frame: FRAME,
            frames_written: 10,
            frames_skipped: 0,
            capture_fps: 30.0,
            outcome: "целая".to_owned(),
            is_crop: false,
            upright_rotation: crate::view::Rotation::None,
        }),
        frame_extent: Some(FRAME),
        ..EngineSnapshot::default()
    }
}

/// Состояние с открытой серией и областью кадра; очередь пуста.
fn ready_state(root: &TempRoot) -> UiState {
    let mut state = state_in(root);
    state.sync_with_snapshot(&snapshot_with_series("s1"));
    state.set_viewport(AREA);
    state.drain_commands();
    state
}

#[test]
fn startup_sends_path_both_sets_comparison_and_view() {
    let root = TempRoot::new("startup");
    let mut state = UiState::new(root.0.join("series"), root.0.join("sets"));
    let commands = state.drain_commands();
    assert!(matches!(commands[0], EngineCommand::SetPath(IspPath::Quality)));
    assert!(matches!(
        commands[1],
        EngineCommand::SetSettings {
            slot: SettingsSlot::A,
            ..
        }
    ));
    assert!(matches!(
        commands[2],
        EngineCommand::SetSettings {
            slot: SettingsSlot::B,
            ..
        }
    ));
    assert!(
        matches!(&commands[3], EngineCommand::SetComparison(comparison) if *comparison == Comparison::before_after())
    );
    assert!(
        matches!(commands[4], EngineCommand::SetRemovedGain(gain) if gain == crate::removed_gain::RemovedGain::default())
    );
    assert!(
        matches!(
            commands[5],
            EngineCommand::SetScopes(ScopesTarget::Side(SideSource::SetA))
        ),
        "приборы по умолчанию — по набору A"
    );
    assert!(matches!(commands[6], EngineCommand::SetView(_)));
    assert_eq!(commands.len(), 7);
    // Каталога серий нет: окно показывает причину, а не молчит.
    assert!(matches!(state.catalog, CatalogState::Failed(_)));
    assert!(state.drain_commands().is_empty());
}

#[test]
fn comparison_mode_change_sends_once_and_same_mode_sends_nothing() {
    let root = TempRoot::new("mode");
    let mut state = state_in(&root);
    state.set_mode(ComparisonMode::TwoSetsSideBySide);
    let commands = state.drain_commands();
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        &commands[0],
        EngineCommand::SetComparison(comparison) if comparison.layout == ComparisonLayout::SideBySide
    ));
    state.set_mode(ComparisonMode::TwoSetsSideBySide);
    assert!(state.drain_commands().is_empty());
    state.set_path(IspPath::Viewfinder);
    state.set_path(IspPath::Viewfinder);
    assert_eq!(state.drain_commands().len(), 1);
}

#[test]
fn knob_edit_sends_the_edited_set_only_for_its_slot_and_only_on_change() {
    let root = TempRoot::new("edit");
    let mut state = state_in(&root);
    let edit = StageEdit::Knob {
        stage: ECHO,
        knob: WEIGHT,
        value: 0.8,
    };
    state.edit_settings(SettingsSlot::B, edit);
    let commands = state.drain_commands();
    assert_eq!(commands.len(), 1);
    let EngineCommand::SetSettings { slot, settings } = &commands[0] else {
        panic!("ожидался SetSettings");
    };
    assert_eq!(*slot, SettingsSlot::B);
    assert_eq!(settings, &state.set_b);
    // Набор A не тронут: различия A ↔ B теперь одна ручка.
    assert_eq!(state.difference_lines().len(), 1);
    state.edit_settings(SettingsSlot::B, edit);
    assert!(state.drain_commands().is_empty(), "то же значение не отправляется");
    state.edit_settings(
        SettingsSlot::A,
        StageEdit::Knob {
            stage: ECHO,
            knob: WEIGHT,
            value: 99.0,
        },
    );
    assert!(state.drain_commands().is_empty(), "плохое значение не отправляется");
    assert!(matches!(&state.notice, Some(Notice::Error(text)) if text.contains("history_weight")));
}

#[test]
fn viewport_and_probe_are_sent_only_when_they_change() {
    let root = TempRoot::new("viewport");
    let mut state = state_in(&root);
    state.set_viewport(AREA);
    state.set_viewport(AREA);
    state.set_probe(Some([5, 6]));
    state.set_probe(Some([5, 6]));
    state.set_probe(None);
    state.set_probe(None);
    let commands = state.drain_commands();
    assert_eq!(commands.len(), 3);
    assert!(matches!(commands[0], EngineCommand::SetViewport(extent) if extent == AREA));
    assert!(matches!(commands[1], EngineCommand::SetProbe(Some([5, 6]))));
    assert!(matches!(commands[2], EngineCommand::SetProbe(None)));
}

#[test]
fn wheel_zoom_keeps_the_pixel_under_cursor_and_fit_returns() {
    let root = TempRoot::new("zoom");
    let mut state = ready_state(&root);
    let cursor = [700, 300];
    let fit_panel = state
        .placement()
        .and_then(|placement| placement.panels[0])
        .expect("панель");
    let before = fit_panel.frame_point(cursor[0], cursor[1]);

    state.wheel_notches(1.0, Some(cursor));
    assert_eq!(state.view.zoom, Zoom::Percent(100));
    let zoomed_panel = state
        .placement()
        .and_then(|placement| placement.panels[0])
        .expect("панель");
    let after = zoomed_panel.frame_point(cursor[0], cursor[1]);
    assert!((before[0] - after[0]).abs() < 1e-9 && (before[1] - after[1]).abs() < 1e-9);
    let commands = state.drain_commands();
    assert!(matches!(commands.as_slice(), [EngineCommand::SetView(view)] if view.zoom == Zoom::Percent(100)));

    // Дробный щелчок ступени не даёт.
    state.wheel_notches(0.5, Some(cursor));
    assert!(state.drain_commands().is_empty());

    // В копилке осталось 0,5 щелчка: −1,5 даёт ровно одну ступень назад.
    state.wheel_notches(-1.5, Some(cursor));
    assert_eq!(state.view, ViewTransform::fit(FRAME));
}

#[test]
fn keyboard_zoom_uses_area_center_and_ignores_missing_series() {
    let root = TempRoot::new("keys");
    let mut state = state_in(&root);
    state.set_zoom(Zoom::Percent(200), None);
    assert!(state.drain_commands().is_empty(), "без серии масштаб не меняется");
    let mut state = ready_state(&root);
    state.set_zoom(Zoom::Percent(400), None);
    assert_eq!(state.view.zoom, Zoom::Percent(400));
    // Центр области — центр вписанного кадра: после увеличения в центре остаётся центр кадра
    // (с точностью до полпикселя окна: курсор — центр пикселя, а не его угол).
    assert!((state.view.center[0] - 2000.0).abs() < 4.0 && (state.view.center[1] - 1500.0).abs() < 4.0);
}

#[test]
fn series_change_resets_the_view_but_polling_the_same_series_does_not() {
    let root = TempRoot::new("sync");
    let mut state = ready_state(&root);
    state.set_zoom(Zoom::Percent(200), Some([100, 100]));
    state.drain_commands();
    state.sync_with_snapshot(&snapshot_with_series("s1"));
    assert_eq!(state.view.zoom, Zoom::Percent(200));
    assert!(state.drain_commands().is_empty());
    state.sync_with_snapshot(&snapshot_with_series("s2"));
    assert_eq!(state.view, ViewTransform::fit(FRAME));
    assert!(matches!(state.drain_commands().as_slice(), [EngineCommand::SetView(_)]));
}

#[test]
fn dragging_near_the_shutter_moves_it_and_elsewhere_pans_only_when_zoomed() {
    let root = TempRoot::new("drag");
    let mut state = ready_state(&root);
    // Шторка стоит на 500 px: нажатие рядом хватает её.
    state.begin_drag(505.0, 10.0);
    assert_eq!(state.drag_target(), DragTarget::Shutter);
    state.drag_by([100.0, 0.0], 750.0);
    let commands = state.drain_commands();
    assert!(matches!(
        commands.as_slice(),
        [EngineCommand::SetComparison(comparison)] if comparison.layout == ComparisonLayout::Shutter { split: 0.75 }
    ));
    state.end_drag();

    // Кадр вписан, нажатие вдали от шторки — тащить нечего.
    state.begin_drag(100.0, 10.0);
    assert_eq!(state.drag_target(), DragTarget::None);
    state.drag_by([50.0, 0.0], 150.0);
    assert!(state.drain_commands().is_empty());

    // Увеличили — тот же жест сдвигает вид: кадр едет за курсором, центр уходит влево.
    state.set_zoom(Zoom::Percent(200), None);
    let center_before = state.view.center;
    state.drain_commands();
    state.begin_drag(100.0, 10.0);
    assert_eq!(state.drag_target(), DragTarget::Pan);
    state.drag_by([100.0, 0.0], 200.0);
    assert_eq!(state.view.center[0], center_before[0] - 50.0);
    assert_eq!(state.view.center[1], center_before[1]);
    assert!(matches!(state.drain_commands().as_slice(), [EngineCommand::SetView(_)]));
}

#[test]
fn shutter_drag_in_a_mode_without_shutter_sends_nothing() {
    let root = TempRoot::new("noshutter");
    let mut state = ready_state(&root);
    state.set_mode(ComparisonMode::TwoSetsSideBySide);
    state.drain_commands();
    state.begin_drag(500.0, 10.0);
    state.drag_by([10.0, 0.0], 510.0);
    assert!(state.drain_commands().is_empty());
    let comparison = state.comparison();
    assert_eq!(comparison.source(Side::Left), crate::engine::api::SideSource::SetA);
}

#[test]
fn saving_and_loading_move_sets_between_file_and_slots() {
    let root = TempRoot::new("files");
    let mut state = state_in(&root);
    state.edit_settings(
        SettingsSlot::A,
        StageEdit::Activity {
            stage: ECHO,
            activity: StageActivity::Enabled,
        },
    );
    state.drain_commands();
    state.file_name = "mine".to_owned();
    state.save_set_a();
    assert!(matches!(&state.notice, Some(Notice::Info(text)) if text.contains("mine.json")));
    assert_eq!(state.files, ["mine.json"]);
    assert!(root.0.join("sets").join("mine.json").is_file());

    state.load_into(SettingsSlot::B);
    assert_eq!(state.set_b, state.set_a);
    let commands = state.drain_commands();
    assert!(matches!(
        commands.as_slice(),
        [EngineCommand::SetSettings {
            slot: SettingsSlot::B,
            ..
        }]
    ));

    state.file_name = "missing".to_owned();
    state.load_into(SettingsSlot::A);
    assert!(matches!(&state.notice, Some(Notice::Error(_))));
    assert!(state.drain_commands().is_empty(), "неудачная загрузка набор не меняет");
    assert_eq!(
        state.set_a.stage(ECHO).map(|stage| stage.activity()),
        Some(StageActivity::Enabled)
    );
}

#[test]
fn copy_a_to_b_sends_b_and_clears_the_differences() {
    let root = TempRoot::new("copy");
    let mut state = state_in(&root);
    state.edit_settings(
        SettingsSlot::A,
        StageEdit::Knob {
            stage: ECHO,
            knob: WEIGHT,
            value: 0.2,
        },
    );
    state.drain_commands();
    assert_eq!(state.difference_lines().len(), 1);
    state.copy_a_to_b();
    assert!(state.difference_lines().is_empty());
    assert!(matches!(
        state.drain_commands().as_slice(),
        [EngineCommand::SetSettings {
            slot: SettingsSlot::B,
            ..
        }]
    ));
}

#[test]
fn playback_helpers_choose_the_opposite_command() {
    let root = TempRoot::new("play");
    let mut state = state_in(&root);
    state.toggle_play(Some(PlayState::Playing));
    state.toggle_play(Some(PlayState::Paused));
    state.toggle_play(None);
    state.toggle_loop(LoopMode::Loop);
    state.set_tempo(Tempo::CHOICES[2]);
    let commands = state.drain_commands();
    assert!(matches!(commands[0], EngineCommand::Playback(PlaybackCommand::Pause)));
    assert!(matches!(commands[1], EngineCommand::Playback(PlaybackCommand::Play)));
    assert!(matches!(commands[2], EngineCommand::Playback(PlaybackCommand::Play)));
    assert!(matches!(
        commands[3],
        EngineCommand::Playback(PlaybackCommand::SetLoop(LoopMode::StopAtEnd))
    ));
    assert!(
        matches!(commands[4], EngineCommand::Playback(PlaybackCommand::SetTempo(tempo)) if tempo == Tempo::CHOICES[2])
    );
}

#[test]
fn a_new_frame_size_of_the_same_series_resets_the_view_to_fit() {
    let root = TempRoot::new("path-frame");
    let mut state = ready_state(&root);
    state.set_view(ViewTransform {
        zoom: Zoom::percent(400),
        center: [10.0, 10.0],
        rotation: crate::view::Rotation::None,
    });
    state.drain_commands();
    // Видоискатель: тот же кадр серии, но картинка вдвое меньше по каждой стороне.
    let half = PixelExtent {
        width: FRAME.width / 2,
        height: FRAME.height / 2,
    };
    let viewfinder = EngineSnapshot {
        frame_extent: Some(half),
        ..snapshot_with_series("s1")
    };
    state.sync_with_snapshot(&viewfinder);
    assert_eq!(state.view, ViewTransform::fit(half));
    assert!(
        state
            .drain_commands()
            .iter()
            .any(|command| matches!(command, EngineCommand::SetView(view) if *view == ViewTransform::fit(half))),
        "окно должно сообщить движку новый вид"
    );
    // Тот же снимок ещё раз — вид не трогается.
    state.sync_with_snapshot(&viewfinder);
    assert!(state.drain_commands().is_empty());
}

#[test]
fn a_new_series_starts_upright_like_the_phone_and_rotation_buttons_turn_the_view() {
    use crate::view::Rotation;
    let root = TempRoot::new("rotation");
    let mut state = state_in(&root);
    let mut portrait = snapshot_with_series("s1");
    if let Some(series) = portrait.series.as_mut() {
        series.upright_rotation = Rotation::Clockwise90;
    }
    state.sync_with_snapshot(&portrait);
    assert_eq!(state.view, ViewTransform::fit_rotated(FRAME, Rotation::Clockwise90));
    state.drain_commands();
    state.rotate(RotationDirection::Counterclockwise);
    assert_eq!(state.view.rotation, Rotation::None);
    assert!(
        state
            .drain_commands()
            .iter()
            .any(|command| matches!(command, EngineCommand::SetView(view) if view.rotation == Rotation::None))
    );
    state.rotate(RotationDirection::Counterclockwise);
    assert_eq!(state.view.rotation, Rotation::Clockwise270);
    // Смена пути той же серии (кадр вдвое меньше) вписывает заново, но поворот пользователя остаётся.
    let half = PixelExtent {
        width: FRAME.width / 2,
        height: FRAME.height / 2,
    };
    state.sync_with_snapshot(&EngineSnapshot {
        frame_extent: Some(half),
        ..portrait.clone()
    });
    assert_eq!(state.view, ViewTransform::fit_rotated(half, Rotation::Clockwise270));
}

#[test]
fn removed_gain_is_sent_only_when_it_changes_and_typed_values_are_clamped_into_range() {
    let root = TempRoot::new("removed-gain");
    let mut state = state_in(&root);
    state.drain_commands();
    state.set_removed_gain(crate::removed_gain::DEFAULT_REMOVED_GAIN);
    assert!(state.drain_commands().is_empty(), "то же усиление не уходит движку");
    state.set_removed_gain(500.0);
    let commands = state.drain_commands();
    assert_eq!(commands.len(), 1);
    assert!(
        matches!(commands[0], EngineCommand::SetRemovedGain(gain) if gain.factor() == crate::removed_gain::MAX_REMOVED_GAIN),
        "{commands:?}"
    );
    state.set_removed_gain(f32::NAN);
    let commands = state.drain_commands();
    assert!(
        matches!(commands[0], EngineCommand::SetRemovedGain(gain) if gain.factor() == crate::removed_gain::DEFAULT_REMOVED_GAIN),
        "не число — умолчание: {commands:?}"
    );
}

#[test]
fn choosing_the_removed_view_sends_a_comparison_with_the_removed_source_and_no_shutter() {
    let root = TempRoot::new("removed-mode");
    let mut state = state_in(&root);
    state.drain_commands();
    state.set_mode(ComparisonMode::RemovedBySetB);
    let commands = state.drain_commands();
    assert!(
        matches!(&commands[0], EngineCommand::SetComparison(comparison)
            if comparison.source(Side::Right) == crate::engine::api::SideSource::Removed(SettingsSlot::B)
                && comparison.layout == ComparisonLayout::Single(Side::Right)),
        "{commands:?}"
    );
}

#[test]
fn scopes_target_is_sent_only_on_change() {
    let root = TempRoot::new("scopes-target");
    let mut state = state_in(&root);
    state.drain_commands();
    state.set_scopes(ScopesTarget::Side(SideSource::SetA));
    assert!(state.drain_commands().is_empty());
    state.set_scopes(ScopesTarget::Off);
    let commands = state.drain_commands();
    assert!(
        matches!(commands[..], [EngineCommand::SetScopes(ScopesTarget::Off)]),
        "{commands:?}"
    );
}

#[test]
fn start_measures_sends_the_chosen_frame_count_or_the_automatic_split_and_cancel_goes_through() {
    let root = TempRoot::new("measures-start");
    let mut state = state_in(&root);
    state.drain_commands();
    state.start_measures();
    state.measured_frames = 7;
    state.reference_frames = 20;
    state.start_measures();
    state.cancel_measures();
    let commands = state.drain_commands();
    assert!(
        matches!(
            commands.as_slice(),
            [
                EngineCommand::StartMeasures(crate::engine::measure_api::MeasureRequest {
                    measured_frames: None,
                    reference_frames: None
                }),
                EngineCommand::StartMeasures(crate::engine::measure_api::MeasureRequest {
                    measured_frames: Some(7),
                    reference_frames: Some(20)
                }),
                EngineCommand::CancelMeasures,
            ]
        ),
        "{commands:?}"
    );
}

#[test]
fn start_preset_selects_the_view_the_tab_and_asks_for_measures_only_with_an_opened_series() {
    use crate::config::{StartPreset, StartTab, StartView};
    let root = TempRoot::new("start-preset");
    let preset = StartPreset {
        view: StartView::RemovedBySetA,
        tab: StartTab::Measures,
        run_measures: true,
        set_a_file: None,
        frame: Some(7),
        path: crate::config::StartPath::Quality,
        ..StartPreset::default()
    };
    let mut without_series = state_in(&root);
    without_series.drain_commands();
    without_series.apply_start_preset(&preset, false);
    assert_eq!(without_series.mode, ComparisonMode::RemovedBySetA);
    assert_eq!(without_series.bottom_tab, BottomTab::Measures);
    let commands = without_series.drain_commands();
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, EngineCommand::StartMeasures(_))),
        "{commands:?}"
    );

    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, EngineCommand::Playback(_))),
        "без серии перематывать некуда: {commands:?}"
    );

    let mut with_series = state_in(&root);
    with_series.drain_commands();
    with_series.apply_start_preset(&preset, true);
    let commands = with_series.drain_commands();
    assert!(
        matches!(commands.last(), Some(EngineCommand::StartMeasures(_))),
        "{commands:?}"
    );
}

#[test]
fn window_texts_avoid_glyphs_the_window_font_does_not_have() {
    // Шрифт окна (Ubuntu-Light + значки) не имеет стрелок «→ ← ⇒ ⟶ ⟷»: на их месте рисуется квадратик. «↔» и «»»
    // в шрифте есть (проверено по снимкам окна).
    const MISSING_GLYPHS: [char; 6] = ['→', '←', '⇒', '⟶', '⟷', '➜'];
    let sources = [
        include_str!("format.rs"),
        include_str!("measures_format.rs"),
        include_str!("measures_panel.rs"),
        include_str!("scopes_view.rs"),
        include_str!("panel.rs"),
        include_str!("transport.rs"),
        include_str!("facts.rs"),
        include_str!("comparison_mode.rs"),
        include_str!("knobs.rs"),
        include_str!("alignment_format.rs"),
        include_str!("alignment_panel.rs"),
        include_str!("stage_outcome_format.rs"),
    ];
    for source in sources {
        // Тексты в тестах (проверяющие самих себя) в расчёт не идут: смотрим только до блока тестов.
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for glyph in MISSING_GLYPHS {
            assert!(
                !production.contains(glyph),
                "в текстах окна есть «{glyph}», которого нет в шрифте"
            );
        }
    }
}
