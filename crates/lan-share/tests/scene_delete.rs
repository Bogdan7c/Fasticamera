//! Удаление сцены: ровно один вызов полки и каждая её ошибка своим кодом.

mod common;

use std::sync::Arc;

use common::{FakeShelf, HttpClient, RemoveOutcome, start_scene_server, test_config};

#[test]
fn delete_calls_the_shelf_exactly_once_and_reports_freed_bytes() {
    let shelf = Arc::new(FakeShelf::new());
    shelf.set_remove_outcome("20261219T064114Z", RemoveOutcome::Removed(123_456));
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    let response = client.request("DELETE", "/v1/scenes/20261219T064114Z", &[]);

    assert_eq!(response.status, 200);
    assert_eq!(response.json(), serde_json::json!({"removed_bytes": 123_456}));
    assert_eq!(
        shelf.remove_calls(),
        ["20261219T064114Z"],
        "полку просят ровно один раз"
    );
}

#[test]
fn every_shelf_refusal_arrives_under_its_own_code() {
    let shelf = Arc::new(FakeShelf::new());
    let table = [
        (RemoveOutcome::InvalidName, 400, "invalid_name"),
        (RemoveOutcome::Absent, 404, "scene_absent"),
        (RemoveOutcome::Recording, 409, "scene_recording"),
        (RemoveOutcome::Unfinished, 409, "scene_unfinished"),
        (RemoveOutcome::BeingRemoved, 409, "scene_being_removed"),
        (RemoveOutcome::Storage, 500, "storage_failure"),
    ];
    for (index, (outcome, _status, _code)) in table.iter().enumerate() {
        shelf.set_remove_outcome(&format!("scene-{index}"), *outcome);
    }
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    for (index, (_outcome, status, code)) in table.iter().enumerate() {
        let response = client.request("DELETE", &format!("/v1/scenes/scene-{index}"), &[]);
        assert_eq!(response.status, *status, "сцена {index}");
        assert_eq!(response.error_code(), *code, "сцена {index}");
    }
    let expected_calls: Vec<String> = (0..table.len()).map(|index| format!("scene-{index}")).collect();
    assert_eq!(
        shelf.remove_calls(),
        expected_calls,
        "на каждый запрос ровно один вызов полки"
    );
}

#[test]
fn dangerous_scene_names_never_reach_the_shelf() {
    let shelf = Arc::new(FakeShelf::new());
    shelf.set_remove_outcome("..", RemoveOutcome::Removed(1));
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    for path in [
        "/v1/scenes/..",
        "/v1/scenes/%2e%2e",
        "/v1/scenes/a%2Fb",
        "/v1/scenes/%2e%2e%2F%2e%2e",
    ] {
        let response = client.request("DELETE", path, &[]);
        assert_eq!(response.status, 400, "{path}");
        assert_eq!(response.error_code(), "invalid_name", "{path}");
    }
    assert!(
        shelf.remove_calls().is_empty(),
        "ни один опасный запрос не дошёл до полки"
    );
}

#[test]
fn delete_with_other_methods_or_paths_does_not_touch_the_shelf() {
    let shelf = Arc::new(FakeShelf::new());
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    assert_eq!(client.request("GET", "/v1/scenes/x", &[]).status, 405);
    assert_eq!(client.request("POST", "/v1/scenes/x", &[]).status, 405);
    assert_eq!(client.request("DELETE", "/v1/scenes", &[]).status, 405);
    assert_eq!(
        client.request("DELETE", "/v1/scenes/x/files/series.json", &[]).status,
        405
    );
    assert!(shelf.remove_calls().is_empty());
}
