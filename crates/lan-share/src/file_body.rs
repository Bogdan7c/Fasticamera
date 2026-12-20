//! Тело ответа из файла: отдача через `std::io::copy`, то есть `sendfile` без копирования в память.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::net::TcpStream;

use crate::body::{BodySource, SendStep, StepBudget};

/// Отрезок файла, отдаваемый клиенту.
///
/// На Linux и Android `std::io::copy` из файла в сокет сама вызывает `sendfile`: данные идут
/// из страничного кэша в сеть, не заходя в память процесса, и `unsafe` не нужен.
#[derive(Debug)]
pub struct FileBody {
    file: File,
    remaining: u64,
}

impl FileBody {
    /// Отрезок из `length` байт, начиная со смещения `first`. Ошибка — не получилось встать на смещение.
    pub fn from_range(mut file: File, first: u64, length: u64) -> io::Result<Self> {
        file.seek(SeekFrom::Start(first))?;
        Ok(Self {
            file,
            remaining: length,
        })
    }
}

impl BodySource for FileBody {
    fn send_step(&mut self, out: &mut TcpStream, budget: StepBudget) -> io::Result<SendStep> {
        if self.remaining == 0 {
            return Ok(SendStep::Finished);
        }
        let step = self.remaining.min(budget.bytes());
        let sent = io::copy(&mut (&self.file).take(step), out)?;
        if sent == 0 {
            // Файл оказался короче, чем объявлено: вечное «отправлено 0» держало бы соединение.
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "файл стал короче объявленной длины, отдача прервана",
            ));
        }
        self.remaining -= sent;
        Ok(SendStep::Sent(sent))
    }
}
