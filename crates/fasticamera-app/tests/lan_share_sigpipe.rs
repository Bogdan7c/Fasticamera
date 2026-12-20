//! Раздача сцен не роняет процесс, когда ПК обрывает соединение посреди передачи (sim-04b).
//!
//! Причина проверки: передача файла идёт через `sendfile`, а у него нет флага `MSG_NOSIGNAL`. Запись в сокет, который
//! закрыл ПК, поднимает `SIGPIPE`, и по умолчанию это убивает процесс. Рантайм Rust выставляет игнорирование этого
//! сигнала в `main`, но у приложения на телефоне `main` нет (это библиотека), а документация Android не обещает, что
//! Zygote оставит сигнал игнорируемым. Поэтому владелец раздачи сам ставит игнорирование перед первым запуском сервера.
//!
//! Тест отдельным бинарником и в единственном экземпляре: он возвращает сигналу действие по умолчанию, как на
//! телефоне без обещаний, и это нельзя делать рядом с другими тестами процесса. Без игнорирования процесс теста
//! умирает от `SIGPIPE` на обрыве, и тест красный.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_screen::{SceneSharingStatus, SceneSharingSwitch};
use fasticamera::lan_sharing::{
    LanShareSection, NetworkAddresses, SceneSharingHandle, SharingParts, sigpipe_is_ignored,
};
use fasticamera::scene_recording::SceneCatalog;
use lan_share::{SceneShelf, ShareIdentity};

const SCENE: &str = "scene_sigpipe";
const BIG_FILE: &str = "big.bin";
/// Размер файла: заведомо больше буферов сокета петли, чтобы передача шла долго и обрыв пришёлся на середину.
const BIG_FILE_BYTES: usize = 64 * 1024 * 1024;

struct LoopbackAddress;

impl NetworkAddresses for LoopbackAddress {
    fn current(&self) -> Option<Ipv4Addr> {
        Some(Ipv4Addr::LOCALHOST)
    }
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !condition() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn prepare_scene(root: &Path) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../raw-series/tests/fixtures/v2_scene");
    let scene = root.join(SCENE);
    fs::create_dir_all(&scene).expect("каталог сцены");
    for entry in fs::read_dir(fixture).expect("фикстура читается").flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            fs::copy(entry.path(), scene.join(entry.file_name())).expect("копия файла фикстуры");
        }
    }
    fs::write(scene.join(BIG_FILE), vec![0xA5_u8; BIG_FILE_BYTES]).expect("большой файл");
}

#[test]
fn a_client_that_hangs_up_mid_transfer_does_not_kill_the_process() {
    // Как на телефоне без обещаний: действие сигнала по умолчанию (рантайм Rust перед тестом его игнорировал).
    // SAFETY: `signal` ставит действие процессу; тест единственный в бинарнике и других потоков с сигналом не имеет.
    let previous = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    assert_ne!(previous, libc::SIG_ERR, "действие сигнала сброшено");
    assert!(
        !sigpipe_is_ignored().expect("реакция читается"),
        "исходно SIGPIPE не игнорируется"
    );

    let root: PathBuf = std::env::temp_dir().join(format!("fasticamera-sigpipe-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("корень сцен");
    prepare_scene(&root);

    let section: LanShareSection = serde_json::from_str(r#"{"port":0}"#).expect("секция");
    let handle = SceneSharingHandle::new(
        SharingParts {
            shelf: Arc::new(SceneCatalog::new(root.clone())) as Arc<dyn SceneShelf>,
            identity: ShareIdentity {
                package: "dev.fasticamera.test".to_owned(),
                device: "Test Phone".to_owned(),
            },
            settings: section.settings().expect("настройки"),
            addresses: Arc::new(LoopbackAddress),
        },
        SceneSharingSwitch::On,
    );
    let mut address = None;
    wait_until("раздача сообщила адрес", || {
        match handle.status_snapshot().1 {
            SceneSharingStatus::Ready { address: ready } => {
                address = Some(ready);
                true
            }
            _ => false,
        }
    });
    assert!(
        sigpipe_is_ignored().expect("реакция читается"),
        "запуск раздачи сам поставил игнорирование SIGPIPE"
    );

    // Клиент просит большой файл, читает кусок и обрывает соединение (RST), пока сервер ещё пишет.
    let address = address.expect("адрес есть");
    let mut client = TcpStream::connect(&address).expect("подключились");
    write!(
        client,
        "GET /v1/scenes/{SCENE}/files/{BIG_FILE} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n"
    )
    .expect("запрос отправлен");
    let mut first_chunk = vec![0_u8; 64 * 1024];
    client.read_exact(&mut first_chunk).expect("начало ответа пришло");
    // SO_LINGER с нулём: закрытие сокета шлёт RST, и следующая запись сервера получает EPIPE / SIGPIPE.
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    let fd = std::os::fd::AsRawFd::as_raw_fd(&client);
    // SAFETY: `fd` принадлежит живому сокету; структура `linger` передана с её настоящим размером.
    let status = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            std::ptr::from_ref(&linger).cast(),
            u32::try_from(std::mem::size_of::<libc::linger>()).expect("размер влезает"),
        )
    };
    assert_eq!(status, 0, "SO_LINGER выставлен");
    drop(client);

    // Процесс жив (иначе мы сюда не дошли бы), а сервер заметил обрыв и снова готов отвечать.
    wait_until(
        "сервер закрыл оборванное соединение",
        || handle.telemetry().connections == 0,
    );
    let mut second = TcpStream::connect(&address).expect("сервер принимает новые соединения");
    second
        .write_all(b"GET /v1/info HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
        .expect("запрос");
    let mut answer = String::new();
    second.read_to_string(&mut answer).expect("ответ");
    assert!(
        answer.starts_with("HTTP/1.1 200"),
        "после обрыва сервер отвечает: {answer:?}"
    );

    drop(handle);
    let _ = fs::remove_dir_all(&root);
}
