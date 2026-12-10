//! Потолок выдержки видео ради резкости (`Settings → Video › Crisp motion shutter`): строка страницы → хранилище →
//! исполнитель настроек → команда движку.

use camera_contract::three_a::MotionShutterCap;
use camera_screen::SettingsPage;
use camera_screen::settings_page::ToggleTarget;
use settings_contract::{MotionShutterCapSetting, SettingChange, SettingItem, VideoQuickChoice};
use ui_kit::list::SwitchState;
use video_contract::StabilizationMode;

use super::stand::Stand;

const STABILIZATION_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoStabilizationMode);

fn last_cap(stand: &Stand) -> Option<MotionShutterCap> {
    stand.motion_cap_commands.lock().unwrap().last().copied()
}

fn choose_stabilization(stand: &mut Stand, mode: StabilizationMode) {
    stand.open_subpage(SettingsPage::Video, STABILIZATION_PAGE);
    stand.choose(
        STABILIZATION_PAGE,
        SettingChange::VideoDefault(VideoQuickChoice::Stabilization(mode)),
    );
    stand.back();
}

#[test]
fn the_motion_shutter_switch_decides_whether_action_and_horizon_cap_the_exposure() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    // Умолчание — потолок включён: Action и Horizon его получают, Standard нет.
    stand.change_settings(|s| choose_stabilization(s, StabilizationMode::Action));
    assert_eq!(last_cap(&stand), Some(MotionShutterCap::ACTION_AND_HORIZON));
    stand.change_settings(|s| choose_stabilization(s, StabilizationMode::Standard));
    assert_eq!(last_cap(&stand), Some(MotionShutterCap::Off));

    // Строка на странице выключает потолок: Action больше его не получает.
    stand.change_settings(|s| {
        s.set_toggle(
            SettingsPage::Video,
            ToggleTarget::VideoMotionShutterCap,
            SwitchState::Off,
        );
        choose_stabilization(s, StabilizationMode::Action);
    });
    assert_eq!(
        stand.store.snapshot().settings.video.motion_shutter_cap,
        MotionShutterCapSetting::Off
    );
    assert_eq!(
        last_cap(&stand),
        Some(MotionShutterCap::Off),
        "в Action потолок выключен настройкой"
    );
    stand.change_settings(|s| choose_stabilization(s, StabilizationMode::Horizon));
    assert_eq!(last_cap(&stand), Some(MotionShutterCap::Off), "и в Horizon тоже");

    // Включаем обратно — потолок вернулся сразу, без перезапуска.
    stand.change_settings(|s| {
        s.set_toggle(
            SettingsPage::Video,
            ToggleTarget::VideoMotionShutterCap,
            SwitchState::On,
        );
    });
    assert_eq!(last_cap(&stand), Some(MotionShutterCap::ACTION_AND_HORIZON));
}
