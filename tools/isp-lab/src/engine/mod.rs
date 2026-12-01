//! Движок стенда: поток, который читает серию, гонит кадры через ISP продукта и стадии и собирает картинку для
//! окна. Окно говорит с ним только через [`EngineHandle`] (команды в одну сторону, снимок состояния в другую).

pub(crate) mod alignment;
pub mod alignment_api;
pub mod api;
mod frame_job;
mod frame_sides;
pub mod measure_api;
mod measure_job;
pub(crate) mod measure_table;
mod measure_watch;
mod sides;
pub(crate) mod stage_facts;
mod worker;

#[cfg(test)]
#[path = "alignment_tests.rs"]
mod alignment_tests;
#[cfg(test)]
#[path = "core_tests.rs"]
mod core_tests;
#[cfg(test)]
#[path = "measure_engine_tests.rs"]
mod measure_engine_tests;
#[cfg(test)]
#[path = "measure_tests.rs"]
mod measure_tests;
#[cfg(test)]
#[path = "removed_tests.rs"]
mod removed_tests;
#[cfg(test)]
#[path = "scopes_tests.rs"]
mod scopes_tests;
#[cfg(test)]
#[path = "temporal_tests.rs"]
mod temporal_tests;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use crate::config::LabConfig;
use api::{EngineCommand, EngineSnapshot};
use lab_stages::StageRegistry;

/// Как разбудить окно, когда появился новый снимок (у egui — `Context::request_repaint`).
pub type RepaintRequest = Box<dyn Fn() + Send>;

/// Общий снимок: движок пишет, окно читает.
#[derive(Clone, Default)]
pub(crate) struct SharedSnapshot(Arc<Mutex<EngineSnapshot>>);

impl SharedSnapshot {
    /// Копия текущего снимка. Отравленный замок (паника движка) не роняет окно: снимок — данные для показа.
    pub(crate) fn read(&self) -> EngineSnapshot {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Меняет снимок под замком.
    pub(crate) fn update(&self, change: impl FnOnce(&mut EngineSnapshot)) {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// Ручка движка у окна.
pub struct EngineHandle {
    commands: Sender<EngineCommand>,
    snapshot: SharedSnapshot,
    thread: Option<JoinHandle<()>>,
}

/// Движок не запустился.
#[derive(Debug, thiserror::Error)]
#[error("поток движка не запустился: {0}")]
pub struct EngineStartError(#[from] std::io::Error);

impl EngineHandle {
    /// Запускает поток движка со встроенными стадиями.
    pub fn spawn(config: LabConfig, repaint: RepaintRequest) -> Result<Self, EngineStartError> {
        Self::spawn_with_registry(config, StageRegistry::builtin(), repaint)
    }

    /// Запускает поток движка со своим реестром стадий (тесты: стадия, которая отказывает).
    pub(crate) fn spawn_with_registry(
        config: LabConfig,
        registry: StageRegistry,
        repaint: RepaintRequest,
    ) -> Result<Self, EngineStartError> {
        let (commands, inbox): (Sender<EngineCommand>, Receiver<EngineCommand>) = channel();
        let snapshot = SharedSnapshot::default();
        let shared = snapshot.clone();
        let thread = std::thread::Builder::new()
            .name("isp-lab-engine".to_owned())
            .spawn(move || worker::run(config, registry, inbox, shared, repaint))?;
        Ok(Self {
            commands,
            snapshot,
            thread: Some(thread),
        })
    }

    /// Отправляет команду. Движок уже остановлен — команда теряется, а снимок покажет ошибку движка.
    pub fn send(&self, command: EngineCommand) {
        if self.commands.send(command).is_err() {
            self.snapshot.update(|snapshot| {
                snapshot.error = Some("движок остановлен: команда не доставлена".to_owned());
            });
        }
    }

    /// Последний снимок состояния.
    pub fn snapshot(&self) -> EngineSnapshot {
        self.snapshot.read()
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        // Остановка: движок дорабатывает кадр, освобождает GPU и выходит.
        let _ignored_if_already_stopped = self.commands.send(EngineCommand::Shutdown);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            eprintln!("isp-lab: поток движка завершился паникой");
        }
    }
}
