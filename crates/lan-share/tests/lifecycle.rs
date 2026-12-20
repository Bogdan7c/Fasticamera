//! Жизнь сервера: остановка в срок, зависшие и ушедшие клиенты, пределы, чужие адреса, сроки.

mod common;

use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::{
    EVENT_DEADLINE, FakeShelf, FloodService, HttpClient, SILENCE_WINDOW, scene_service, start_scene_server,
    start_server, test_config,
};
use lan_share::{LanShareConfig, LanShareServer, PeerPolicy, StartError};

/// Больше любых буферов сокета на петле (до десятков мегабайт): отправка гарантированно застревает.
const HUGE_FILE_BYTES: u64 = 192 * 1024 * 1024;
const HUGE_PATH: &str = "/v1/scenes/closed/files/series.json";

fn shelf_with_huge_file() -> Arc<FakeShelf> {
    let shelf = Arc::new(FakeShelf::new());
    shelf.add_sparse_scene("closed", "series.json", HUGE_FILE_BYTES, b"END");
    shelf
}

/// Порт закрыт: новое подключение отвергнуто системой.
fn port_is_closed(port: u16) -> bool {
    TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err()
}

#[test]
fn stop_in_the_middle_of_a_transfer_closes_the_port_and_fits_the_deadline() {
    let shelf = shelf_with_huge_file();
    let server = start_scene_server(&shelf, test_config());
    let port = server.port();
    let mut client = HttpClient::connect(port);
    client.send_request("GET", HUGE_PATH, &[]);
    client.read_head().expect("заголовок ответа");
    // Клиент не читает, сервер застрял в отправке: самое неудобное для остановки положение.

    let started = Instant::now();
    server.stop();
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "остановка заняла {elapsed:?} при сроке 5 с: сокеты должны обрываться сразу"
    );
    assert!(port_is_closed(port), "после остановки порт обязан быть закрыт");
    // ПК видит обрыв, а не вечное молчание.
    let received = client
        .read_until_closed()
        .expect("соединение должно закрыться, а не зависнуть");
    assert!(received < HUGE_FILE_BYTES, "файл не мог дойти целиком");
}

#[test]
fn stop_frees_a_thread_that_is_stuck_inside_one_huge_write() {
    let (entered_sender, entered_receiver) = mpsc::channel();
    let server = start_server(test_config(), vec![Arc::new(FloodService::new(entered_sender))]);
    let port = server.port();
    let mut client = HttpClient::connect(port);
    client.send_request("GET", "/v1/flood", &[]);
    client.read_head().expect("заголовок ответа");
    // Поток сервера входит в запись, которая не поместится в сокет, а клиент не читает: он застрянет
    // внутри записи, где проверка остановки между шагами не работает, и спасти его может только обрыв сокета.
    entered_receiver
        .recv_timeout(EVENT_DEADLINE)
        .expect("сервер вошёл в запись");

    let started = Instant::now();
    server.stop();

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "остановка не смогла освободить поток, застрявший в записи"
    );
    assert!(port_is_closed(port));
    client.read_until_closed().expect("клиент видит обрыв");
}

#[test]
fn stop_does_not_wait_for_a_connection_that_is_lingering_after_its_reply() {
    let shelf = Arc::new(FakeShelf::new());
    // Дочитывание после ответа «закрываю» длится до 20 с, а остановка обязана уложиться в секунды:
    // сервер должен прервать дочитывание сам, а не ждать срока.
    let config = LanShareConfig {
        close_linger: Duration::from_secs(20),
        ..test_config()
    };
    let server = start_scene_server(&shelf, config);
    let port = server.port();
    let mut client = HttpClient::connect(port);
    let reply = client.request("GET", "/v1/info", &[("Connection", "close")]);
    assert_eq!(reply.status, 200);
    // Конец потока у клиента означает, что сервер закрыл свою сторону записи и перешёл к дочитыванию;
    // сам клиент сокет не закрывает.
    assert_eq!(client.read_until_closed().expect("сервер закрыл свою сторону"), 0);

    let started = Instant::now();
    server.stop();

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "остановка ждала дочитывания вместо того, чтобы его прервать"
    );
    assert!(port_is_closed(port));
}

#[test]
fn stop_while_the_body_waits_for_recording_does_not_hang() {
    let shelf = shelf_with_huge_file();
    shelf.set_waiting_for_recording(true);
    let server = start_scene_server(&shelf, test_config());
    let port = server.port();
    let mut client = HttpClient::connect(port);
    client.send_request("GET", HUGE_PATH, &[]);
    client.read_head().expect("заголовок ответа");
    assert!(client.stays_silent_for(SILENCE_WINDOW));

    let started = Instant::now();
    server.stop();

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "заслонка не должна держать остановку"
    );
    assert!(port_is_closed(port));
    assert_eq!(client.read_until_closed().expect("соединение закрыто сервером"), 0);
}

#[test]
fn dropping_the_server_stops_it_the_same_way() {
    let shelf = Arc::new(FakeShelf::new());
    let server = start_scene_server(&shelf, test_config());
    let port = server.port();
    let mut client = HttpClient::connect(port);
    assert_eq!(client.get("/v1/info").status, 200);

    drop(server);

    assert!(port_is_closed(port));
    assert_eq!(client.read_until_closed().expect("соединение закрыто"), 0);
}

#[test]
fn client_that_does_not_read_is_cut_off_after_the_stall_timeout() {
    let shelf = shelf_with_huge_file();
    let config = LanShareConfig {
        send_stall_timeout: Duration::from_millis(300),
        ..test_config()
    };
    let server = start_scene_server(&shelf, config);
    let mut client = HttpClient::connect(server.port());
    client.send_request("GET", HUGE_PATH, &[]);
    client.read_head().expect("заголовок ответа");

    // Клиент молчит: поток не должен держаться вечно. Ждём события «соединений не осталось».
    assert!(
        server.wait_until_connections_at_most(0, EVENT_DEADLINE),
        "сервер обязан сам отпустить клиента, который не читает"
    );
    assert_eq!(server.stats().active_connections, 0);
    // Для клиента это обрыв: байт меньше, чем объявлено, и затем конец потока.
    let (received, _tail) = client.drain_counting(HUGE_FILE_BYTES).expect("чтение до обрыва");
    assert!(received < HUGE_FILE_BYTES);
}

#[test]
fn client_that_leaves_mid_download_is_released_and_server_keeps_working() {
    let shelf = shelf_with_huge_file();
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());
    client.send_request("GET", HUGE_PATH, &[]);
    client.read_head().expect("заголовок ответа");
    let first_bytes = client.read_body(1000).expect("начало тела");
    assert_eq!(first_bytes.len(), 1000);

    drop(client);

    assert!(
        server.wait_until_connections_at_most(0, EVENT_DEADLINE),
        "ушедший клиент освобождает место"
    );
    let mut next = HttpClient::connect(server.port());
    assert_eq!(
        next.get("/v1/info").status,
        200,
        "обрыв клиента — не ошибка сервера, он продолжает работать"
    );
}

#[test]
fn extra_connection_gets_503_and_place_frees_up_after_a_client_leaves() {
    let shelf = Arc::new(FakeShelf::new());
    let config = LanShareConfig {
        max_connections: 2,
        ..test_config()
    };
    let server = start_scene_server(&shelf, config);
    let mut first = HttpClient::connect(server.port());
    let mut second = HttpClient::connect(server.port());
    // Ответы доказывают, что оба соединения приняты и заняли места.
    assert_eq!(first.get("/v1/info").status, 200);
    assert_eq!(second.get("/v1/info").status, 200);

    let mut third = HttpClient::connect(server.port());
    third.send_request("GET", "/v1/info", &[]);
    let refusal = third.read_response();
    assert_eq!(refusal.status, 503);
    assert_eq!(refusal.error_code(), "too_many_connections");
    assert_eq!(third.read_until_closed().expect("лишнее соединение закрыто"), 0);
    assert_eq!(server.stats().rejected_connections, 1);
    assert_eq!(server.stats().active_connections, 2);

    drop(first);
    assert!(server.wait_until_connections_at_most(1, EVENT_DEADLINE));
    let mut fourth = HttpClient::connect(server.port());
    assert_eq!(
        fourth.get("/v1/info").status,
        200,
        "освободившееся место снова доступно"
    );
}

#[test]
fn foreign_address_is_closed_without_an_answer() {
    let shelf = Arc::new(FakeShelf::new());
    // Пустое правило допуска изображает «чужой адрес»: на петле настоящий чужой не получить.
    let config = LanShareConfig {
        peer_policy: PeerPolicy::Custom(|_: IpAddr| false),
        ..test_config()
    };
    let server = start_scene_server(&shelf, config);
    let mut client = HttpClient::connect(server.port());
    client.send_raw("GET /v1/info HTTP/1.1\r\n\r\n");

    let received = client.read_until_closed().expect("соединение закрыто сервером");

    assert_eq!(received, 0, "чужому клиенту не отвечают ни байтом");
    assert_eq!(server.stats().rejected_peers, 1);
    assert_eq!(server.stats().accepted_connections, 0);
}

#[test]
fn oversized_request_gets_400_and_the_connection_is_closed() {
    let shelf = Arc::new(FakeShelf::new());
    let config = LanShareConfig {
        max_request_bytes: 1024,
        ..test_config()
    };
    let server = start_scene_server(&shelf, config);

    // 1500 байт приходят одним куском вместе с концом заголовка; 8000 — несколькими, без конца в пределе.
    for padding in [1500usize, 8000] {
        let mut client = HttpClient::connect(server.port());
        client.send_raw(&format!(
            "GET /v1/info HTTP/1.1\r\nX-Padding: {}\r\n\r\n",
            "a".repeat(padding)
        ));

        let response = client.read_response();
        assert_eq!(
            (response.status, response.error_code().as_str()),
            (400, "bad_request"),
            "заголовок с {padding} байтами"
        );
        assert_eq!(client.read_until_closed().expect("соединение закрыто"), 0);
    }
    // Заголовок в пределе проходит.
    let mut client = HttpClient::connect(server.port());
    client.send_raw(&format!(
        "GET /v1/info HTTP/1.1\r\nX-Padding: {}\r\n\r\n",
        "a".repeat(500)
    ));
    assert_eq!(client.read_response().status, 200);
}

#[test]
fn malformed_request_gets_400_and_the_connection_is_closed() {
    let shelf = Arc::new(FakeShelf::new());
    let server = start_scene_server(&shelf, test_config());
    let mut client = HttpClient::connect(server.port());

    client.send_raw("THIS IS NOT HTTP\r\n\r\n");

    let response = client.read_response();
    assert_eq!((response.status, response.error_code().as_str()), (400, "bad_request"));
    assert_eq!(response.header("connection"), Some("close"));
    assert_eq!(client.read_until_closed().expect("соединение закрыто"), 0);
}

#[test]
fn half_sent_request_head_is_cut_off_by_its_own_deadline() {
    let shelf = Arc::new(FakeShelf::new());
    let config = LanShareConfig {
        request_head_timeout: Duration::from_millis(200),
        ..test_config()
    };
    let server = start_scene_server(&shelf, config);
    let mut client = HttpClient::connect(server.port());

    client.send_raw("GET /v1/in");

    assert_eq!(
        client
            .read_until_closed()
            .expect("сервер обрывает недосланный заголовок"),
        0
    );
    assert!(server.wait_until_connections_at_most(0, EVENT_DEADLINE));
}

#[test]
fn idle_connection_is_closed_after_the_idle_timeout() {
    let shelf = Arc::new(FakeShelf::new());
    let config = LanShareConfig {
        idle_timeout: Duration::from_millis(200),
        ..test_config()
    };
    let server = start_scene_server(&shelf, config);

    let mut silent = HttpClient::connect(server.port());
    assert_eq!(silent.read_until_closed().expect("молчащее соединение закрыто"), 0);

    let mut used = HttpClient::connect(server.port());
    assert_eq!(used.get("/v1/info").status, 200);
    assert_eq!(
        used.read_until_closed()
            .expect("простаивающее после запроса соединение закрыто"),
        0
    );
}

#[test]
fn occupied_port_and_invalid_config_are_reported_as_start_errors() {
    let shelf = Arc::new(FakeShelf::new());
    let first = start_scene_server(&shelf, test_config());

    let occupied = LanShareConfig {
        port: first.port(),
        ..test_config()
    };
    match LanShareServer::start(occupied, vec![scene_service(&shelf)]) {
        Err(StartError::Bind { port, .. }) => assert_eq!(port, first.port()),
        other => panic!("ожидалась ошибка «порт занят», получено {other:?}"),
    }

    let invalid = LanShareConfig {
        max_connections: 0,
        ..test_config()
    };
    assert!(matches!(
        LanShareServer::start(invalid, vec![scene_service(&shelf)]),
        Err(StartError::InvalidConfig {
            field: "max_connections"
        })
    ));
}

#[test]
fn port_zero_gives_a_real_port_and_stats_start_empty() {
    let shelf = Arc::new(FakeShelf::new());
    let server = start_scene_server(&shelf, test_config());

    assert_ne!(server.port(), 0);
    let stats = server.stats();
    assert_eq!(
        (stats.active_connections, stats.accepted_connections, stats.bytes_sent),
        (0, 0, 0)
    );
}
