//! Помехи: всё, что на занятом компьютере идёт иначе, чем на свободном. Результат прогона от них меняться не должен.

use std::collections::BTreeSet;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

/// Один вид помех.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Interference {
    /// Все ядра процессора заняты.
    BusyCpu,
    /// Драйвер видеокарты собирает шейдеры заново.
    ColdShaders,
    /// Сцена читается медленно.
    SlowDisk,
}

/// Слова помех в командной строке.
const WORDS: [(&str, Interference); 3] = [
    ("cpu", Interference::BusyCpu),
    ("shaders", Interference::ColdShaders),
    ("disk", Interference::SlowDisk),
];

/// Разбирает список через запятую; `all` — все виды. `None` — встретилось неизвестное слово.
pub fn parse_interference(text: &str) -> Option<BTreeSet<Interference>> {
    if text == "all" {
        return Some(WORDS.iter().map(|(_, kind)| *kind).collect());
    }
    text.split(',')
        .map(|word| {
            WORDS
                .iter()
                .find_map(|(known, kind)| (*known == word.trim()).then_some(*kind))
        })
        .collect()
}

/// Велит драйверу Mesa (RADV) не пользоваться своим кэшем шейдеров. Кэш приложения и так пуст: у каждого прогона своя
/// папка данных.
pub fn chill_shader_cache(command: &mut Command) {
    command.env("MESA_SHADER_CACHE_DISABLE", "true");
}

/// Нагрузка на все ядра, пока жив этот объект.
#[derive(Debug)]
pub struct BusyCores {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl BusyCores {
    /// Занимает каждое ядро отдельным потоком.
    ///
    /// # Errors
    /// Число ядер неизвестно или поток не создан.
    pub fn start() -> std::io::Result<Self> {
        let mut busy = Self {
            stop: Arc::new(AtomicBool::new(false)),
            threads: Vec::new(),
        };
        for _core in 0..thread::available_parallelism()?.get() {
            let stop = Arc::clone(&busy.stop);
            busy.threads
                .push(thread::Builder::new().name("busy-core".to_owned()).spawn(move || {
                    let mut value = 1_u64;
                    while !stop.load(Ordering::Relaxed) {
                        // Счёт, который компилятор не выбросит.
                        value = std::hint::black_box(value.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1));
                    }
                })?);
        }
        Ok(busy)
    }
}

impl Drop for BusyCores {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            if thread.join().is_err() {
                tracing::error!("поток нагрузки упал");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_parsed_and_an_unknown_one_is_refused() {
        assert_eq!(
            parse_interference("disk,cpu"),
            Some(BTreeSet::from([Interference::BusyCpu, Interference::SlowDisk]))
        );
        assert_eq!(parse_interference("all").map(|all| all.len()), Some(WORDS.len()));
        assert_eq!(parse_interference("cpu,moon"), None);
    }
}
