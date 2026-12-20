//! Состояние владельца раздачи: устаревшая нить не может переписать факт нового поколения.

use std::sync::Arc;

use camera_screen::{SceneSharingStatus, SceneSharingSwitch};
use lan_share::{SceneShelf, ShareIdentity};

use super::*;
use crate::lan_sharing::test_support::{FixedAddresses, loopback_settings, wait_until};
use crate::scene_directory_fixtures::ScratchRoot;
use crate::scene_recording::SceneCatalog;

#[test]
fn a_status_from_an_outdated_generation_is_refused_and_the_current_one_is_accepted() {
    let root = ScratchRoot::new("control-generation");
    // Wi-Fi нет: нить владельца честно отвечает «нет сети» и сервер не открывает.
    let control = Control::new(
        SharingParts {
            shelf: Arc::new(SceneCatalog::new(root.path().to_path_buf())) as Arc<dyn SceneShelf>,
            identity: ShareIdentity {
                package: "dev.fasticamera.test".to_owned(),
                device: "Test Phone".to_owned(),
            },
            settings: loopback_settings(),
            addresses: FixedAddresses::new(None),
        },
        SceneSharingSwitch::On,
    );
    wait_until("нить сообщила «нет сети»", || {
        control.status_snapshot().1 == SceneSharingStatus::NoNetwork
    });
    let outdated_generation = control.generation_for_tests();

    // Человек выключил и снова включил: поколение сменилось.
    control.set_intent(SceneSharingSwitch::Off);
    control.set_intent(SceneSharingSwitch::On);
    let current_generation = control.generation_for_tests();
    assert_ne!(
        outdated_generation, current_generation,
        "каждая смена желаемого начинает новое поколение"
    );

    let stale = SceneSharingStatus::Ready {
        address: "10.0.0.9:1".to_owned(),
    };
    assert!(
        !control.publish(outdated_generation, stale.clone()),
        "устаревшее поколение отвергнуто"
    );
    assert_ne!(control.status_snapshot().1, stale, "устаревший факт экран не увидел");
    assert!(
        control.publish(current_generation, stale.clone()),
        "текущее поколение принято"
    );
    assert_eq!(control.status_snapshot().1, stale);

    control.terminate(std::time::Duration::from_secs(3));
}
