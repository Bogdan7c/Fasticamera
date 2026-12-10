//! Факты горизонта через НАСТОЯЩУЮ сборку экрана сервисом (`CameraScreenService::install` → `build_source`): рендер
//! публикует отчёт на свою доску, а индикатор уровня на установленном экране его показывает. Сборка источника экрана
//! — единственное место, где наблюдатель фактов подключён к доске рендера: без этой связки экран в `VIDEO + Horizon`
//! молчит, а тесты со стендом (он собирает наблюдателя сам) этого не заметили бы.

use camera_screen::modes::CaptureMode;
use camera_screen::{HorizonLevelStatus, ScreenAction};
use render_loop::viewfinder::{
    AppliedDisplayRoll, HorizonFactsBoard, HorizonLeveling, HorizonReport, VideoHorizonFacts,
};
use video_contract::StabilizationMode;

use super::*;

/// Снимок настроек, где стабилизация видео — `Horizon` (как у владельца, выбравшего «Horizon» в быстрых настройках).
fn horizon_settings() -> ScreenAction {
    let mut settings = settings_contract::AppSettings::default();
    settings.video.stabilization.mode = StabilizationMode::Horizon;
    ScreenAction::SettingsFactsChanged(std::sync::Arc::new(settings_contract::SettingsSnapshot {
        generation: settings_contract::SettingsGeneration::INITIAL.next(),
        settings,
        persistence: settings_contract::PersistenceState::Saved,
        warnings: Vec::new(),
    }))
}

fn render_report(counter_rotation_rad: f64, residual_deg: f64) -> HorizonReport {
    let residual_rad = residual_deg.to_radians();
    HorizonReport {
        horizon: VideoHorizonFacts {
            counter_rotation_rad,
            file_tilt_rad: Some(residual_rad),
            leveling: HorizonLeveling::AtLimit {
                residual_roll_rad: residual_rad,
            },
            missing_reference: false,
        },
        display_roll: Some(AppliedDisplayRoll {
            screen_clockwise_rad: counter_rotation_rad as f32,
            zoom: 1.2,
        }),
    }
}

fn level_reading(harness: &Harness) -> Option<camera_screen::HorizonLevelReading> {
    harness
        .router
        .camera_screen()
        .report()
        .expect("отчёт экрана")
        .horizon_level
}

#[test]
fn a_horizon_report_published_by_render_reaches_the_level_indicator_of_the_installed_screen() {
    let (mut harness, mut clock) = ready_screen();
    let board: HorizonFactsBoard = harness.render.horizon_facts_board();

    // Приложение в режиме VIDEO со стабилизацией Horizon (настройки и выбор режима приходят экрану как обычно).
    harness.router.camera_screen.send_action(horizon_settings());
    harness
        .router
        .camera_screen
        .send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    clock.frames(&harness, 3);
    assert_eq!(level_reading(&harness), None, "рендер фактов не публиковал: линии нет");

    // Рендер публикует кадр с упором в предел 8°: экран держит его дольше порога дебаунса и подтверждает «предел».
    board.publish(Some(render_report(0.2, 8.0)));
    clock.frames(&harness, 80);
    let reading = level_reading(&harness).expect("факты доски дошли до индикатора установленного экрана");
    assert_eq!(reading.status, HorizonLevelStatus::AtLimit);
    assert!(
        (f64::from(reading.counter_rotation_rad) - 0.2).abs() < 1e-6,
        "угол поворота показа из рендера: {reading:?}"
    );
    assert!(
        (f64::from(reading.file_tilt_rad.expect("наклон есть")) - 8.0_f64.to_radians()).abs() < 1e-5,
        "остаток из рендера: {reading:?}"
    );

    // Рендер снял путь (на доске «фактов нет»): линия пропадает, а не висит на последнем кадре.
    board.publish(None);
    clock.frames(&harness, 3);
    assert_eq!(level_reading(&harness), None);
}
