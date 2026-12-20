//! Заслонка «идёт съёмка»: тело файла замирает, соединение живёт, после съёмки приходит остаток.

mod common;

use std::sync::Arc;

use common::{
    FakeShelf, HttpClient, SILENCE_WINDOW, assert_same_bytes, pattern_bytes, start_scene_server, test_config,
};
use lan_share::{DEFAULT_MAX_CONNECTIONS, LanShareConfig, ShelfSceneState};

const PATH: &str = "/v1/scenes/closed/files/series.json";
/// Сколько файлов ПК качает одновременно самое большее (`MAX_STREAMS` в `scripts/raw_series_pull_config.py`).
const PC_MAX_PARALLEL_DOWNLOADS: usize = 8;

#[test]
fn file_body_waits_for_recording_then_arrives_byte_for_byte() {
    let shelf = Arc::new(FakeShelf::new());
    let content = pattern_bytes(1_000_003);
    shelf.add_scene("closed", ShelfSceneState::Closed, &[("series.json", content.clone())]);
    shelf.set_waiting_for_recording(true);
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    // Заголовок приходит сразу: сервер принял запрос и сообщил длину.
    client.send_request("GET", PATH, &[]);
    let head = client.read_head().expect("заголовок ответа");
    assert_eq!(head.status, 200);
    assert_eq!(head.content_length(), content.len() as u64);
    // Тело замерло, а соединение живо.
    assert!(
        client.stays_silent_for(SILENCE_WINDOW),
        "пока идёт съёмка, байты тела не идут"
    );
    assert_eq!(server.stats().active_connections, 1);
    assert_eq!(server.stats().bytes_sent, 0);

    // Пока тело ждёт, другое соединение получает ответы сразу, и статус говорит о ожидании.
    let mut other = HttpClient::connect(server.port());
    assert_eq!(other.get("/v1/info").json()["scene_files"], "waiting_for_recording");
    assert_eq!(other.get("/v1/scenes").json()["scenes"][0]["id"], "closed");

    // Съёмка закончилась: остаток приходит байт в байт на том же соединении.
    shelf.set_waiting_for_recording(false);
    let body = client.read_body(content.len()).expect("тело после съёмки");
    assert_same_bytes(&body, &content, "файл после ожидания");
    let after = client.get("/v1/info");
    assert_eq!(after.json()["scene_files"], "ready");
}

#[test]
fn recording_that_starts_mid_transfer_pauses_the_rest_and_loses_nothing() {
    const LENGTH: u64 = 192 * 1024 * 1024;
    const TAIL_MARKER: &[u8] = b"END-OF-FILE-MARKER";
    let shelf = Arc::new(FakeShelf::new());
    shelf.add_sparse_scene("closed", "series.json", LENGTH, TAIL_MARKER);
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    client.send_request("GET", PATH, &[]);
    let head = client.read_head().expect("заголовок ответа");
    assert_eq!(head.content_length(), LENGTH);
    // Начинается съёмка; клиент до этого не читал, и сервер не мог отдать больше буферов сокета.
    shelf.set_waiting_for_recording(true);
    let received_before_pause = client.drain_until_silent(SILENCE_WINDOW);
    assert!(
        received_before_pause < LENGTH,
        "файл не должен дойти до конца во время съёмки, пришло {received_before_pause}"
    );
    assert_eq!(server.stats().active_connections, 1, "соединение живо");

    shelf.set_waiting_for_recording(false);
    let (received_after_pause, tail) = client
        .drain_counting(LENGTH - received_before_pause)
        .expect("остаток тела");
    assert_eq!(
        received_before_pause + received_after_pause,
        LENGTH,
        "ни байта не потеряно и не прислано лишнего"
    );
    assert!(tail.ends_with(TAIL_MARKER), "файл дошёл до метки в конце");
}

/// Стык с ПК: все потоки заняты и замерли из-за съёмки, а ПК отдельным соединением спрашивает, обрыв это или
/// ожидание. Получи он отказ «мест нет», ожидание съёмки выглядело бы как обрыв связи.
#[test]
fn default_limit_leaves_room_to_ask_why_all_parallel_downloads_went_silent() {
    let shelf = Arc::new(FakeShelf::new());
    shelf.add_scene(
        "closed",
        ShelfSceneState::Closed,
        &[("series.json", pattern_bytes(4096))],
    );
    shelf.set_waiting_for_recording(true);
    let config = LanShareConfig {
        max_connections: DEFAULT_MAX_CONNECTIONS,
        ..test_config()
    };
    let server = start_scene_server(&shelf, config);
    let mut downloads: Vec<HttpClient> = (0..PC_MAX_PARALLEL_DOWNLOADS)
        .map(|_| {
            let mut client = HttpClient::connect(server.port());
            client.send_request("GET", PATH, &[]);
            assert_eq!(client.read_head().expect("заголовок ответа").status, 200);
            client
        })
        .collect();

    let answer = HttpClient::connect(server.port()).get("/v1/info");

    assert_eq!(answer.status, 200, "вопрос о причине молчания получил отказ");
    assert_eq!(answer.json()["scene_files"], "waiting_for_recording");
    shelf.set_waiting_for_recording(false);
    for client in &mut downloads {
        assert_eq!(client.read_body(4096).expect("тело после съёмки").len(), 4096);
    }
}
