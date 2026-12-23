//! Маршрут RAW-сцены внутри драйвера видео (sim-04): когда нажатие записи снимает сцену, а не видео, и как сцена
//! видна остальным путям драйвера (опрос, пауза, стоп, факты, готовность).
//!
//! Это дочерний модуль драйвера: он видит его поля, но вся логика сцены живёт в `scene_recording`. Здесь только
//! склейка «команда экрана ↔ служба сцены ↔ событие для экрана».
//!
//! # Что решено
//! * Сцену выбирает НАЖАТИЕ: тумблер включён и это обычная запись режима ВИДЕО (QuickTake и фото — как раньше).
//! * Отказ старта сцены — одно событие `RawSceneEnded { StartFailed }` БЕЗ `CommandFinished` для старта: экран
//!   по нему сбрасывает ожидание команды сам, баннер «сцена не началась» показывает один.
//! * Идущая сцена останавливается уходом приложения в фон (`AppPaused`): сигнал прерывания видео её не видит.
//! * Тепло сцену не останавливает: политика нагрева не меняется (FR: сбой на перегреве — дефект, а не причина).

use camera_contract::ids::LensFacing;
use camera_contract::zoom::StandbyPolicy;
use std::time::Instant;

use camera_screen::effect::VideoRecordingKind;
use camera_screen::{
    RawSceneEndReason, RawSceneReadiness, VideoCommandId, VideoCommandKind, VideoCommandOutcome, VideoCommandProblem,
    VideoFacts, VideoRecorderEvent,
};
use raw_series::SeriesOrigin;
use raw_series_recorder::{ReferenceTrackRequest, StopReason};

use super::{AppPresence, PauseDirection, VideoPortContext, VideoRecorderDriver};
use crate::scene_recording::{SceneCleaner, SceneEnd, SceneRecordingService, SceneStartRequest, SecondCamera};

const LOG_TARGET: &str = "fasticamera::video_control";

impl VideoRecorderDriver {
    /// Подключает службу сцены (приложение собирает её, если платформа умеет снимать сцены).
    #[must_use]
    pub fn with_scene_recording(mut self, service: SceneRecordingService) -> Self {
        self.scene = Some(service);
        self
    }

    /// Ручка очистки закрытых сцен для эффекта «Clear Scenes»; `None` — сцены не снимаются.
    pub fn scene_cleaner(&self) -> Option<SceneCleaner> {
        self.scene.as_ref().map(SceneRecordingService::cleaner)
    }

    /// Идёт ли сцена (в том числе на паузе).
    pub(super) fn scene_active(&self) -> bool {
        self.scene.as_ref().is_some_and(SceneRecordingService::is_active)
    }

    /// Снимет ли нажатие записи сцену: тумблер включён и это обычная запись режима ВИДЕО.
    pub(super) fn scene_chosen_for(kind: VideoRecordingKind, context: &VideoPortContext) -> bool {
        matches!(kind, VideoRecordingKind::Standard) && context.raw_scene.is_on()
    }

    /// Старт сцены по нажатию записи. Возвращает события для экрана.
    pub(super) fn execute_scene_start(
        &mut self,
        id: VideoCommandId,
        context: &VideoPortContext,
    ) -> Vec<VideoRecorderEvent> {
        let kind = VideoCommandKind::StartRecording;
        // Те же отказы, что у видео: экран уже умеет их показывать.
        let refusal = if self.presence == AppPresence::Background {
            Some(VideoCommandProblem::AppInBackground)
        } else if self.is_recording_active() {
            Some(VideoCommandProblem::RecorderBusy)
        } else if !self.recorder.is_preview_armed() {
            Some(VideoCommandProblem::PreviewNotArmed)
        } else {
            None
        };
        if let Some(problem) = refusal {
            let outcome = VideoCommandOutcome::Refused(problem);
            return vec![VideoRecorderEvent::CommandFinished { id, kind, outcome }];
        }
        self.sync_live_settings(context);
        match self.try_start_scene(context) {
            Ok(()) => vec![VideoRecorderEvent::CommandFinished {
                id,
                kind,
                outcome: VideoCommandOutcome::Accepted,
            }],
            Err(detail) => {
                tracing::warn!(target: LOG_TARGET, %detail, "сцена не началась");
                vec![VideoRecorderEvent::RawSceneEnded {
                    reason: RawSceneEndReason::StartFailed,
                }]
            }
        }
    }

    /// Движок узнаёт о записи ДО начала сцены: `Lock Camera`, запрет пересборки потока и ограничение тёплой камеры
    /// должны действовать уже с первого её кадра. Отказ старта возвращает движок в «не пишем».
    fn try_start_scene(&mut self, context: &VideoPortContext) -> Result<(), String> {
        let Some(scene) = self.scene.as_ref() else {
            return Err("тумблер RAW Scene включён, но в сборке нет платформы для сцен".to_owned());
        };
        self.recorder.tell_camera_standby_policy(scene.standby_policy());
        self.recorder.tell_camera_recording_started();
        let started = self.start_scene_service(context);
        if started.is_err() {
            self.release_camera_after_scene();
        }
        started
    }

    /// Сцены больше нет (любой конец или отказ старта): камера свободна, поток сверяется с тумблером.
    fn release_camera_after_scene(&self) {
        self.recorder.tell_camera_recording_stopped();
        self.recorder.tell_camera_standby_policy(StandbyPolicy::Unrestricted);
        self.recorder.settle_stream_after_scene();
    }

    fn start_scene_service(&mut self, context: &VideoPortContext) -> Result<(), String> {
        let Some(scene) = self.scene.as_mut() else {
            return Err("служба сцены не подключена".to_owned());
        };
        // Вторая камера Dual-Cam — фронтальная. Когда в кадре она сама, второго потока нет: сцену снимает одна
        // основная камера, как и после переворота посреди сцены (FR95).
        let second_camera_exists = context.settings.dual_cam.enabled.is_enabled() && context.facing == LensFacing::Back;
        let second_camera = if second_camera_exists {
            SecondCamera::Include
        } else {
            SecondCamera::Skip
        };
        let reference_frames = if context.reference_frames.is_on() {
            ReferenceTrackRequest::Record
        } else {
            ReferenceTrackRequest::Off
        };
        let request = SceneStartRequest {
            origin: SeriesOrigin::Shutter,
            second_camera,
            reference_frames,
        };
        scene.start(&request).map_err(|refusal| refusal.to_string())
    }

    /// Опрос идущей сцены: освежает факты и закрывает сцену, которую рекордер кончил сам, или если приложение ушло
    /// в фон. `None` — сцена идёт дальше.
    pub(super) fn poll_scene(&mut self) -> Option<VideoRecorderEvent> {
        let presence = self.presence;
        let scene = self.scene.as_mut()?;
        let ended = if presence == AppPresence::Background {
            scene.stop(StopReason::AppBackgrounded)
        } else {
            scene.poll()
        };
        self.finish_scene(ended)
    }

    /// Остановка сцены по просьбе (стоп человеком или выключение службы).
    pub(super) fn stop_scene(&mut self, reason: StopReason) -> Option<VideoRecorderEvent> {
        let ended = self.scene.as_mut()?.stop(reason);
        self.finish_scene(ended)
    }

    /// Любой конец сцены проходит здесь: движок камеры не должен остаться в «идёт запись».
    fn finish_scene(&self, ended: Option<SceneEnd>) -> Option<VideoRecorderEvent> {
        let ended = ended?;
        self.release_camera_after_scene();
        Some(scene_end_event(ended))
    }

    /// Пауза и продолжение во время сцены не делаются (FR92): на паузе обработка идёт на кадрах, которые в сцену не
    /// пишутся, и память алгоритмов телефона расходится с ПК. Кнопки паузы на экране нет; это защита от команды в обход
    /// экрана или запоздавшей гонки. Отказ одинаков для обоих направлений и ничего не трогает в сцене.
    pub(super) fn refuse_pause_or_resume_during_scene(direction: PauseDirection) -> VideoCommandOutcome {
        let what = match direction {
            PauseDirection::Pause => "пауза",
            PauseDirection::Resume => "продолжение",
        };
        VideoCommandOutcome::Refused(VideoCommandProblem::PlatformFailed {
            detail: format!("{what} недоступна во время RAW-сцены"),
        })
    }

    /// Снимок во время сцены не делается (кнопка на экране скрыта; это защита от команды в обход экрана).
    pub(super) fn refuse_still_during_scene() -> VideoCommandOutcome {
        VideoCommandOutcome::Refused(VideoCommandProblem::PlatformFailed {
            detail: "снимок недоступен во время RAW-сцены".to_owned(),
        })
    }

    /// Освежает готовность кнопки записи (место на накопителе читается не чаще, чем раз в `readiness_refresh`).
    pub(super) fn refresh_scene_readiness(&mut self, now: Instant) {
        self.scene_readiness = match self.scene.as_mut() {
            Some(scene) if self.context.raw_scene.is_on() => scene.readiness(now),
            Some(_) | None => RawSceneReadiness::NotArmed,
        };
    }

    /// Накладывает на факты экрана то, что знает сцена: состояние записи, время, этап и готовность.
    pub(super) fn overlay_scene_facts(&self, facts: &mut VideoFacts) {
        facts.raw_scene_readiness = self.scene_readiness;
        let Some(scene) = self.scene.as_ref().filter(|scene| scene.is_active()) else {
            return;
        };
        facts.recording_state = scene.state();
        facts.recorded_duration_us = scene.elapsed_us(self.now());
        facts.raw_scene = scene.facts();
        // Место и носитель видео к сцене не относятся: ни оценки «осталось на видео», ни предупреждений.
        facts.space_estimate = None;
        // Сцена идёт — готовность остаётся «взведена» (договор экрана).
        if !facts.raw_scene_readiness.is_armed() {
            facts.raw_scene_readiness = RawSceneReadiness::Armed { useful_capacity_us: 0 };
        }
    }
}

/// Конец сцены → событие экрана. Итог записи сцены уходит в лог: сбой итога не прячется.
fn scene_end_event(end: SceneEnd) -> VideoRecorderEvent {
    match &end.closure.summary {
        Ok(_) => {
            tracing::info!(target: LOG_TARGET, reason = ?end.reason, detail = %end.closure.detail, "сцена закрыта")
        }
        Err(error) => tracing::error!(
            target: LOG_TARGET,
            reason = ?end.reason,
            %error,
            detail = %end.closure.detail,
            "сцена закрыта с ошибкой итога"
        ),
    }
    VideoRecorderEvent::RawSceneEnded { reason: end.reason }
}
