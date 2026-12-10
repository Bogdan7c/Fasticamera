//! Тесты выбора цели записи [`ShellVideoEncoderPort`]: тип контейнера задаёт и расширение файла,
//! и MIME записи (иначе `MediaStore` хранит `video/mp4` у файла `.mov`).

use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{ContainerFormat, StorageDestination, UriRef};

use super::ShellVideoEncoderPort;

/// Достаёт `(имя файла, MIME)` из цели любого вида, не зависящей от `FilePath`.
fn name_and_mime(target: VideoOutputTarget) -> (String, String) {
    match target {
        VideoOutputTarget::MediaStore {
            display_name,
            mime_type,
            ..
        }
        | VideoOutputTarget::SafTree {
            display_name,
            mime_type,
            ..
        } => (display_name, mime_type),
        VideoOutputTarget::FilePath { path } => panic!("ожидалась MediaStore/SAF цель, получен путь {path}"),
    }
}

#[test]
fn media_store_target_for_mov_carries_quicktime_mime_matching_extension() {
    let target =
        ShellVideoEncoderPort::default_target_for(&StorageDestination::DefaultMediaStore, ContainerFormat::Mov);
    let (display_name, mime_type) = name_and_mime(target);
    assert!(display_name.ends_with(".mov"), "{display_name}");
    assert_eq!(mime_type, "video/quicktime");
}

#[test]
fn media_store_target_for_mp4_and_fragmented_mp4_carries_mp4_mime() {
    for container in [ContainerFormat::Mp4, ContainerFormat::FragmentedMp4] {
        let target = ShellVideoEncoderPort::default_target_for(&StorageDestination::DefaultMediaStore, container);
        let (display_name, mime_type) = name_and_mime(target);
        assert!(display_name.ends_with(".mp4"), "{display_name}");
        assert_eq!(mime_type, "video/mp4");
    }
}

#[test]
fn saf_targets_use_the_same_container_mime_as_media_store() {
    let folder = UriRef::try_from("content://tree/primary%3ADCIM".to_owned()).expect("uri");
    for destination in [
        StorageDestination::CustomSafFolder(folder.clone()),
        StorageDestination::UsbOtgSaf(folder),
    ] {
        let (display_name, mime_type) = name_and_mime(ShellVideoEncoderPort::default_target_for(
            &destination,
            ContainerFormat::Mov,
        ));
        assert!(display_name.ends_with(".mov"));
        assert_eq!(mime_type, "video/quicktime");
    }
}

#[test]
fn container_extension_and_mime_agree_for_every_container() {
    for container in [
        ContainerFormat::Mp4,
        ContainerFormat::Mov,
        ContainerFormat::FragmentedMp4,
    ] {
        let expected_mime = match container.file_extension() {
            "mov" => "video/quicktime",
            "mp4" => "video/mp4",
            other => panic!("неожиданное расширение {other}"),
        };
        assert_eq!(container.mime_type(), expected_mime, "{container:?}");
    }
}
