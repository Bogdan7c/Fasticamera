//! Проба скорости: байты идут, пока клиент не уйдёт.

mod common;

use std::sync::Arc;

use common::{EVENT_DEADLINE, HttpClient, start_server, test_config};
use lan_share::{LanService, LanShareServer, ThroughputProbeService};

const BLOCK_BYTES: usize = 1000;

fn start_probe_server() -> LanShareServer {
    let service: Arc<dyn LanService> = Arc::new(ThroughputProbeService::with_block_bytes(BLOCK_BYTES));
    start_server(test_config(), vec![service])
}

#[test]
fn probe_streams_bytes_without_length_until_the_client_leaves() {
    let server = start_probe_server();
    let mut client = HttpClient::connect(server.port());

    client.send_request("GET", "/v1/probe", &[]);
    let head = client.read_head().expect("заголовок пробы");
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-length"), None, "длины у пробы нет");
    assert_eq!(head.header("connection"), Some("close"));

    const WANTED: usize = 2 * 1024 * 1024;
    let body = client.read_body(WANTED).expect("байты пробы");
    assert_eq!(body.len(), WANTED);
    // Поток — блок, повторяющийся по кругу, и сам блок не из одинаковых байтов.
    assert!(body[..BLOCK_BYTES].iter().any(|byte| *byte != body[0]));
    assert!(
        (0..WANTED - BLOCK_BYTES).all(|index| body[index] == body[index + BLOCK_BYTES]),
        "поток периодичен с длиной блока"
    );

    // Клиент ушёл: сервер замечает и освобождает место.
    drop(client);
    assert!(
        server.wait_until_connections_at_most(0, EVENT_DEADLINE),
        "соединение пробы должно закрыться после ухода клиента"
    );
    assert!(server.stats().bytes_sent >= WANTED as u64);
}

#[test]
fn probe_refuses_other_methods_and_leaves_other_paths_to_other_services() {
    let server = start_probe_server();
    let mut client = HttpClient::connect(server.port());

    let refused = client.request("POST", "/v1/probe", &[]);
    assert_eq!(
        (refused.status, refused.error_code().as_str()),
        (405, "method_not_allowed")
    );
    let other = client.get("/v1/info");
    assert_eq!((other.status, other.error_code().as_str()), (404, "not_found"));
}
