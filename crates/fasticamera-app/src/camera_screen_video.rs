//! Граница экрана с видеозаписью: порт [`VideoScreenPort`], контекст [`VideoPortContext`] и счётчики исходов.
//!
//! Контракт (см. `camera_screen::video::contract`): экран отдаёт намерение и сразу получает номер команды или
//! отказ постановки в очередь ([`VideoCommandSubmission`]) — НЕ «исполнено». Исходы команд, концы записи и
//! снимки состояния приходят позже порцией [`VideoRecorderUpdate`]. Исполняет команды долгоживущая служба
//! [`crate::video_control::VideoControlService`] на своём потоке; поток рендера здесь ничего не ждёт.

use std::sync::{Arc, Mutex, PoisonError};

use camera_contract::geometry::SensorOrientation;
use camera_contract::ids::LensFacing;
use camera_screen::{
    RecordingEndCause, RecordingEndResult, ScreenAction, VideoCommandOutcome, VideoCommandSubmission,
    VideoRecorderEvent, VideoRecorderUpdate, VideoScreenIntent, VideoSubmitRejection,
};
use settings_contract::{FrontMirror, PhotoFormat, VideoSettings};
use shell_contract::orientation::DeviceOrientation;

use crate::camera_screen_effects::EffectCounters;

/// В каком режиме сейчас экран — от этого зависит, нужен ли фоновый опрос носителя (только в `VIDEO`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenVideoMode {
    /// Экран в режиме `VIDEO`: носитель опрашивается (по событиям и редко по таймеру для SAF/USB).
    VideoMode,
    /// Любой другой режим (`PHOTO` и т.п.) или экрана нет: носитель не опрашивается.
    #[default]
    OtherMode,
}

/// Срез контекста экрана для запуска и контроля видеозаписи.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoPortContext {
    pub settings: VideoSettings,
    pub photo_format: PhotoFormat,
    pub facing: LensFacing,
    pub orientation_degrees: u16,
    /// Режим экрана (для политики опроса носителя).
    pub screen_mode: ScreenVideoMode,
    /// Зеркалить ли фронтальную камеру в файле `Dual-Cam` (как видит экран): уходит во взвод превью.
    pub front_mirror: FrontMirror,
    /// Кадр превью фото на экране (соотношение сторон `PHOTO`): QuickTake берёт из него окно `16:9`.
    pub photo_source_frame: video_contract::VideoSourceFrame,
    /// Тумблер «RAW Scene» (Настройки → Debug): включён — кнопка записи в режиме ВИДЕО снимает сцену, а не видео.
    /// Выбор делается в момент нажатия, поэтому тумблер едет в том же контексте, что и настройки видео.
    pub raw_scene: settings_contract::RawSceneSwitch,
    /// Тумблер «Reference Frames»: сцена сохраняет кадры-эталоны (FR124). Читается в момент нажатия.
    pub reference_frames: settings_contract::ReferenceFramesSwitch,
}

impl Default for VideoPortContext {
    fn default() -> Self {
        Self {
            settings: VideoSettings::default(),
            photo_format: PhotoFormat::Heif,
            facing: LensFacing::Back,
            orientation_degrees: 90,
            screen_mode: ScreenVideoMode::OtherMode,
            front_mirror: FrontMirror::AsSensor,
            photo_source_frame: video_contract::VideoSourceFrame::MatchesFile,
            raw_scene: settings_contract::RawSceneSwitch::Off,
            reference_frames: settings_contract::ReferenceFramesSwitch::Off,
        }
    }
}

/// Угол поворота контейнера MP4/MOV (`MediaMuxer.setOrientationHint`, `0 | 90 | 180 | 270`) для исходного
/// landscape-буфера видеокодера по формуле Android Camera2 (`(sensor + знак * телефон) mod 360`).
///
/// Кодер пишет сырой кадр в естественной ориентации стартового сенсора без поворота пикселей, поэтому в
/// портрете (`DeviceOrientation::Portrait`) контейнеру нужен `90°` для задней камеры (`SensorOrientation::Degrees90`)
/// и `270°` для фронтальной (`SensorOrientation::Degrees270`), иначе вертикальное видео воспроизводится боком.
pub fn video_orientation_hint_degrees(sensor: SensorOrientation, facing: LensFacing, device: DeviceOrientation) -> u16 {
    let device_cw_turns = match device {
        DeviceOrientation::Portrait => 0_i32,
        DeviceOrientation::LandscapeRight => 1,
        DeviceOrientation::PortraitUpsideDown => 2,
        DeviceOrientation::LandscapeLeft => 3,
    };
    let signed_device_turns = match facing {
        LensFacing::Front => -device_cw_turns,
        LensFacing::Back | LensFacing::External => device_cw_turns,
    };
    let total_turns =
        (i32::try_from(sensor.quarter_turns_clockwise()).unwrap_or(0) + signed_device_turns).rem_euclid(4);
    u16::try_from(total_turns * 90).unwrap_or(0)
}

/// Порт видеозаписи для [`crate::camera_screen_effects::EffectExecutor`] (живёт на потоке рендера, не блокирует).
pub trait VideoScreenPort: Send {
    /// Ставит команду в очередь службы. Возвращает номер или причину, по которой поставить нельзя.
    fn submit(&mut self, intent: VideoScreenIntent, ctx: &VideoPortContext) -> VideoCommandSubmission;

    /// Сообщает службе свежий контекст экрана (последнее значение побеждает, это не очередь).
    fn update_context(&mut self, ctx: &VideoPortContext);

    /// Забирает накопленные события (по порядку) и свежий снимок. Пусто — нового нет.
    fn poll_updates(&mut self) -> VideoRecorderUpdate;
}

/// Заглушка видеопорта, когда рекордер не подключён (фото-сценарии, рендер-стенды).
pub struct AbsentVideoPort;

impl VideoScreenPort for AbsentVideoPort {
    fn submit(&mut self, _intent: VideoScreenIntent, _ctx: &VideoPortContext) -> VideoCommandSubmission {
        VideoCommandSubmission::Rejected {
            reason: VideoSubmitRejection::NoRecorder,
        }
    }

    fn update_context(&mut self, _ctx: &VideoPortContext) {}

    fn poll_updates(&mut self) -> VideoRecorderUpdate {
        VideoRecorderUpdate::default()
    }
}

/// Счётчики видеокоманд в [`EffectCounters`]: считают настоящие исходы, а не постановку в очередь.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoIntentCounters {
    /// Команд поставлено в очередь службы (получили номер).
    pub submitted: u64,
    /// Команд, которые не удалось поставить (нет рекордера, служба закрыта/упала, экран заменён).
    pub submit_rejected: u64,
    /// Исходов «принято».
    pub accepted: u64,
    /// Исходов «отказ» (предусловие: носитель, фаза).
    pub refused: u64,
    /// Исходов «сбой» (кодер, рендер, платформа).
    pub failed: u64,
    /// Записей, остановленных автоматически (USB, место, перегрев, фон, сбой).
    pub automatic_stops: u64,
    /// Записей, файл которых не сохранён.
    pub recordings_lost: u64,
    /// Сколько раз служба управления видео упала.
    pub control_lost: u64,
}

impl VideoIntentCounters {
    fn note_submission(&mut self, submission: VideoCommandSubmission) {
        match submission {
            VideoCommandSubmission::Submitted { .. } => self.submitted += 1,
            VideoCommandSubmission::Rejected { .. } => self.submit_rejected += 1,
        }
    }

    fn note_event(&mut self, event: &VideoRecorderEvent) {
        match event {
            VideoRecorderEvent::CommandFinished { outcome, .. } => match outcome {
                VideoCommandOutcome::Accepted => self.accepted += 1,
                VideoCommandOutcome::Refused(_) => self.refused += 1,
                VideoCommandOutcome::Failed(_) => self.failed += 1,
            },
            VideoRecorderEvent::RecordingEnded { cause, result } => {
                if cause.is_automatic() && *cause != RecordingEndCause::AppShutdown {
                    self.automatic_stops += 1;
                }
                if matches!(result, RecordingEndResult::Lost { .. }) {
                    self.recordings_lost += 1;
                }
            }
            // Конец сцены — не «запись, чей файл потерян»: у сцены файла видео нет. Автоматический конец считается
            // так же, как автостоп записи (человек стоп не нажимал); баннер и затвор — забота экрана.
            VideoRecorderEvent::RawSceneEnded { reason } => {
                if reason.is_automatic() {
                    self.automatic_stops += 1;
                }
            }
            VideoRecorderEvent::ControlLost => self.control_lost += 1,
        }
    }
}

/// Ставит намерение экрана в очередь видеопорта и возвращает экрану номер/отказ обратным действием.
pub(crate) fn submit_video_intent(
    port: &mut dyn VideoScreenPort,
    intent: VideoScreenIntent,
    ctx: &VideoPortContext,
    counters: &mut EffectCounters,
) -> ScreenAction {
    let kind = intent.kind();
    let submission = port.submit(intent, ctx);
    counters.video.note_submission(submission);
    ScreenAction::VideoCommandSubmitted { kind, submission }
}

/// Забирает обновления видеопорта для экрана и считает исходы. `None` — нового нет.
pub(crate) fn poll_video_updates(
    port: &mut dyn VideoScreenPort,
    ctx: &VideoPortContext,
    counters: &mut EffectCounters,
) -> Option<VideoRecorderUpdate> {
    port.update_context(ctx);
    let update = port.poll_updates();
    for event in &update.events {
        counters.video.note_event(event);
    }
    (!update.is_empty()).then_some(update)
}

/// Потокобезопасный журнал URI сохранённых роликов и видео-фото для диагностики и smoke-сценария `video`.
#[derive(Debug, Clone, Default)]
pub struct RecordedVideoJournal {
    inner: Arc<Mutex<(Vec<String>, Vec<String>)>>,
}

impl RecordedVideoJournal {
    pub fn record_video(&self, uri: Option<String>) {
        if let Some(uri) = uri {
            self.inner.lock().unwrap_or_else(PoisonError::into_inner).0.push(uri);
        }
    }

    pub fn record_still(&self, uri: String) {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).1.push(uri);
    }

    pub fn snapshot(&self) -> (Vec<String>, Vec<String>) {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[cfg(test)]
#[path = "camera_screen_video_tests.rs"]
mod camera_screen_video_tests;
