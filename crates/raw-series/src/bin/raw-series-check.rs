//! `raw-series-check <каталог>` — проверка серии (версия 1) или сцены (версия 2) RAW-кадров.
//!
//! Печатает отчёт JSON в stdout. Код выхода: 0 — запись годна, 1 — в читаемой записи есть
//! проблемы (см. поле `problems`), 2 — запись не читается (ошибка в поле `error`) или неверные
//! аргументы. Скрипт переноса на ПК опирается именно на эти коды.
//!
//! Сцена годна, если она закрыта и всё записанное цело; причина конца (предел объёма, потеря рекордера)
//! годности не отнимает. Сцена без итога — код 1: кадры до обрыва читаются, но удалять её с телефона рано.

use std::path::PathBuf;
use std::process::ExitCode;

use raw_series::scene::check_recording;

const EXIT_USABLE: u8 = 0;
const EXIT_PROBLEMS: u8 = 1;
const EXIT_UNREADABLE: u8 = 2;

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let (Some(directory), None) = (arguments.next().map(PathBuf::from), arguments.next()) else {
        print_error("использование: raw-series-check <каталог серии или сцены>");
        return ExitCode::from(EXIT_UNREADABLE);
    };
    match check_recording(&directory) {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(text) => {
                println!("{text}");
                if report.is_usable() {
                    ExitCode::from(EXIT_USABLE)
                } else {
                    ExitCode::from(EXIT_PROBLEMS)
                }
            }
            Err(error) => {
                print_error(&format!("не удалось сформировать отчёт: {error}"));
                ExitCode::from(EXIT_UNREADABLE)
            }
        },
        Err(error) => {
            print_error(&error.to_string());
            ExitCode::from(EXIT_UNREADABLE)
        }
    }
}

/// Ошибка тоже JSON: скрипту проще читать один формат вывода.
fn print_error(message: &str) {
    println!("{}", serde_json::json!({ "error": message }));
}
