//! Передача файлов под управлением владельца: пауза посреди передачи, съёмка, удаление, цена для съёмки.

use std::io::Read;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Barrier;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use camera_screen::SceneSharingSwitch;
use raw_series::scene::SceneId;

use super::telemetry::SharingPhase;
use super::test_support::{
    SharingRig, error_code_of, open_request, port_accepts_connections, request_to_end, wait_until,
};
use crate::scene_directory_fixtures::{add_closed_scene, add_unfinished_scene, add_unreadable_scene, files_on_disk};

/// Размер большого файла сцены: заведомо больше буферов сокета, чтобы передача шла многими шагами и медленный клиент
/// держал её посреди файла.
const BIG_FILE_BYTES: usize = 24 * 1024 * 1024;
const BIG_FILE: &str = "big.bin";

/// Закрытая сцена с большим файлом; возвращает содержимое большого файла.
fn add_scene_with_big_file(rig: &SharingRig, scene: &str) -> Vec<u8> {
    let directory = add_closed_scene(&rig.root, scene);
    let content: Vec<u8> = (0..BIG_FILE_BYTES)
        .map(|index| (index.wrapping_mul(31).wrapping_add(index >> 8) % 251) as u8)
        .collect();
    std::fs::write(directory.join(BIG_FILE), &content).expect("большой файл записан");
    content
}

fn big_file_path(scene: &str) -> String {
    format!("/v1/scenes/{scene}/files/{BIG_FILE}")
}

/// Читает из потока ровно `wanted` байт (сервер при этом остаётся посреди файла: клиент дальше не читает).
fn read_exactly(reader: &mut impl Read, wanted: usize) -> Vec<u8> {
    let mut buffer = vec![0_u8; wanted];
    reader.read_exact(&mut buffer).expect("начало файла пришло");
    buffer
}

#[test]
fn a_pause_mid_transfer_cuts_it_and_a_resumed_download_continues_from_the_same_byte() {
    let rig = SharingRig::new("transfer-pause");
    let original = add_scene_with_big_file(&rig, "scene-one");
    rig.handle.request(SceneSharingSwitch::On);
    let first_address = rig.wait_ready();

    let mut open = open_request(first_address, "GET", &big_file_path("scene-one"), None).expect("запрос");
    assert_eq!(open.head.status, 200);
    let mut received = read_exactly(&mut open.reader, 512 * 1024);

    rig.handle.app_paused();

    assert!(!port_accepts_connections(first_address), "пауза закрыла порт");
    let mut rest = Vec::new();
    let _ = open.reader.read_to_end(&mut rest);
    received.extend(rest);
    assert!(
        received.len() < original.len(),
        "передача оборвана паузой: получено {} из {}",
        received.len(),
        original.len()
    );
    assert_eq!(received, original[..received.len()], "до обрыва байты верные");

    rig.handle.app_resumed();
    let second_address = rig.wait_ready();
    let (head, tail) = request_to_end(
        second_address,
        "GET",
        &big_file_path("scene-one"),
        Some(&format!("bytes={}-", received.len())),
    )
    .expect("докачка");
    assert_eq!(head.status, 206, "докачка с того же места");
    received.extend(tail);
    assert_eq!(received, original, "после докачки файл совпал байт в байт");
}

#[test]
fn an_open_recording_freezes_the_body_and_the_rest_arrives_after_it_ends() {
    let rig = SharingRig::new("transfer-recording");
    let original = add_scene_with_big_file(&rig, "scene-one");
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    let active = rig
        .catalog
        .open_scene(SceneId::new("writing-now").expect("имя"))
        .expect("сцена открыта");
    assert_eq!(rig.handle.telemetry().phase, SharingPhase::WaitingForRecording);

    let mut open = open_request(address, "GET", &big_file_path("scene-one"), None).expect("запрос");
    assert_eq!(open.head.status, 200, "заголовок приходит сразу");
    open.reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(400)))
        .expect("срок чтения");
    let mut frozen = [0_u8; 4096];
    let during = open.reader.read(&mut frozen);
    assert!(
        matches!(&during, Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)),
        "пока сцена пишется, тело замерло без обрыва соединения: {during:?}"
    );

    drop(active);
    open.reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("срок чтения");
    let mut body = Vec::new();
    open.reader.read_to_end(&mut body).expect("остаток пришёл");
    assert_eq!(body, original, "после съёмки пришёл весь файл байт в байт");
    assert_eq!(rig.handle.telemetry().phase, SharingPhase::Serving);
}

#[test]
fn starting_a_recording_does_not_wait_for_a_transfer_in_flight() {
    let rig = SharingRig::new("transfer-start");
    add_scene_with_big_file(&rig, "scene-one");
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    let mut open = open_request(address, "GET", &big_file_path("scene-one"), None).expect("запрос");
    let _ = read_exactly(&mut open.reader, 64 * 1024);
    wait_until("передача идёт", || rig.handle.telemetry().connections == 1);

    let (sender, receiver) = mpsc::channel();
    let catalog = rig.catalog.clone();
    let starter = thread::spawn(move || {
        let opened = catalog.open_scene(SceneId::new("writing-now").expect("имя"));
        sender.send(opened.is_ok()).expect("итог старта");
        opened
    });
    let started = receiver.recv_timeout(Duration::from_secs(5));

    let _active = starter.join().expect("поток старта");
    assert_eq!(started, Ok(true), "старт съёмки не ждёт идущую раздачу");
    assert_eq!(rig.handle.telemetry().phase, SharingPhase::WaitingForRecording);
}

#[test]
fn deleting_over_the_network_removes_only_a_closed_scene_and_names_every_refusal() {
    let rig = SharingRig::new("transfer-delete");
    let closed = add_closed_scene(&rig.root, "closed-one");
    let unfinished = add_unfinished_scene(&rig.root, "unfinished-one");
    let unreadable = add_unreadable_scene(&rig.root, "unreadable-one");
    let writing = rig
        .catalog
        .open_scene(SceneId::new("writing-now").expect("имя"))
        .expect("сцена открыта");
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    let unfinished_before = files_on_disk(&unfinished).expect("файлы");
    let unreadable_before = files_on_disk(&unreadable).expect("файлы");

    let delete = |path: &str| {
        let (head, body) = request_to_end(address, "DELETE", path, None).expect("запрос");
        (head.status, body)
    };

    let (status, body) = delete("/v1/scenes/closed-one");
    assert_eq!(status, 200);
    let removed: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
    assert!(
        removed["removed_bytes"].as_u64().is_some_and(|bytes| bytes > 0),
        "освобождено > 0: {removed}"
    );
    assert!(!closed.exists(), "закрытая сцена исчезла с диска");

    for (path, expected_status, expected_code) in [
        ("/v1/scenes/writing-now", 409, "scene_recording"),
        ("/v1/scenes/unfinished-one", 409, "scene_unfinished"),
        ("/v1/scenes/unreadable-one", 409, "scene_unfinished"),
        ("/v1/scenes/no-such-scene", 404, "scene_absent"),
        ("/v1/scenes/..", 400, "invalid_name"),
        ("/v1/scenes/%2e%2e", 400, "invalid_name"),
        ("/v1/scenes/a%2Fb", 400, "invalid_name"),
        ("/v1/scenes/closed-one", 404, "scene_absent"),
    ] {
        let (status, body) = delete(path);
        assert_eq!(
            (status, error_code_of(&body).as_str()),
            (expected_status, expected_code),
            "{path}"
        );
    }
    assert!(writing.directory().exists(), "пишущаяся сцена цела");
    assert_eq!(
        files_on_disk(&unfinished).expect("файлы"),
        unfinished_before,
        "оборванная цела"
    );
    assert_eq!(
        files_on_disk(&unreadable).expect("файлы"),
        unreadable_before,
        "нечитаемая цела"
    );
}

#[test]
fn clear_scenes_and_a_network_delete_of_one_scene_never_produce_a_false_failure_over_http() {
    let rig = SharingRig::new("transfer-race");
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    for round in 0..10 {
        let scene = format!("closed-{round}");
        let directory = add_closed_scene(&rig.root, &scene);
        let start = Arc::new(Barrier::new(2));
        let cleaner = {
            let (cleaner, start) = (rig.catalog.cleaner(), Arc::clone(&start));
            thread::spawn(move || {
                start.wait();
                cleaner.clear_closed()
            })
        };
        let network = {
            let (start, path) = (Arc::clone(&start), format!("/v1/scenes/{scene}"));
            thread::spawn(move || {
                start.wait();
                request_to_end(address, "DELETE", &path, None).map(|(head, body)| (head.status, body))
            })
        };
        let cleared = cleaner.join().expect("очистка");
        let (status, body) = network.join().expect("запрос").expect("ответ получен");

        assert!(!directory.exists(), "круг {round}: сцена стёрта");
        assert_eq!(cleared.failed, 0, "круг {round}: очистка без ложного сбоя");
        let code = if status == 200 {
            String::new()
        } else {
            error_code_of(&body)
        };
        assert!(
            matches!(
                (status, code.as_str()),
                (200, _) | (409, "scene_being_removed") | (404, "scene_absent")
            ),
            "круг {round}: ответ {status} {code} — не ложный сбой"
        );
    }
}

#[test]
fn telemetry_counts_connections_and_bytes_of_a_real_download() {
    let rig = SharingRig::new("transfer-telemetry");
    let original = add_scene_with_big_file(&rig, "scene-one");
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    assert_eq!(rig.handle.telemetry().connections, 0);

    let (_, body) = request_to_end(address, "GET", &big_file_path("scene-one"), None).expect("скачано");

    assert_eq!(body, original);
    wait_until(
        "счётчик байт дорос до размера файла",
        || rig.handle.telemetry().bytes_sent >= original.len() as u64,
    );
    wait_until("соединение закрыто", || {
        rig.handle.telemetry().connections == 0
    });
}

#[test]
fn the_probe_service_answers_from_the_same_server() {
    let rig = SharingRig::new("transfer-probe");
    rig.handle.request(SceneSharingSwitch::On);
    let address: SocketAddr = rig.wait_ready();

    let mut open = open_request(address, "GET", "/v1/probe", None).expect("проба");
    let block = read_exactly(&mut open.reader, 128 * 1024);

    assert_eq!(open.head.status, 200);
    assert_eq!(block.len(), 128 * 1024, "проба отдаёт поток из памяти");
}
