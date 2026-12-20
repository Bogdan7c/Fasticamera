//! Шов под будущие потоки: вторая служба с бесконечным телом без длины работает рядом со службой сцен.
//!
//! Живой RAW сейчас не делается; этот тест доказывает, что сервер для него уже готов: новая
//! служба подключается списком, не меняя ни сервер, ни службу сцен.

mod common;

use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{FakeShelf, HttpClient, assert_same_bytes, pattern_bytes, scene_service, start_server, test_config};
use lan_share::{
    BodyLength, BodySource, LanService, LanShareServer, Method, Reply, Request, SendStep, ShelfSceneState, Status,
    StepBudget,
};

/// Каждый N-й шаг «кадра ещё нет»: проверяем, что ожидание не теряет и не дублирует кадры.
const NOT_READY_EVERY: u64 = 100;

/// Бесконечный «живой поток»: нумерованные кадры по 8 байт.
struct FrameCounterBody {
    next_frame: u64,
    steps: u64,
}

impl BodySource for FrameCounterBody {
    fn send_step(&mut self, out: &mut TcpStream, _budget: StepBudget) -> io::Result<SendStep> {
        self.steps += 1;
        if self.steps.is_multiple_of(NOT_READY_EVERY) {
            return Ok(SendStep::NotReady);
        }
        out.write_all(&self.next_frame.to_be_bytes())?;
        self.next_frame += 1;
        Ok(SendStep::Sent(8))
    }
}

/// Фальшивая служба `/v1/live`.
struct LiveService;

impl LanService for LiveService {
    fn respond(&self, request: &Request) -> Option<Reply> {
        if request.segments() != ["v1", "live"] {
            return None;
        }
        assert_eq!(request.method(), &Method::Get);
        Some(Reply::new(
            Status::Ok,
            BodyLength::Unknown,
            Box::new(FrameCounterBody {
                next_frame: 0,
                steps: 0,
            }),
        ))
    }
}

fn start_server_with_live_and_scenes(shelf: &Arc<FakeShelf>) -> LanShareServer {
    let services: Vec<Arc<dyn LanService>> = vec![Arc::new(LiveService), scene_service(shelf)];
    start_server(test_config(), services)
}

#[test]
fn live_stream_and_scene_files_work_side_by_side() {
    let shelf = Arc::new(FakeShelf::new());
    let content = pattern_bytes(700_001);
    shelf.add_scene("closed", ShelfSceneState::Closed, &[("series.json", content.clone())]);
    let server = start_server_with_live_and_scenes(&shelf);

    let mut live = HttpClient::connect(server.port());
    live.send_request("GET", "/v1/live", &[]);
    let head = live.read_head().expect("заголовок живого потока");
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-length"), None);
    assert_eq!(
        head.header("connection"),
        Some("close"),
        "тело без длины закрывает соединение"
    );

    // Пока поток идёт, служба сцен отвечает как обычно.
    let mut scenes = HttpClient::connect(server.port());
    assert_eq!(scenes.get("/v1/info").json()["scene_files"], "ready");
    let file = scenes.get("/v1/scenes/closed/files/series.json");
    assert_eq!(file.status, 200);
    assert_same_bytes(&file.body, &content, "файл сцены рядом с живым потоком");
    assert_eq!(
        scenes.get("/v1/unknown").status,
        404,
        "путь, который не взяла ни одна служба"
    );

    // Кадры идут подряд без пропусков и повторов, даже через шаги «пока нечего слать».
    const FRAMES: usize = 350;
    let bytes = live.read_body(FRAMES * 8).expect("кадры живого потока");
    for (index, frame) in bytes.chunks(8).enumerate() {
        let number = u64::from_be_bytes(frame.try_into().expect("кадр — 8 байт"));
        assert_eq!(number, index as u64, "кадр {index}");
    }
}

#[test]
fn stopping_the_server_ends_an_endless_live_stream_in_time() {
    let shelf = Arc::new(FakeShelf::new());
    let server = start_server_with_live_and_scenes(&shelf);
    let mut live = HttpClient::connect(server.port());
    live.send_request("GET", "/v1/live", &[]);
    live.read_head().expect("заголовок живого потока");
    live.read_body(80).expect("первые кадры");

    let started = Instant::now();
    server.stop();

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "бесконечный поток не должен держать остановку"
    );
    live.read_until_closed().expect("клиент живого потока видит обрыв");
}
