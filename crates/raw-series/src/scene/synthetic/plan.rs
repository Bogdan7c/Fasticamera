//! Сценарий синтетической сцены: что на ней происходит и что она кладёт кроме кадров.

use camera_contract::three_a::RequestOrigin;

use super::appearance::SyntheticAppearance;
use super::content::SyntheticFrameLayout;
use crate::manifest::InterruptionCause;
use crate::scene::manifest::{SceneEnding, SceneId, SceneLimits};
use crate::scene::warm_up::WarmUpPlan;

/// Что происходит в сцене.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntheticAct {
    /// Столько шагов подряд; на каждом шаге каждый открытый поток снимает по кадру.
    Frames(u32),
    /// Один шаг, на котором основная камера снимает кадр по разовому запросу.
    OneShot(RequestOrigin),
    /// Один шаг, на котором у кадра основной камеры нет ответа камеры.
    FrameWithoutCapture,
    /// Основная камера теряет столько кадров: в метках дыра, следующий кадр несёт пометку.
    CameraLoss(std::num::NonZeroU32),
    /// Основной поток переключается на другую камеру. `unrecorded_frames` — сколько кадров старой камеры лежало в
    /// очереди рекордера и выброшено при смене (0 — очередь была пуста); они названы в заголовке нового сегмента.
    SwitchCamera {
        camera: &'static str,
        cause: InterruptionCause,
        unrecorded_frames: u32,
    },
    /// Открывается вторая камера.
    OpenSecondary,
    /// Запись стоит на паузе столько шагов кадра; камера работает дальше.
    Pause { steps: u32 },
    /// Кольцо гироскопа вытеснило показания за столько шагов кадра.
    GyroLoss { steps: u32 },
    /// Микрофон замолчал на один шаг звука.
    AudioGap,
    /// Разгон кончился на последнем записанном кадре основной камеры.
    EndWarmUp,
    /// Опись памяти: у владельцев `RESET_OWNERS` память сброшена на первом кадре основной камеры, `KEPT_OWNER`
    /// оставлена.
    RecordMemory,
}

/// Что кроме кадров, гироскопа, гравитации и звука кладёт синтетическая сцена. По умолчанию — ничего.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyntheticContent {
    /// Акселерометр, необработанные гироскоп и акселерометр и датчик света производителя.
    pub extra_sensors: bool,
    /// Полный ответ камеры («капля») у каждого кадра, у которого есть ответ камеры.
    pub raw_results: bool,
    /// Описания камер целиком («1», «2», «3»).
    pub camera_descriptions: bool,
    /// Часть конфигурации «белое».
    pub white: bool,
}

impl SyntheticContent {
    /// Всё, что умеет формат.
    pub const ALL: Self = Self {
        extra_sensors: true,
        raw_results: true,
        camera_descriptions: true,
        white: true,
    };
}

/// Сценарий синтетической сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticScenePlan {
    pub scene_id: SceneId,
    pub layout: SyntheticFrameLayout,
    pub limits: SceneLimits,
    pub acts: Vec<SyntheticAct>,
    /// Писать ли звук.
    pub with_audio: bool,
    pub content: SyntheticContent,
    pub warm_up: WarmUpPlan,
    pub ending: SceneEnding,
    /// Сколько раз приёмник кадров камеры упёрся в предел пула (пишется в итог сцены; у обычной сцены — ноль).
    pub reader_pool_exhaustions: u64,
    /// Калибровка цвета, картинка и движение; по умолчанию — как у эталонных сцен.
    pub appearance: SyntheticAppearance,
}

impl SyntheticScenePlan {
    /// Простая сцена: одна камера, `frames` кадров подряд, один сегмент.
    pub fn plain(scene_id: SceneId, frames: u32) -> Self {
        Self {
            scene_id,
            layout: SyntheticFrameLayout::SMALL,
            limits: SceneLimits {
                scene_bytes: u64::MAX,
                segment_bytes: u64::MAX,
            },
            acts: vec![SyntheticAct::Frames(frames)],
            with_audio: false,
            content: SyntheticContent::default(),
            warm_up: WarmUpPlan {
                duration_nanos: 3_000_000_000,
            },
            ending: SceneEnding::Stopped,
            reader_pool_exhaustions: 0,
            appearance: SyntheticAppearance::default(),
        }
    }

    /// Сцена, в которой есть всё, что умеет формат: разрез по размеру, смена объектива, вторая камера, пауза,
    /// потеря камеры, вспышка, кадр без ответа камеры, дыры датчиков и звука.
    pub fn everything(scene_id: SceneId) -> Self {
        use camera_contract::flash::FlashShotId;
        let layout = SyntheticFrameLayout::SMALL;
        Self {
            limits: SceneLimits {
                scene_bytes: u64::MAX,
                // Шесть кадров на файл: длинные отрезки ниже режутся по размеру.
                segment_bytes: layout.frame_length() * 6,
            },
            acts: vec![
                SyntheticAct::Frames(8),
                SyntheticAct::RecordMemory,
                SyntheticAct::EndWarmUp,
                SyntheticAct::CameraLoss(std::num::NonZeroU32::MIN),
                SyntheticAct::Frames(2),
                SyntheticAct::OneShot(RequestOrigin::FlashStill { shot: FlashShotId(7) }),
                SyntheticAct::FrameWithoutCapture,
                SyntheticAct::SwitchCamera {
                    camera: "3",
                    cause: InterruptionCause::CameraSwitched,
                    unrecorded_frames: 2,
                },
                SyntheticAct::Frames(3),
                SyntheticAct::OpenSecondary,
                SyntheticAct::Frames(4),
                SyntheticAct::Pause { steps: 5 },
                SyntheticAct::Frames(3),
                SyntheticAct::GyroLoss { steps: 2 },
                SyntheticAct::AudioGap,
                SyntheticAct::Frames(2),
            ],
            with_audio: true,
            content: SyntheticContent::ALL,
            ..Self::plain(scene_id, 0)
        }
    }
}
