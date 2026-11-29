//! `raw-series-check <каталог-серии>` — проверка серии RAW-кадров.
//!
//! Печатает отчёт JSON в stdout. Код выхода: 0 — серия годна, 1 — в читаемой серии есть
//! проблемы (см. поле `problems`), 2 — серия не читается (ошибка в поле `error`) или неверные
//! аргументы. Скрипт переноса серий на ПК опирается именно на эти коды.

use std::path::PathBuf;
use std::process::ExitCode;

use raw_series::verify;

const EXIT_USABLE: u8 = 0;
const EXIT_PROBLEMS: u8 = 1;
const EXIT_UNREADABLE: u8 = 2;

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let (Some(directory), None) = (arguments.next().map(PathBuf::from), arguments.next()) else {
        print_error("использование: raw-series-check <каталог-серии>");
        return ExitCode::from(EXIT_UNREADABLE);
    };
    match verify(&directory) {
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
