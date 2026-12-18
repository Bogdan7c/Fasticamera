//! Общий стенд интеграционных тестов рекордера сцены (подключается в каждый тестовый файл целиком).

#![allow(dead_code, unused_imports, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

pub mod camera;
pub mod camera_side;
pub mod journal;
pub mod ports;
pub mod rig;
pub mod sensors;
pub mod storage;

pub use camera::*;
pub use camera_side::{CameraSide, WAIT, wait_for};
pub use journal::{TestJournal, event_names, events_named};
pub use ports::{
    CoolPhone, FREE_SPACE_UNMEASURABLE, FakeDescriptions, FakeFreeSpace, FixedClock, ReadGate, TestDir,
    description_bytes_of,
};
pub use rig::*;
pub use storage::{
    LimitedStorage, OpenGateOnDrop, ScriptedStorage, SinkBehavior, SinkProbe, SyncFailingStorage, WriteGate,
};
