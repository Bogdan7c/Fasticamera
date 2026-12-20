//! Служба-«затопление»: один шаг тела — одна гигантская запись, которая заведомо застрянет в сокете.
//!
//! Нужна, чтобы проверять остановку в самом неудобном положении ПОДЛИННО: перед записью поток
//! сообщает по каналу «захожу», и тест знает, что сервер будет заблокирован в записи, а не между шагами.

use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::sync::mpsc::Sender;

use lan_share::{BodyLength, BodySource, LanService, Reply, Request, SendStep, Status, StepBudget};

/// Размер записи: многократно больше буферов сокета на петле, клиент не читает.
const FLOOD_BYTES: usize = 64 * 1024 * 1024;

pub struct FloodService {
    entered: Mutex<Sender<()>>,
}

impl FloodService {
    pub fn new(entered: Sender<()>) -> Self {
        Self {
            entered: Mutex::new(entered),
        }
    }
}

struct FloodBody {
    entered: Sender<()>,
}

impl BodySource for FloodBody {
    fn send_step(&mut self, out: &mut TcpStream, _budget: StepBudget) -> io::Result<SendStep> {
        // Получатель мог уже уйти: тесту это уже не важно.
        let _ = self.entered.send(());
        out.write_all(&vec![0u8; FLOOD_BYTES])?;
        Ok(SendStep::Sent(FLOOD_BYTES as u64))
    }
}

impl LanService for FloodService {
    fn respond(&self, request: &Request) -> Option<Reply> {
        if request.segments() != ["v1", "flood"] {
            return None;
        }
        let entered = self.entered.lock().expect("замок").clone();
        Some(Reply::new(
            Status::Ok,
            BodyLength::Unknown,
            Box::new(FloodBody { entered }),
        ))
    }
}
