//! Раздача файлов сцен по настоящему сокету: байты, диапазоны, ошибки, имена, keep-alive.

mod common;

use std::sync::Arc;

use common::{
    FakeShelf, ForcedOpenError, HttpClient, assert_same_bytes, pattern_bytes, start_scene_server, test_config,
};
use lan_share::ShelfSceneState;

/// Размер файла не кратен ни шагу отправки (64 КиБ), ни странице: проверяем и хвост.
const FILE_BYTES: usize = 3 * 1024 * 1024 + 17;

fn shelf_with_series() -> (Arc<FakeShelf>, Vec<u8>) {
    let shelf = Arc::new(FakeShelf::new());
    let content = pattern_bytes(FILE_BYTES);
    shelf.add_scene(
        "20261219T064114Z",
        ShelfSceneState::Closed,
        &[("series.json", content.clone())],
    );
    (shelf, content)
}

#[test]
fn whole_file_arrives_byte_for_byte() {
    let (shelf, content) = shelf_with_series();
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    let response = client.get("/v1/scenes/20261219T064114Z/files/series.json");

    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-length"), Some(FILE_BYTES.to_string().as_str()));
    assert_eq!(response.header("accept-ranges"), Some("bytes"));
    assert_same_bytes(&response.body, &content, "файл целиком");
    assert!(server.stats().bytes_sent >= FILE_BYTES as u64);
}

#[test]
fn open_ended_range_returns_exactly_the_tail_from_the_middle() {
    let (shelf, content) = shelf_with_series();
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());
    // Смещение не кратно шагу и странице: ошибка «на единицу» здесь видна.
    let start = 1_234_567usize;

    let response = client.get_range(
        "/v1/scenes/20261219T064114Z/files/series.json",
        &format!("bytes={start}-"),
    );

    assert_eq!(response.status, 206);
    let expected_range = format!("bytes {start}-{}/{FILE_BYTES}", FILE_BYTES - 1);
    assert_eq!(response.header("content-range"), Some(expected_range.as_str()));
    assert_eq!(
        response.header("content-length"),
        Some((FILE_BYTES - start).to_string().as_str())
    );
    assert_same_bytes(&response.body, &content[start..], "хвост файла с середины");
}

#[test]
fn closed_range_returns_inclusive_slice_and_clamps_end_past_file() {
    let (shelf, content) = shelf_with_series();
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());
    let path = "/v1/scenes/20261219T064114Z/files/series.json";

    let slice = client.get_range(path, "bytes=100-199");
    assert_eq!(slice.status, 206);
    assert_eq!(
        slice.header("content-range"),
        Some(format!("bytes 100-199/{FILE_BYTES}").as_str())
    );
    assert_same_bytes(&slice.body, &content[100..200], "срез 100–199");

    let single = client.get_range(path, "bytes=0-0");
    assert_eq!(single.status, 206);
    assert_same_bytes(&single.body, &content[..1], "один байт");

    let clamped = client.get_range(path, &format!("bytes={}-{}", FILE_BYTES - 10, FILE_BYTES * 2));
    assert_eq!(clamped.status, 206);
    assert_eq!(
        clamped.header("content-range"),
        Some(format!("bytes {}-{}/{FILE_BYTES}", FILE_BYTES - 10, FILE_BYTES - 1).as_str())
    );
    assert_same_bytes(&clamped.body, &content[FILE_BYTES - 10..], "конец с обрезкой");
}

#[test]
fn unsatisfiable_and_unsupported_ranges_get_416_with_total_length() {
    let (shelf, _content) = shelf_with_series();
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());
    let path = "/v1/scenes/20261219T064114Z/files/series.json";

    for range in [
        format!("bytes={FILE_BYTES}-"),         // ровно длина файла
        format!("bytes={}-", FILE_BYTES + 500), // дальше конца
        "bytes=-500".to_string(),               // суффикс: не поддерживается
        "bytes=0-1,5-6".to_string(),            // несколько диапазонов
        "bytes=9-3".to_string(),                // конец раньше начала
    ] {
        let response = client.get_range(path, &range);
        assert_eq!(response.status, 416, "диапазон {range}");
        assert_eq!(response.error_code(), "range_not_satisfiable", "диапазон {range}");
        assert_eq!(
            response.header("content-range"),
            Some(format!("bytes */{FILE_BYTES}").as_str()),
            "диапазон {range}"
        );
    }
    // Соединение пережило ошибки и отдаёт файл.
    assert_eq!(client.get_range(path, "bytes=0-9").status, 206);
}

#[test]
fn several_connections_download_different_files_at_the_same_time() {
    let shelf = Arc::new(FakeShelf::new());
    let contents: Vec<Vec<u8>> = (0..4).map(|index| pattern_bytes(1_000_000 + index * 7_919)).collect();
    for (index, content) in contents.iter().enumerate() {
        shelf.add_scene(
            &format!("scene-{index}"),
            ShelfSceneState::Closed,
            &[("series.json", content.clone())],
        );
    }
    let server = start_scene_server(&shelf, test_config());
    let port = server.port();

    let downloads: Vec<_> = (0..contents.len())
        .map(|index| {
            std::thread::spawn(move || {
                let mut client = HttpClient::connect(port);
                client.get(&format!("/v1/scenes/scene-{index}/files/series.json"))
            })
        })
        .collect();

    let mut expected_total = 0u64;
    for (content, download) in contents.iter().zip(downloads) {
        let response = download.join().expect("поток скачивания завершился");
        assert_eq!(response.status, 200);
        assert_same_bytes(&response.body, content, "параллельная загрузка");
        expected_total += content.len() as u64;
    }
    assert!(server.stats().bytes_sent >= expected_total);
    assert!(server.stats().accepted_connections >= 4);
}

#[test]
fn info_and_scene_list_describe_the_shelf() {
    let shelf = Arc::new(FakeShelf::new());
    shelf.add_scene(
        "b-closed",
        ShelfSceneState::Closed,
        &[("series.json", vec![1; 20_000]), ("raw.bin", vec![2; 5])],
    );
    shelf.add_scene(
        "a-unfinished",
        ShelfSceneState::Unfinished,
        &[("series.json", vec![3; 10])],
    );
    shelf.add_scene(
        "c-recording",
        ShelfSceneState::Recording,
        &[("series.json", vec![4; 10])],
    );
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    let info = client.get("/v1/info").json();
    assert_eq!(info["service"], "fasticamera-lan-share");
    assert_eq!(info["protocol"], 1);
    assert_eq!(info["package"], "dev.fasticamera.test");
    assert_eq!(info["device"], "Test Phone");
    assert_eq!(info["scene_files"], "ready");

    let list = client.get("/v1/scenes").json();
    let scenes = list["scenes"].as_array().expect("список сцен");
    let ids: Vec<&str> = scenes.iter().map(|scene| scene["id"].as_str().expect("id")).collect();
    assert_eq!(ids, ["a-unfinished", "b-closed", "c-recording"], "порядок по id");
    assert_eq!(scenes[0]["state"], "unfinished");
    assert_eq!(scenes[1]["state"], "closed");
    assert_eq!(scenes[1]["files"][0]["name"], "series.json");
    assert_eq!(scenes[1]["files"][0]["bytes"], 20_000);
    assert_eq!(scenes[1]["files"][1]["name"], "raw.bin");
    assert_eq!(scenes[2]["state"], "recording");
    assert_eq!(
        scenes[2]["files"],
        serde_json::json!([]),
        "у пишущейся сцены список файлов пуст"
    );
}

#[test]
fn errors_carry_their_own_status_and_code() {
    let (shelf, _content) = shelf_with_series();
    shelf.add_scene("writing", ShelfSceneState::Recording, &[]);
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    let cases: [(&str, &str, u16, &str); 8] = [
        ("GET", "/v1/nothing", 404, "not_found"),
        ("GET", "/", 404, "not_found"),
        ("GET", "/v1/scenes/missing/files/series.json", 404, "scene_absent"),
        (
            "GET",
            "/v1/scenes/20261219T064114Z/files/missing.bin",
            404,
            "file_absent",
        ),
        (
            "POST",
            "/v1/scenes/20261219T064114Z/files/series.json",
            405,
            "method_not_allowed",
        ),
        ("PUT", "/v1/info", 405, "method_not_allowed"),
        ("GET", "/v1/scenes/20261219T064114Z", 405, "method_not_allowed"),
        ("GET", "/v1/scenes/writing/files/series.json", 409, "scene_recording"),
    ];
    for (method, path, status, code) in cases {
        let response = client.request(method, path, &[]);
        assert_eq!(response.status, status, "{method} {path}");
        assert_eq!(response.error_code(), code, "{method} {path}");
        assert!(
            response.json()["message"].as_str().is_some_and(|text| !text.is_empty()),
            "{method} {path}: нужен текст по-русски"
        );
    }
    assert_eq!(client.request("POST", "/v1/info", &[]).header("allow"), Some("GET"));
    assert_eq!(
        client.request("GET", "/v1/scenes/x", &[]).header("allow"),
        Some("DELETE")
    );
}

#[test]
fn shelf_errors_each_map_to_their_own_code() {
    let (shelf, _content) = shelf_with_series();
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    shelf.force_open_error(ForcedOpenError::BeingRemoved);
    let removing = client.get("/v1/scenes/20261219T064114Z/files/series.json");
    assert_eq!(
        (removing.status, removing.error_code().as_str()),
        (409, "scene_being_removed")
    );

    shelf.force_open_error(ForcedOpenError::Storage);
    let broken_disk = client.get("/v1/scenes/20261219T064114Z/files/series.json");
    assert_eq!(
        (broken_disk.status, broken_disk.error_code().as_str()),
        (500, "storage_failure")
    );

    shelf.reject_name("weird-name");
    let rejected = client.get("/v1/scenes/20261219T064114Z/files/weird-name");
    assert_eq!((rejected.status, rejected.error_code().as_str()), (400, "invalid_name"));
    // Полка получила имя именно в том виде, как его прислали.
    assert_eq!(
        shelf.open_calls().last(),
        Some(&("20261219T064114Z".to_string(), "weird-name".to_string()))
    );
}

#[test]
fn dangerous_names_are_refused_before_they_reach_the_shelf() {
    let (shelf, _content) = shelf_with_series();
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    for path in [
        "/v1/scenes/20261219T064114Z/files/..",
        "/v1/scenes/20261219T064114Z/files/%2e%2e",
        "/v1/scenes/20261219T064114Z/files/%2E%2E",
        "/v1/scenes/20261219T064114Z/files/..%2Fsecret",
        "/v1/scenes/20261219T064114Z/files/a%2Fb",
        "/v1/scenes/..%2F..%2Fetc/files/passwd",
        "/v1/scenes/%2e%2e/files/series.json",
        "/v1/scenes/20261219T064114Z/files/a%5Cb",
        "/v1/scenes/20261219T064114Z/files/a%00b",
        "/v1/scenes/20261219T064114Z/files/", // пустое имя
    ] {
        let response = client.get(path);
        assert_eq!(response.status, 400, "{path}");
        assert_eq!(response.error_code(), "invalid_name", "{path}");
    }
    // Литеральные «..» и «/» не создают имён: путь просто не маршрут, и полка не трогается.
    for path in [
        "/v1/scenes/20261219T064114Z/../files/series.json",
        "/v1/scenes/20261219T064114Z/files/a/b",
    ] {
        let response = client.get(path);
        assert_eq!(response.status, 404, "{path}");
        assert_eq!(response.error_code(), "not_found", "{path}");
    }
    assert_eq!(
        shelf.open_calls(),
        Vec::<(String, String)>::new(),
        "до полки не должен дойти ни один опасный запрос"
    );
    // Запрос с неверной записью процентов — отказ разбора.
    let broken = client.get("/v1/scenes/20261219T064114Z/files/%zz");
    assert_eq!((broken.status, broken.error_code().as_str()), (400, "bad_request"));
}

#[test]
fn keep_alive_serves_many_requests_on_one_connection_and_close_header_closes_it() {
    let (shelf, content) = shelf_with_series();
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());
    let path = "/v1/scenes/20261219T064114Z/files/series.json";

    assert_eq!(client.get("/v1/info").status, 200);
    assert_eq!(client.get("/v1/nothing").status, 404);
    assert_eq!(client.get_range(path, "bytes=10-19").body, content[10..20]);
    assert_eq!(client.get("/v1/scenes").status, 200);
    assert_eq!(
        server.stats().accepted_connections,
        1,
        "все четыре запроса шли в одном соединении"
    );

    let closing = client.request("GET", "/v1/info", &[("Connection", "close")]);
    assert_eq!(closing.status, 200);
    assert_eq!(closing.header("connection"), Some("close"));
    assert_eq!(client.read_until_closed().expect("сервер закрыл соединение"), 0);
}

#[test]
fn two_requests_sent_back_to_back_are_both_answered_in_order() {
    let (shelf, _content) = shelf_with_series();
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    client.send_raw("GET /v1/info HTTP/1.1\r\n\r\nGET /v1/scenes HTTP/1.1\r\n\r\n");

    assert_eq!(client.read_response().json()["service"], "fasticamera-lan-share");
    assert!(client.read_response().json()["scenes"].is_array());
}
