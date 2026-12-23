//! Исполнитель эффектов экрана камеры (сессия 12): превращает намерения [`Effect`] в вызовы сервисов.
//!
//! Экран ничего не вызывает сам — он отдаёт `Effect`, а этот модуль знает, кому они адресованы:
//! * `Camera` → ручка движка ([`CameraIntentPort`]);
//! * `Haptic` → [`HapticsService`];
//! * `OpenSystemGallery` → [`ShellCommands::open_system_gallery`];
//! * `Lens` → ящик намерений объектива [`LensIntentChannel`] (сессия 13): «последнее побеждает», НЕ очередь команд
//!   движка — промежуточные значения колеса и щипка не копятся;
//! * `Viewfinder` → команда рендеру `SetFraming` через [`RenderControl`] (решение 93: место кадра решает экран);
//! * `Capture` → [`CaptureService`] (фейк до сессии 14), запрос передаётся целиком (с моментом нажатия);
//! * `Look` → [`LookEffects`] (отдельный модуль): библиотека пресетов, команда `SetLook` рендеру, запись файла
//!   отдельным потоком; запрос снимка (`Capture`) получает значения вида НА МОМЕНТ обработки эффекта;
//! * `PlayShutterSound` → [`ShutterSoundService`]: отказ (`NotAttached`, `Backpressure`) — счётчик, не ошибка экрана.
//!
//! Исполнитель живёт на ПОТОКЕ РЕНДЕРА (внутри источника UI) и ничего не ждёт: всё — постановка в ограниченные
//! очереди. Желаемая компенсация экспозиции — исключение из «потеряно навсегда»: экран уже показывает новое EV,
//! поэтому при `QueueFull` последнее значение досылается на следующих кадрах, пока не примется (последнее
//! побеждает; [`EffectExecutor::resend_pending_exposure_bias`]). Фокус и блокировка не досылаются: к моменту
//! повтора они устарели бы (точку уже сменили или отпустили). Любой отказ — счётчик по виду ([`EffectCounters`]), не паника и не тишина. Запрос снимка, который
//! сервис не принял, превращается в обратное действие экрану `CaptureFinished(Failed)`: иначе затвор остался бы
//! в «снимаю» навсегда ([`EffectExecutor::execute`] возвращает такие действия вызывающему).

use std::sync::Arc;

use camera_contract::auto_exposure::SignalDelivery;
use camera_contract::control::ExposureBias;
use camera_contract::zoom::{LensIntent, LensIntentChannel, StandbyDemand, ZoomGesture};
use camera_screen::shutter::{CaptureFailureReason, CaptureOutcome, ShotRequest};
use camera_screen::{
    CameraActivityWish, DualCamRenderIntent, Effect, ExposureTrackingHold, FramingIntent, ScreenAction,
    ScreenCameraIntent, VideoRecorderUpdate, WhiteTrackingHold,
};
use look_contract::LookIntent;
use render_loop::viewfinder::{
    DualCamRenderConfig, FramingCrop, FramingDestination, NormalizedScreenRect, ViewfinderCommand, ViewfinderFraming,
};
use shell_contract::clock::MonotonicNanos;
use shell_contract::commands::{CommandOutcome, ShellCommands};
use shell_contract::haptics::{HapticOutcome, HapticPattern, HapticsService};
use shell_contract::still_media::ShutterSoundService;
use shell_contract::text_input::TextPurpose;

use crate::app_settings::SettingsRuntime;
use crate::camera_exposure_hold::ExposureHoldLink;
use crate::camera_manual_exposure_effects::{ManualExposureEffects, PendingManualExposure};
use crate::camera_screen_capture::{CaptureService, SubmitOutcome, SubmitRejection};
use crate::camera_screen_saf_effects::SafEffects;
use crate::camera_screen_video::{self, AbsentVideoPort, ScreenVideoMode, VideoPortContext, VideoScreenPort};
use crate::camera_white_effects::{ManualWhiteEdit, PendingWhite, WhiteEffects};
use crate::camera_white_hold::WhiteHoldLink;
use crate::lan_sharing::ScreenSharingLink;
use crate::look_effects::LookEffects;
use crate::look_service::LookHandle;
use crate::saf_picker_broker::SafPickerBroker;
use crate::scene_recording::SceneCleaner;
use crate::scope_effects::ScopeEffects;
use crate::text_effects::TextEffects;
use crate::text_input_broker::TextInputBroker;
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};

const LOG_TARGET: &str = "fasticamera::camera_screen";

#[path = "camera_screen_effects_sharing.rs"]
mod sharing;

pub use crate::camera_screen_camera_port::{
    AbsentCameraPort, CameraIntentOutcome, CameraIntentPort, HandleCameraPort, invert_sensor_point_through_warp,
};
pub use crate::camera_screen_effects_counters::*;

/// Сервисы, которым адресованы эффекты (собираются композицией один раз на экран).
pub struct EffectTargets {
    pub camera: Box<dyn CameraIntentPort>,
    pub haptics: Arc<dyn HapticsService>,
    pub commands: Arc<dyn ShellCommands>,
    pub render: Arc<dyn RenderControl>,
    pub capture: Arc<dyn CaptureService>,
    /// Звук затвора (`MediaActionSound` на телефоне): эффект играет его в момент снимка.
    pub shutter_sound: Arc<dyn ShutterSoundService>,
    /// Ящик намерений объектива: тот же клон, что у движка камеры (`CameraServices::lens_intents`).
    pub lens: LensIntentChannel,
    /// Библиотека пресетов вида: общая на процесс ручка, а не копия экрана (экран переставляется, пресеты живут).
    /// `None` — в сборке нет хранилища пресетов (ПК-сценарии, тесты): намерения по виду считаются и отбрасываются.
    pub look: Option<LookHandle>,
}

/// Исполнитель эффектов.
pub struct EffectExecutor {
    targets: EffectTargets,
    /// Намерения по виду картинки: библиотека пресетов, команда рендеру, запись файла. Счётчики — свои, в
    /// [`EffectCounters::look`] они подставляются при чтении.
    look: LookEffects,
    /// Намерения по цветовым приборам: команда рендеру и счётчики её доставки.
    scopes: ScopeEffects,
    /// Просьбы «спроси имя»: брокер запросов текста и счётчики исходов.
    text: TextEffects,
    saf: SafEffects,
    counters: EffectCounters,
    /// Время показа текущего кадра UI (часы потока рендера): им фейк-сервис снимка отсчитывает задержку ответа.
    frame_time: MonotonicNanos,
    /// Последнее желаемое EV, которое камера ещё не приняла из-за полной очереди. Новое значение заменяет старое.
    pending_exposure_bias: Option<ExposureBias>,
    /// Ручное белое: отложенные правки и счётчики (см. [`WhiteEffects`]).
    white: WhiteEffects,
    /// Ручная выдержка и ISO: отложенные правки и счётчики (сессия 08e).
    manual_exposure: ManualExposureEffects,
    /// Пауза слежения за белым: желаемое против принятого (см. [`WhiteHoldLink`]).
    white_hold: WhiteHoldLink,
    /// Пауза автоэкспозиции в CALIBRATE: желаемое против принятого (см. [`ExposureHoldLink`]).
    exposure_hold: ExposureHoldLink,
    /// Исполнитель настроек пользователя; `None` — в сборке нет хранилища настроек (тесты, стенды).
    settings: Option<Box<SettingsRuntime>>,
    /// Порт видеозаписи (`AbsentVideoPort`, если видеорекордер не подключён).
    video: Box<dyn VideoScreenPort>,
    video_context: VideoPortContext,
    /// Очистка закрытых RAW-сцен (sim-04); `None` — сцены в этой сборке не снимаются.
    scene_cleaner: Option<SceneCleaner>,
    /// Связь этого экрана с владельцем раздачи сцен по сети (sim-04b); `None` — раздачи в сборке нет.
    scene_sharing: Option<ScreenSharingLink>,
}

/// Конец жизни исполнителя = конец жизни экрана: источник кадров снимают сценарий, рендер или переустановка, и
/// все пути заканчиваются тем, что исполнитель уничтожается на потоке рендера **после** последнего исполненного
/// кадра. Это единственная точка, где гарантированно нет гонки с ещё идущим кадром (команда «снять экран»
/// доезжает до рендера асинхронно): последним в ящик попадёт «тёплый сосед не нужен», и камера не останется
/// греться из-за исчезнувшего колеса (решение 117: спрос живёт, пока колесо или щипок на экране).
impl Drop for EffectExecutor {
    fn drop(&mut self) {
        self.release_standby_demand();
        // Камера не должна остаться на паузе настроек из-за исчезнувшего экрана (сценарий снял экран, рендер его
        // уронил): снимаем её тем же способом, что и спрос соседа.
        if let Some(settings) = &mut self.settings {
            settings.release_pause();
        }
    }
}

impl EffectExecutor {
    pub fn new(targets: EffectTargets) -> Self {
        Self {
            look: LookEffects::new(targets.look.clone()),
            scopes: ScopeEffects::default(),
            text: TextEffects::default(),
            saf: SafEffects::default(),
            targets,
            counters: EffectCounters::default(),
            frame_time: MonotonicNanos::from_nanos(0),
            pending_exposure_bias: None,
            white: WhiteEffects::default(),
            manual_exposure: ManualExposureEffects::default(),
            white_hold: WhiteHoldLink::default(),
            exposure_hold: ExposureHoldLink::default(),
            settings: None,
            video: Box::new(AbsentVideoPort),
            video_context: VideoPortContext::default(),
            scene_cleaner: None,
            scene_sharing: None,
        }
    }

    /// Подключает очистку RAW-сцен для эффекта «Clear Scenes».
    #[must_use]
    pub fn with_scene_cleaner(mut self, cleaner: SceneCleaner) -> Self {
        self.scene_cleaner = Some(cleaner);
        self
    }

    /// Подключает журнал «чёрный ящик» к входам вида картинки: `look_recipe` на изменение и в начале файла (sim-05).
    #[must_use]
    pub fn with_input_journal(mut self, sink: frame_journal::JournalSink) -> Self {
        self.look.attach_input_journal(sink);
        self
    }

    /// Подключает видеопорт (`ProductVideoPort` или тестовый фейк).
    #[must_use]
    pub fn with_video(mut self, video: Box<dyn VideoScreenPort>) -> Self {
        self.video = video;
        self
    }

    /// Обновляет текущие направление камеры и ориентацию экрана для видеопорта.
    pub fn set_video_context(&mut self, facing: camera_contract::ids::LensFacing, orientation_degrees: u16) {
        self.video_context.facing = facing;
        self.video_context.orientation_degrees = orientation_degrees;
    }

    /// Зеркалирование фронтальной камеры в файле `Dual-Cam` (как его видит экран) — для взвода превью.
    pub fn set_video_front_mirror(&mut self, pip: &camera_screen::pip::DualCamPipState) {
        self.video_context.front_mirror = if pip.mirror_front_in_output() {
            settings_contract::FrontMirror::LikePreview
        } else {
            settings_contract::FrontMirror::AsSensor
        };
    }

    /// Кадр превью фото на экране: из него QuickTake берёт окно `16:9` (экран рисует то же окно маской).
    pub fn set_video_photo_source_frame(&mut self, source_frame: video_contract::VideoSourceFrame) {
        self.video_context.photo_source_frame = source_frame;
    }

    /// Режим экрана для политики опроса носителя (опрос только в `VIDEO`).
    pub fn set_video_screen_mode(&mut self, mode: ScreenVideoMode) {
        self.video_context.screen_mode = mode;
    }

    /// Отдаёт службе свежий контекст и забирает её обновления (события по порядку + снимок). `None` — нового нет.
    pub fn poll_video_updates(&mut self) -> Option<VideoRecorderUpdate> {
        if let Some(settings) = &self.settings {
            self.video_context.settings = settings.video_settings();
            self.video_context.photo_format = settings.photo_format();
            self.video_context.raw_scene = settings.raw_scene_switch();
            self.video_context.reference_frames = settings.reference_frames_switch();
        }
        camera_screen_video::poll_video_updates(self.video.as_mut(), &self.video_context, &mut self.counters)
    }

    /// Доступ к подключённому видеопорту (для тестов и диагностики).
    pub fn video_port(&self) -> &dyn VideoScreenPort {
        self.video.as_ref()
    }

    /// Подключает исполнитель настроек: эффекты `Settings` / `RememberShooting` исполняются им, вибро-отклик
    /// подчиняется настройке, а значения настроек доносятся до получателей (см. [`Self::drive_settings`]).
    #[must_use]
    pub fn with_settings(mut self, settings: SettingsRuntime) -> Self {
        self.settings = Some(Box::new(settings));
        self
    }

    /// Каждый кадр: доносит настройки до получателей и ведёт паузу камеры; возвращает действия экрану (факты
    /// настроек, запомненная съёмка). Без исполнителя настроек — пусто.
    pub fn drive_settings(&mut self, wish: CameraActivityWish) -> Vec<ScreenAction> {
        let sharing_is_on = self.scene_sharing_is_on();
        let mut actions = self
            .settings
            .as_mut()
            .map(|settings| {
                settings.set_scene_sharing_on(sharing_is_on);
                settings.drive(wish)
            })
            .unwrap_or_default();
        actions.extend(self.poll_scene_sharing());
        actions
    }

    /// Подключает брокер запросов текста (решение 197): без него просьба экрана «спроси имя» получает
    /// `TextRequestNotSent`. Брокер общий на процесс, как библиотека пресетов; приёмник его ответов ставит сервис экрана.
    #[must_use]
    pub fn with_text_input(mut self, broker: TextInputBroker) -> Self {
        self.text = TextEffects::new(Some(broker));
        self
    }

    #[must_use]
    pub fn with_saf_picker(mut self, broker: SafPickerBroker) -> Self {
        self.saf = SafEffects::new(Some(broker));
        self
    }

    /// Экран только что поставлен на рендер: показ вида приводится к действующему рецепту библиотеки (см.
    /// [`LookEffects::release_clean_view_on_install`]). Зовёт источник UI на ПЕРВОМ кадре, уже на потоке рендера:
    /// команда идёт после установки источника, а не до неё.
    pub fn on_screen_installed(&mut self) {
        self.look.release_clean_view_on_install(self.targets.render.as_ref());
    }

    /// Каждый кадр: если рендеру не удалось доставить вид (см. [`LookEffects::retry_if_render_unsure`]), повторяет.
    /// Когда всё доставлено, ничего не шлёт и почти ничего не стоит.
    pub fn retry_look_render_if_unsure(&mut self) {
        self.look.retry_if_render_unsure(self.targets.render.as_ref());
    }

    /// Начало кадра UI: запоминает время показа и даёт сервису снимка выдать созревшие ответы.
    /// Вызывается ДО разбора входа кадра, чтобы ответ `CaptureFinished` попал в этот же кадр.
    pub fn begin_frame(&mut self, now: MonotonicNanos) {
        self.frame_time = now;
        self.targets.capture.poll_completions(now);
        // Итоги записи файла пресетов: считаем и громко логируем сбои, рендер диск не ждёт.
        self.look.poll_save_outcomes();
    }

    /// Последняя проблема вида (отказ библиотеки, сбой записи) для фактов экрана; `None` — проблем не было.
    pub fn latest_look_problem(&self) -> Option<look_contract::LookProblem> {
        self.look.latest_problem()
    }

    /// Ждёт ли желаемое EV досылки (диагностика и тесты).
    pub fn pending_exposure_bias(&self) -> Option<ExposureBias> {
        self.pending_exposure_bias
    }

    /// Досылает последнее желаемое EV, не принятое из-за полной очереди. Вызывается на каждом кадре ДО новых
    /// эффектов, поэтому более свежее значение из этого же кадра всегда идёт позже и побеждает.
    pub fn resend_pending_exposure_bias(&mut self) {
        let Some(bias) = self.pending_exposure_bias else {
            return;
        };
        let counters = &mut self.counters.camera;
        match self.targets.camera.deliver(ScreenCameraIntent::SetExposureBias(bias)) {
            CameraIntentOutcome::Sent(_) => {
                counters.exposure_resends_accepted += 1;
                self.pending_exposure_bias = None;
            }
            // Очередь всё ещё полна: значение остаётся ждать следующего кадра.
            CameraIntentOutcome::QueueFull => counters.exposure_resends_queue_full += 1,
            // Движка нет и не будет: ждать бессмысленно, но отказ не тихий.
            CameraIntentOutcome::EngineStopped | CameraIntentOutcome::NoEngine => {
                counters.exposure_resends_abandoned += 1;
                self.pending_exposure_bias = None;
                tracing::warn!(target: LOG_TARGET, ?bias, "движка камеры нет: досылка EV отменена");
            }
        }
    }

    /// Отложенные ручные правки белого, которые движок ещё не принял (диагностика и тесты).
    pub fn pending_white(&self) -> PendingWhite {
        self.white.pending()
    }

    /// Досылает ручное белое, не принятое из-за полной очереди. Как и EV, зовётся каждый кадр ДО новых эффектов.
    pub fn resend_pending_white(&mut self) {
        self.white.resend_pending(self.targets.camera.as_ref());
    }

    /// Отложенные правки ручной выдержки/ISO, которые движок ещё не принял.
    pub fn pending_manual_exposure(&self) -> PendingManualExposure {
        self.manual_exposure.pending()
    }

    /// Досылает ручную выдержку и ISO при полной очереди движка (каждый кадр до новых эффектов).
    pub fn resend_pending_manual_exposure(&mut self) {
        self.manual_exposure.resend_pending(self.targets.camera.as_ref());
    }

    /// Каждый кадр: приводит паузу слежения за белым в движке к желанию экрана (см. [`WhiteHoldLink`]). Зовётся
    /// даже когда эффектов нет: уровень сверяется независимо от действий человека.
    pub fn drive_white_tracking_hold(&mut self, desired: WhiteTrackingHold) {
        self.white_hold.drive(desired, self.targets.camera.as_ref());
    }

    /// Что движок принял последним по паузе слежения (диагностика и тесты); `None` — ещё ничего.
    pub fn acknowledged_white_tracking_hold(&self) -> Option<WhiteTrackingHold> {
        self.white_hold.acknowledged()
    }

    /// Каждый кадр: приводит паузу автоэкспозиции в движке к желанию экрана (`ExposureHoldLink`).
    pub fn drive_exposure_tracking_hold(&mut self, desired: ExposureTrackingHold) {
        self.exposure_hold.drive(desired, self.targets.camera.as_ref());
    }

    /// Что движок принял последним по паузе автоэкспозиции; `None` — ещё ничего.
    pub fn acknowledged_exposure_tracking_hold(&self) -> Option<ExposureTrackingHold> {
        self.exposure_hold.acknowledged()
    }

    pub fn counters(&self) -> EffectCounters {
        EffectCounters {
            white: self.white.counters(),
            manual_exposure: self.manual_exposure.counters(),
            white_hold: self.white_hold.counters(),
            exposure_hold: self.exposure_hold.counters(),
            settings: self
                .settings
                .as_ref()
                .map(|settings| settings.counters())
                .unwrap_or_default(),
            look: self.look.counters(),
            scopes: self.scopes.counters(),
            text: self.text.counters(),
            saf: self.saf.counters(),
            ..self.counters
        }
    }

    /// Исполняет эффекты по порядку. Возвращает действия, которые нужно вернуть экрану (отвергнутый снимок).
    pub fn execute(&mut self, effects: Vec<Effect>) -> Vec<ScreenAction> {
        let mut feedback = Vec::new();
        self.saf
            .retry_pending_releases(|| self.settings.as_ref().map(|settings| settings.video_settings().storage));
        for effect in effects {
            match effect {
                Effect::Camera(intent) => feedback.extend(self.deliver_camera_intent(intent)),
                Effect::Haptic(pattern) => self.play_haptic(pattern),
                Effect::OpenSystemGallery => self.open_gallery(),
                Effect::Viewfinder(intent) => self.place_viewfinder(intent),
                Effect::Lens(intent) => self.publish_lens_intent(intent),
                Effect::Look(intent) => self.run_look_intent(intent),
                Effect::Scopes(intent) => self.scopes.run_intent(intent, self.targets.render.as_ref()),
                Effect::Capture(request) => feedback.extend(self.submit_capture(request)),
                Effect::PlayShutterSound => self.play_shutter_sound(),
                Effect::CleanView(view) => self.look.set_clean_view(view, self.targets.render.as_ref()),
                Effect::Settings(change) => {
                    feedback.extend(self.settings.as_mut().and_then(|s| s.apply_change(change)))
                }
                Effect::RememberShooting(memory) => {
                    if let Some(settings) = &mut self.settings {
                        settings.remember_shooting(memory);
                    }
                }
                Effect::RequestSafDirectory {
                    target,
                    initial_tree_uri,
                } => feedback.push(self.saf.request(target, initial_tree_uri)),
                Effect::ReleaseSafGrant { tree_uri } => self.saf.release(tree_uri),
                // Очистка закрытых журналов Flight Recorder (FR19): просьба уходит управляющему потоку журнала,
                // на потоке рендера диск не трогается; открытый журнал служба не удаляет.
                Effect::ClearFlightRecorderJournals => match &mut self.settings {
                    Some(settings) => {
                        settings.clear_flight_recorder_journals();
                    }
                    None => {
                        tracing::warn!(
                            "очистка журналов Flight Recorder запрошена, но настроек (и журнала) в этом окружении нет"
                        )
                    }
                },
                // Очистка закрытых RAW-сцен: удаление гигабайтов идёт на своём потоке, не на потоке рендера;
                // идущую сейчас сцену и оборванные очистка не трогает (решение P9).
                Effect::ClearRawScenes => match &self.scene_cleaner {
                    Some(cleaner) => cleaner.clear_in_background(),
                    None => tracing::warn!("очистка RAW-сцен запрошена, но сцены в этой сборке не снимаются"),
                },
                // Раздача сцен по сети: просьба владельцу (он запускает и останавливает сервер на своём потоке).
                Effect::SetSceneSharing(requested) => feedback.extend(self.request_scene_sharing(requested)),
                Effect::UpdateDualCamRender(intent) => self.deliver_dual_cam_render(intent),
                Effect::Video(intent) => {
                    if let Some(settings) = &self.settings {
                        self.video_context.settings = settings.video_settings();
                        self.video_context.photo_format = settings.photo_format();
                        self.video_context.raw_scene = settings.raw_scene_switch();
                        self.video_context.reference_frames = settings.reference_frames_switch();
                    }
                    // Номер команды (или отказ постановки) — экрану тем же проходом; исход придёт событием.
                    feedback.push(camera_screen_video::submit_video_intent(
                        self.video.as_mut(),
                        intent,
                        &self.video_context,
                        &mut self.counters,
                    ));
                }
                Effect::RequestText { purpose, initial_text } => {
                    feedback.push(self.request_text(purpose, initial_text));
                }
            }
        }
        feedback
    }

    /// Просьба экрана «спроси имя»: исход возвращается экрану обратным действием (номер диалога или «не отправлено»).
    fn request_text(&mut self, purpose: TextPurpose, initial_text: String) -> ScreenAction {
        self.text.request(purpose, initial_text)
    }

    /// Белые намерения идут в [`WhiteEffects`] (у них своя досылка); остальные — по общему пути. Возвращает
    /// обратное действие экрану, если намерение не дошло и человеку надо это показать.
    fn deliver_camera_intent(&mut self, intent: ScreenCameraIntent) -> Option<ScreenAction> {
        let camera = self.targets.camera.as_ref();
        match intent {
            ScreenCameraIntent::SetWhite(setting) => {
                self.white.run_manual_edit(camera, ManualWhiteEdit::Whole(setting));
                None
            }
            ScreenCameraIntent::AdjustWhite(adjustment) => {
                self.white.run_manual_edit(camera, ManualWhiteEdit::Axis(adjustment));
                None
            }
            ScreenCameraIntent::TakeWhite(source) => self.white.run_take(camera, source),
            ScreenCameraIntent::FollowWhite(source) => self.white.run_follow(camera, source),
            // Экран эту команду эффектом не шлёт (она — уровень, `drive_white_tracking_hold`), но если пришла, идёт по
            // тому же пути «желаемое против принятого», а не теряется.
            ScreenCameraIntent::HoldWhiteTracking(hold) => {
                self.white_hold.drive(hold, camera);
                None
            }
            ScreenCameraIntent::HoldExposureTracking(hold) => {
                self.exposure_hold.drive(hold, camera);
                None
            }
            ScreenCameraIntent::AdjustExposure(adjustment) => {
                self.manual_exposure.run_adjustment(camera, adjustment);
                None
            }
            ScreenCameraIntent::FocusAndExposeAt(_)
            | ScreenCameraIntent::LockFocusAndExposureAt(_)
            | ScreenCameraIntent::ResetPointOfInterest
            | ScreenCameraIntent::SetExposureBias(_) => {
                self.deliver_point_or_exposure_intent(intent);
                None
            }
        }
    }

    fn deliver_point_or_exposure_intent(&mut self, intent: ScreenCameraIntent) {
        let counters = &mut self.counters.camera;
        // Только EV досылается: остальные намерения при отказе устаревают (см. доку модуля).
        let exposure_bias = match intent {
            ScreenCameraIntent::SetExposureBias(bias) => Some(bias),
            ScreenCameraIntent::FocusAndExposeAt(_)
            | ScreenCameraIntent::LockFocusAndExposureAt(_)
            | ScreenCameraIntent::ResetPointOfInterest
            // Белые намерения сюда не доходят: их исполняет `WhiteEffects` (см. `deliver_camera_intent`).
            | ScreenCameraIntent::SetWhite(_)
            | ScreenCameraIntent::AdjustWhite(_)
            | ScreenCameraIntent::TakeWhite(_)
            | ScreenCameraIntent::FollowWhite(_)
            // Паузу слежения ведёт `WhiteHoldLink` / `ExposureHoldLink` по уровню, ручную выдержку — `ManualExposureEffects`.
            | ScreenCameraIntent::HoldWhiteTracking(_)
            | ScreenCameraIntent::HoldExposureTracking(_)
            | ScreenCameraIntent::AdjustExposure(_) => None,
        };
        match self.targets.camera.deliver(intent) {
            CameraIntentOutcome::Sent(_) => {
                counters.sent += 1;
                // Свежее значение принято: ждавшее старое устарело.
                if exposure_bias.is_some() {
                    self.pending_exposure_bias = None;
                }
            }
            CameraIntentOutcome::QueueFull => {
                counters.queue_full += 1;
                if let Some(bias) = exposure_bias {
                    self.pending_exposure_bias = Some(bias);
                    tracing::warn!(target: LOG_TARGET, ?intent, "очередь движка полна: EV будет досылаться");
                } else {
                    tracing::warn!(target: LOG_TARGET, ?intent, "очередь движка полна: намерение экрана потеряно");
                }
            }
            CameraIntentOutcome::EngineStopped => {
                counters.engine_stopped += 1;
                if exposure_bias.is_some() {
                    self.pending_exposure_bias = None;
                }
                tracing::warn!(target: LOG_TARGET, ?intent, "движок камеры остановлен: намерение экрана потеряно");
            }
            CameraIntentOutcome::NoEngine => {
                counters.no_engine += 1;
                if exposure_bias.is_some() {
                    self.pending_exposure_bias = None;
                }
            }
        }
    }

    /// Намерение по виду: библиотека применяет, рендеру уходит новый вид, файл просится на запись.
    fn run_look_intent(&mut self, intent: LookIntent) {
        self.look.run_intent(intent, self.targets.render.as_ref());
    }

    fn play_haptic(&mut self, pattern: HapticPattern) {
        // Настройка «Вибро-отклик: выкл» глушит весь отклик экрана (считается в счётчиках настроек).
        if self
            .settings
            .as_mut()
            .is_some_and(|settings| !settings.haptics_allowed())
        {
            return;
        }
        let counters = &mut self.counters.haptics;
        match self.targets.haptics.play(pattern) {
            HapticOutcome::Queued(_) => {
                counters.queued += 1;
                counters.recent_queued.push(self.frame_time);
            }
            HapticOutcome::Unsupported => counters.unsupported += 1,
            HapticOutcome::SuppressedByRecording => {}
            HapticOutcome::NotAttached => counters.not_attached += 1,
            HapticOutcome::Backpressure => counters.backpressure += 1,
        }
    }

    fn open_gallery(&mut self) {
        let counters = &mut self.counters.gallery;
        match self.targets.commands.open_system_gallery() {
            CommandOutcome::Queued => counters.queued += 1,
            CommandOutcome::NotAttached => counters.not_attached += 1,
            CommandOutcome::Backpressure => counters.backpressure += 1,
        }
    }

    /// Намерение объектива — в ящик «последнее побеждает» (не в очередь команд движка, не может быть `QueueFull`).
    fn publish_lens_intent(&mut self, intent: LensIntent) {
        let counters = &mut self.counters.lens;
        let (_generation, delivery) = self.targets.lens.publish(intent);
        counters.published += 1;
        match delivery {
            SignalDelivery::Delivered => counters.wakes_delivered += 1,
            SignalDelivery::NotBoundYet => counters.wakes_before_engine_bound += 1,
        }
    }

    /// Снять спрос на тёплого соседа от этого экрана: если в ящике лежит `KeepNeighbourWarm`, кладёт то же
    /// намерение (направление, коэффициент, жест) с `NotNeeded`. Ничего не делает, если ящик пуст или спроса нет:
    /// чужое намерение (сценарий) без спроса не трогаем и пустых толчков движку не шлём.
    /// Возвращает `true`, если «не нужно» опубликовано.
    pub fn release_standby_demand(&mut self) -> bool {
        let Some((_generation, latest)) = self.targets.lens.latest() else {
            return false;
        };
        if latest.standby != StandbyDemand::KeepNeighbourWarm {
            return false;
        }
        // Жест — всегда `Continuous`, а не повтор последнего: повтор `Discrete` имеет побочный эффект
        // (снимает блокировку объектива после отказа), а здесь мы только снимаем спрос (ревью 13b, замечание 6).
        let release = LensIntent {
            gesture: ZoomGesture::Continuous,
            ..latest
        };
        self.publish_lens_intent(release.with_standby(StandbyDemand::NotNeeded));
        true
    }

    fn deliver_dual_cam_render(&mut self, intent: DualCamRenderIntent) {
        let config = DualCamRenderConfig {
            enabled: intent.enabled,
            pip: intent.pip,
            mirror_front_in_output: intent.mirror_front_in_output,
        };
        let counters = &mut self.counters.dual_cam;
        match self
            .targets
            .render
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetDualCam(config)))
        {
            ControlDelivery::Delivered => counters.delivered += 1,
            ControlDelivery::RenderGone => counters.render_gone += 1,
            ControlDelivery::RenderUnavailable { .. } => counters.render_unavailable += 1,
        }
    }

    fn place_viewfinder(&mut self, intent: FramingIntent) {
        let counters = &mut self.counters.framing;
        let framing = match framing_of(&intent) {
            Ok(framing) => framing,
            Err(error) => {
                counters.invalid_rect += 1;
                tracing::error!(target: LOG_TARGET, %error, destination = ?intent.destination, "место видоискателя от экрана неверно: команда не отправлена");
                return;
            }
        };
        // Напрямую через `adjust`, а не через `*_for_scenario`: место кадра — настройка продукта, а не сценария,
        // конец сценария её не откатывает (решение 93: место живёт в бэкенде рендера).
        let delivery = self
            .targets
            .render
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetFraming(framing)));
        match delivery {
            ControlDelivery::Delivered => counters.delivered += 1,
            ControlDelivery::RenderGone => counters.render_gone += 1,
            ControlDelivery::RenderUnavailable { .. } => counters.render_unavailable += 1,
        }
    }

    /// Звук затвора. Платформа может отказать — это счётчик, а не ошибка экрана: снимок от звука не зависит.
    fn play_shutter_sound(&mut self) {
        let counters = &mut self.counters.shutter_sound;
        match self.targets.shutter_sound.play_shutter_sound() {
            CommandOutcome::Queued => counters.queued += 1,
            CommandOutcome::NotAttached => counters.not_attached += 1,
            CommandOutcome::Backpressure => counters.backpressure += 1,
        }
    }

    /// Запрос снимка (целиком, с моментом нажатия); отвергнутый — действие `CaptureFinished(Failed)` обратно экрану.
    fn submit_capture(&mut self, request: ShotRequest) -> Option<ScreenAction> {
        let counters = &mut self.counters.capture;
        let request_id = request.request;
        // Вид — значения на момент нажатия, а не ссылка на пресет (инвариант 3): намерения вида, обработанные раньше
        // в этом же кадре, уже учтены, а поздние запрос не меняют.
        let look = self.look.recipe_for_still(self.targets.render.as_ref());
        let rejection = match self.targets.capture.submit(request, look, self.frame_time) {
            SubmitOutcome::Accepted => {
                counters.accepted += 1;
                return None;
            }
            SubmitOutcome::Rejected(rejection) => rejection,
        };
        let reason = match rejection {
            SubmitRejection::Busy => {
                counters.rejected_busy += 1;
                CaptureFailureReason::Processing
            }
            SubmitRejection::ServiceUnavailable => {
                counters.rejected_unavailable += 1;
                CaptureFailureReason::Camera
            }
        };
        tracing::warn!(target: LOG_TARGET, ?rejection, "сервис снимка отверг запрос: экрану возвращён провал");
        Some(ScreenAction::CaptureFinished {
            request: request_id,
            outcome: CaptureOutcome::Failed(reason),
        })
    }
}

/// Намерение экрана → команда рендеру. У экрана свой тип прямоугольника, у рендера — проверяемый: перевод с ошибкой.
///
/// Кадрирование — `FramingCrop::Zoom`: рендер считает его по камере КАЖДОГО кадра одной формулой с экраном.
fn framing_of(intent: &FramingIntent) -> Result<ViewfinderFraming, render_loop::viewfinder::ScreenRectError> {
    let rect = intent.destination;
    Ok(ViewfinderFraming {
        crop: FramingCrop::Zoom(intent.zoom.clone()),
        destination: FramingDestination::ScreenRect(NormalizedScreenRect::new(
            rect.left,
            rect.top,
            rect.width,
            rect.height,
        )?),
    })
}

#[cfg(test)]
#[path = "camera_screen_effects_tests.rs"]
mod tests;
