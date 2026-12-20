//! Нить владельца раздачи: живёт, пока сервер нужен, и ровно столько. Выключено или приложение не на экране —
//! нити нет (ни потока, ни порта).
//!
//! Нить ищет адрес Wi-Fi, запускает сервер, следит за адресом с редким периодом и останавливает сервер, когда
//! желаемое меняется. Все сетевые и потоковые операции (запуск, остановка) идут здесь, а не на потоке рендера или
//! маршрутизатора событий.

use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::thread;

use camera_screen::SceneSharingStatus;

use super::control::{Control, StartOutcome};

const LOG_TARGET: &str = "fasticamera::lan_sharing";
const THREAD_NAME: &str = "fasticamera-lan-share-owner";

/// Запускает нить владельца.
pub(super) fn spawn(control: Arc<Control>) -> io::Result<()> {
    thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || run(&control))?;
    Ok(())
}

fn run(control: &Control) {
    while let Some(generation) = control.begin_cycle() {
        serve_generation(control, generation);
    }
}

/// Один круг жизни владельца: от смены желаемого до следующей смены.
fn serve_generation(control: &Control, generation: u64) {
    let network_check = control.deps().settings.network_check;
    // Адрес, который сейчас показан экрану; по нему видно, что Wi-Fi сменил адрес.
    let mut shown_address: Option<Ipv4Addr> = None;
    // Запуск не удался: повторять бессмысленно до следующей смены желаемого (порт занят — причина в логе).
    let mut gave_up = false;
    while control.is_current(generation) {
        if !gave_up {
            match control.deps().addresses.current() {
                None => {
                    // Wi-Fi нет: раздавать некому, порт не держим.
                    control.close_server();
                    control.publish(generation, SceneSharingStatus::NoNetwork);
                    shown_address = None;
                }
                Some(address) => match control.running_port() {
                    Some(port) => {
                        if shown_address != Some(address) {
                            control.publish(generation, ready_status(address, port));
                            shown_address = Some(address);
                        }
                    }
                    None => match control.start_server(generation) {
                        StartOutcome::Started { port } => {
                            control.publish(generation, ready_status(address, port));
                            shown_address = Some(address);
                        }
                        StartOutcome::Superseded => {}
                        StartOutcome::Failed(failure) => {
                            tracing::error!(target: LOG_TARGET, %failure, "раздача сцен не запустилась");
                            control.publish(generation, SceneSharingStatus::Failed);
                            gave_up = true;
                        }
                    },
                },
            }
        }
        control.wait_for_change(generation, network_check);
    }
    control.close_server();
}

fn ready_status(address: Ipv4Addr, port: u16) -> SceneSharingStatus {
    SceneSharingStatus::Ready {
        address: format!("{address}:{port}"),
    }
}
