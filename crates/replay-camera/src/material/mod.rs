//! Материал сцены: неизменяемый индекс того, что подавать приложению.
//!
//! Строится один раз при открытии ([`SceneMaterial::open`]) и дальше только читается: его держат под `Arc` поток
//! подачи основной камеры, поток второй камеры и каталог устройства. Байты кадров в память не читаются — у каждого
//! кадра лежит ручка, по которой поток подачи читает их прямо в буфер видеокарты.

mod build;
mod error;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use camera_contract::capture_result::CaptureResultMeta;
use camera_contract::frame_passport::{CaptureColorHints, FrameSequence, StreamPassport};
use camera_contract::ids::CameraId;
use camera_contract::white::WhiteTransition;
use camera_source::{FrameMemoryLayout, SourceDevice, SourceSettings};
use raw_series::FrameIndex;
use raw_series::scene::{FrameBytes, RawResultBlob};
use scene_inputs::{PhoneTempoInputs, SceneBrief, SceneCompletion, SceneStream, WarmUpBoundary};

use crate::timeline::SceneName;

pub use error::MaterialError;

/// Кадр материала.
#[derive(Debug, Clone)]
pub struct MaterialFrame {
    /// Номер кадра в потоке сцены.
    pub index: FrameIndex,
    /// Метка сенсора телефона, нс (на часы ПК её переводит `timeline`).
    pub scene_ns: i64,
    /// Номер кадра камеры, под которым кадр записан (`seq` журнала).
    pub recorded_sequence: FrameSequence,
    pub layout: FrameMemoryLayout,
    /// Ответ камеры на кадр; `None` — телефон его не получил.
    pub capture: Option<CaptureResultMeta>,
    /// Цветовые подсказки того же ответа; есть ровно тогда, когда есть [`Self::capture`].
    pub color: Option<CaptureColorHints>,
    /// Байты кадра: читаются [`FrameBytes::read_into`] из любого потока.
    pub bytes: FrameBytes,
    /// Полный ответ камеры («капля»), если рекордер его писал.
    pub raw_result: Option<RawResultBlob>,
}

/// Дыра между кадрами отрезка. Соседние кадры через неё не склеиваются.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaterialGap {
    /// Кадры потеряла камера: их не видел и телефон.
    CameraLost { frames: u64 },
    /// Телефон кадры обработал, а в записи их нет. `reasons` — причины рекордера словами и числами.
    RecorderLost { frames: u64, reasons: Vec<(String, u64)> },
    /// Запись стояла на паузе, камера работала дальше.
    Paused { paused_at_ns: i64, resumed_at_ns: i64 },
}

/// Элемент отрезка по порядку времени.
#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "кадров в отрезке подавляющее большинство, а дыры единичны: Box на каждый кадр ничего не сэкономил бы"
)]
pub enum MaterialItem {
    Frame(MaterialFrame),
    Gap(MaterialGap),
}

/// Отрезок съёмки: подряд идущие кадры одного непрерывного потока одной камеры (один паспорт).
#[derive(Debug, Clone)]
pub struct SceneRun {
    /// Камера внутри сцены.
    pub camera: CameraId,
    pub stream: SceneStream,
    /// Паспорт потока, как его видел ISP телефона. Камеру в нём подача заменяет на открытую движком.
    pub passport: Arc<StreamPassport>,
    pub items: Vec<MaterialItem>,
}

impl SceneRun {
    /// Записанная частота кадров, к/с.
    pub fn recorded_fps(&self) -> u32 {
        self.passport.frame_rate.frames_per_second()
    }

    /// Кадры отрезка по порядку (без дыр).
    pub fn frames(&self) -> impl Iterator<Item = &MaterialFrame> {
        self.items.iter().filter_map(|item| match item {
            MaterialItem::Frame(frame) => Some(frame),
            MaterialItem::Gap(_) => None,
        })
    }
}

/// Открытая сцена, готовая к подаче.
#[derive(Debug)]
pub struct SceneMaterial {
    name: SceneName,
    directory: PathBuf,
    brief: SceneBrief,
    completion: SceneCompletion,
    main: Vec<SceneRun>,
    secondary: Vec<SceneRun>,
    device: Option<SourceDevice>,
    settings: SourceSettings,
    /// Переход указания белой на старте записи.
    white_transition: WhiteTransition,
    descriptions: BTreeMap<CameraId, Arc<[u8]>>,
    has_audio: bool,
    warnings: Vec<String>,
    /// Темп телефона из журнала; `None` — записей «время железа» нет.
    phone_tempo: Option<PhoneTempoInputs>,
}

impl SceneMaterial {
    /// Открывает каталог сцены и строит индекс подачи.
    pub fn open(directory: &Path) -> Result<Arc<Self>, MaterialError> {
        build::open(directory).map(Arc::new)
    }

    /// Имя сцены (из манифеста).
    pub fn name(&self) -> SceneName {
        self.name.clone()
    }

    /// Каталог сцены: по нему датчики и звук открывают свой читатель.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Отрезки потока по порядку; пусто — такого потока в сцене нет.
    pub fn runs(&self, stream: SceneStream) -> &[SceneRun] {
        match stream {
            SceneStream::Main => &self.main,
            SceneStream::Secondary => &self.secondary,
        }
    }

    /// С каким переходом белая была опубликована, когда началась запись; у сцены без такой записи — «скачком».
    pub fn white_transition(&self) -> WhiteTransition {
        self.white_transition
    }

    pub fn brief(&self) -> &SceneBrief {
        &self.brief
    }

    pub fn completion(&self) -> &SceneCompletion {
        &self.completion
    }

    /// Метка первого кадра после разгона; `None` — граница неизвестна или разгон не кончился
    /// (различить это — [`Self::warm_up`]).
    pub fn first_useful_frame_ns(&self) -> Option<i64> {
        match self.brief.warm_up {
            WarmUpBoundary::EndsAt { first_useful_frame, .. } => Some(first_useful_frame.sensor_timestamp.as_nanos()),
            WarmUpBoundary::Unknown { .. } | WarmUpBoundary::NeverEnds { .. } => None,
        }
    }

    pub fn warm_up(&self) -> WarmUpBoundary {
        self.brief.warm_up
    }

    /// Устройство, которым снята сцена; `None` — сцена его не называет (см. [`Self::warnings`]).
    pub fn device(&self) -> Option<&SourceDevice> {
        self.device.as_ref()
    }

    /// Тексты настроек, вида и белого, с которыми шла запись.
    pub fn settings(&self) -> &SourceSettings {
        &self.settings
    }

    /// Описание камеры целиком («капля»), если сцена его хранит.
    pub fn description(&self, camera: &CameraId) -> Option<&Arc<[u8]>> {
        self.descriptions.get(camera)
    }

    /// Все описания камер, лежащие в сцене.
    pub fn descriptions(&self) -> impl Iterator<Item = (&CameraId, &Arc<[u8]>)> {
        self.descriptions.iter()
    }

    pub fn has_audio(&self) -> bool {
        self.has_audio
    }

    /// Что телефон записал о своём темпе (E51); `None` — записей «время железа» нет.
    pub fn phone_tempo(&self) -> Option<&PhoneTempoInputs> {
        self.phone_tempo.as_ref()
    }

    /// Что при открытии пошло не так, но играть не мешает.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}
