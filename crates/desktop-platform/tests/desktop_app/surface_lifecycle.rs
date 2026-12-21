//! Уход и возврат поверхности не роняют рендер: поверхность пересоздаётся так же, как при возврате приложения на
//! телефоне (`onPause` + `surfaceDestroyed`, затем `surfaceCreated` + `onResume`). Это путь сворачивания окна.

use std::time::Duration;

use desktop_platform::app::control::ControlError;
use desktop_platform::app::display::HeadlessWindow;
use render_loop::vulkan_backend::ScreenSnapshotError;
use shell_contract::surface::SurfaceReleaseOutcome;

use super::support::{DataDir, WITHDRAW_TIMEOUT, changed_pixels, gpu_turn, launch_and_show, snapshot_at_rest, stop};

/// Короткий срок снимка без поверхности: кадров нет, ответ — «срок вышел», а не вечное ожидание.
const NO_SURFACE_SNAPSHOT: Duration = Duration::from_millis(400);

#[test]
fn withdrawn_and_returned_surface_is_recreated_and_shows_the_same_screen() {
    let _turn = gpu_turn();
    let data = DataDir::new("lifecycle");
    let Some(app) = launch_and_show(&data) else { return };
    let before = snapshot_at_rest(&app.control);

    for cycle in 0..3 {
        let released = app.control.withdraw_screen(WITHDRAW_TIMEOUT).expect("уход поверхности");
        assert_eq!(
            released,
            SurfaceReleaseOutcome::Confirmed,
            "цикл {cycle}: рендер отпустил поверхность"
        );
        assert!(matches!(
            app.control.snapshot(NO_SURFACE_SNAPSHOT),
            Err(ControlError::Snapshot(ScreenSnapshotError::Timeout { .. }))
        ));
        assert!(matches!(
            app.control.withdraw_screen(WITHDRAW_TIMEOUT),
            Err(ControlError::Surface(_))
        ));
        app.control
            .show_screen(Box::new(HeadlessWindow))
            .expect("возврат поверхности");
        let after = snapshot_at_rest(&app.control);
        assert_eq!(
            changed_pixels(&before, &after, (0, 0, 1080, 2412)),
            0,
            "цикл {cycle}: после возврата тот же экран"
        );
    }
    stop(app);
}
