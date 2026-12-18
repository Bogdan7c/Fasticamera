//! Словарь записи сцены: что вызывающий сообщает писателю и что получает в ответ.

use std::sync::Arc;

use camera_contract::frame_passport::StreamPassport;

use super::frame_line::CameraLossBefore;
use super::manifest::{DataSync, JournalLink, SceneCounters, SceneEnding, SceneId, SceneLimits};
use super::warm_up::WarmUpPlan;
use crate::events::FrameIndex;
use crate::layout::{BufferLayout, RegionRequest};
use crate::manifest::{EnvironmentFacts, RecordingEnvironment, SeriesOrigin, SeriesStamp};
use crate::writer::FrameHeader;

/// Всё, что известно о сцене в её начале.
#[derive(Debug, Clone)]
pub struct SceneStart {
    pub scene_id: SceneId,
    pub origin: SeriesOrigin,
    pub environment: RecordingEnvironment,
    /// Ревизия исходников сборки; `None` — сборка её не сообщила.
    pub build_revision: Option<String>,
    pub started: SeriesStamp,
    pub start_facts: EnvironmentFacts,
    pub limits: SceneLimits,
    /// Разгон, с которым идёт сцена (FR85): первые секунды её кадров помечены как набор памяти.
    pub warm_up: WarmUpPlan,
}

/// Поток камеры, который начинает давать кадры.
#[derive(Debug, Clone)]
pub struct StreamSource {
    pub passport: Arc<StreamPassport>,
    /// Раскладка буфера камеры — из описания буфера, не выведенная.
    pub buffer: BufferLayout,
    /// Что писать из кадра. Сцена с телефона пишет весь буфер (FR68).
    pub regions: Vec<RegionRequest>,
}

/// Кадр, который просят записать.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneFrameHeader {
    pub frame: FrameHeader,
    /// Потеряла ли камера кадры прямо перед этим.
    pub camera_loss_before: CameraLossBefore,
}

/// Полный ответ камеры, который приходит вместе с кадром (E97). Внутренний словарь писателя: снаружи — два метода
/// (`write_frame` и `write_frame_with_raw_result`), чтобы на месте вызова было видно, есть капля или нет.
#[derive(Debug, Clone, Copy)]
pub(super) enum RawResultInput<'bytes> {
    Absent,
    Present(&'bytes [u8]),
}

/// Сколько места в сцене занято и сколько позволено: по этому приложение считает, сколько осталось писать.
///
/// «Занято» считается по тому же правилу, по которому писатель отвечает [`SceneFrameOutcome::SceneFull`]: это
/// файлы кадров всех потоков. Файлы датчиков, звука, полных ответов камеры и описаний в предел не входят (их около
/// процента от кадров), поэтому рассчитывать на них место не надо.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneCapacity {
    pub limit_bytes: u64,
    pub used_bytes: u64,
}

impl SceneCapacity {
    /// Сколько байт кадров ещё поместится.
    pub fn remaining_bytes(&self) -> u64 {
        self.limit_bytes.saturating_sub(self.used_bytes)
    }
}

/// Что стало с кадром.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "кадр мог не поместиться: тогда сцену пора закрывать"]
pub enum SceneFrameOutcome {
    Written(FrameIndex),
    /// Кадр не поместился бы в предел объёма и НЕ записан. Сцену закрывают исходом `SceneEnding::SizeLimit`.
    SceneFull,
}

/// Что стало с журналом к моменту закрытия сцены.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalAtClosing {
    /// Журнал закрыт и лежит в каталоге сцены под этим именем.
    InSceneDirectory {
        file_name: String,
    },
    Missing {
        reason: String,
    },
}

/// Закрывающие факты сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneClosing {
    pub ending: SceneEnding,
    pub end_facts: EnvironmentFacts,
    pub journal: JournalAtClosing,
    /// Сколько раз приёмник кадров камеры упёрся в предел пула за сцену (кадры задержаны, не потеряны).
    pub reader_pool_exhaustions: u64,
}

/// Итог закрытой сцены.
#[derive(Debug, Clone, PartialEq)]
#[must_use = "в итоге видно, дошли ли данные до носителя и нашёлся ли журнал"]
pub struct SceneSummary {
    pub scene_id: SceneId,
    pub ending: SceneEnding,
    pub counters: SceneCounters,
    pub data_sync: DataSync,
    pub journal: JournalLink,
}
