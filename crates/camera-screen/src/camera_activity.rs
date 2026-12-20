//! Чего экран хочет от камеры (решение 350, FR106): ОДНО место, где все причины паузы сходятся в пожелание.
//!
//! Отдельный файл, а не `state.rs`: тот у предела размера, а вопрос самостоятельный и ему нужны сразу затвор, факты
//! видео, страница настроек и раздача.
//!
//! # Приоритет причин (сверху вниз)
//! 1. Затвору нужна живая камера (снимок или запись не закончены, [`ShutterState::needs_live_camera`]) — `Live`,
//!    даже при открытой странице: остановка потока провалила бы съёмку.
//! 2. Открыта страница настроек — `PausedForSettings` (решение 350): та же пауза, что и раньше, со всеми её правилами.
//! 3. Раздача сцен просит паузу ([`SettingsView::sharing_asks_for_pause`]) и камера свободна
//!    ([`ScreenState::camera_is_occupied`]) — `PausedForSharing`.
//! 4. Иначе — `Live`.
//!
//! Снятие одной причины не снимает другую: закрыли страницу под включённой раздачей — пожелание из
//! `PausedForSettings` становится `PausedForSharing`, камера остаётся на паузе; выключили раздачу под открытой
//! страницей — остаётся `PausedForSettings`.

use crate::settings_view::CameraActivityWish;
use crate::shutter::ShutterState;
use crate::state::ScreenState;
use crate::video::QuickTakePhase;
use video_contract::RecordingState;

impl ScreenState {
    /// Чего экран хочет от камеры. Уровневый запрос: приложение читает его каждый кадр, как `white_tracking_hold()`.
    ///
    /// Пока снимок ещё добирает кадры (затвор не `Idle`, см. [`crate::shutter::ShutterState::needs_live_camera`]),
    /// пожелание остаётся `Live` даже при открытой странице: пауза остановила бы повторяющийся запрос и провалила бы
    /// вспышку или серию. Как только кадры захвачены (`CaptureSecured`), пожелание становится паузой.
    pub fn camera_activity_wish(&self) -> CameraActivityWish {
        if self.shutter().needs_live_camera() {
            return CameraActivityWish::Live;
        }
        if self.settings_view().camera_activity_wish().is_paused() {
            return CameraActivityWish::PausedForSettings;
        }
        if self.settings_view().sharing_asks_for_pause() && !self.camera_is_occupied() {
            return CameraActivityWish::PausedForSharing;
        }
        CameraActivityWish::Live
    }

    /// Стоит ли камера на паузе ради раздачи сцен (по пожеланию): по нему экран честно пишет «Preview paused» и
    /// показывает затвор недоступным. Под страницей настроек — `false`: там действует её собственная пауза и вид не
    /// меняется.
    pub fn is_preview_paused_for_sharing(&self) -> bool {
        self.camera_activity_wish() == CameraActivityWish::PausedForSharing
    }

    /// Занята ли камера делом, которое пауза сломала бы: останавливать её нельзя, пока оно не кончилось.
    ///
    /// Уход камеры из `Live` (тёплая пауза экрану видна как «стартует») отменяет отсчёт таймера и останавливает
    /// запись (`apply_not_live`), поэтому «занято» шире, чем `needs_live_camera`:
    /// * затвор не в покое — отсчёт таймера, снимок, серия, запись;
    /// * старт записи ждёт подтверждения рекордера;
    /// * идёт QuickTake;
    /// * запись ещё дописывается: затвор уходит в `Idle` РАНЬШЕ службы (`RecordingState::Stopping`), и пауза в этом
    ///   окне оборвала бы финализацию файла.
    pub fn camera_is_occupied(&self) -> bool {
        self.shutter() != ShutterState::Idle
            || self.video().is_start_pending()
            || self.video().quicktake() != QuickTakePhase::Inactive
            || matches!(
                self.video().facts().recording_state,
                RecordingState::Recording | RecordingState::Paused | RecordingState::Stopping
            )
    }
}
