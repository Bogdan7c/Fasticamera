//! Исполнитель настроек в жизни экрана: донести значения до получателей, принять изменения от экрана, вести паузу
//! камеры (решения 346–357).
//!
//! # Роли
//! * владелец значений — [`SettingsStore`] (`app-config`); здесь он только читается (`snapshot`) и меняется
//!   (`apply`, `remember_shooting`) — оба вызова короткие и не ждут диск, поэтому годятся для потока рендера;
//! * получатели значений: движок (защита от мерцания, правило и скорость белого, пауза потока), рендер
//!   (коррекция виньетирования видоискателя), план снимка ([`StillPlanSettingsSource`]), экран (факты);
//! * на КАЖДОГО получателя — своя запись «что он принял» ([`AcknowledgedLevel`]): отказ одного не теряет значение
//!   другого. Запись живёт столько же, сколько экран: новый экран начинает с «неизвестно» и на первом кадре заново
//!   сообщает всем получателям текущее (повтор идемпотентен и лечит всё, что вернул конец сценария).
//!
//! # Что НЕ применяется на ходу
//! «Экспонометрия» и «пресет при запуске» действуют со следующего запуска (`ApplyMoment::NextLaunch`): они читаются
//! только при сборке приложения. Формат снимка (HEIF/JPEG) идёт не сюда, а экраном: тот кладёт его в запрос снимка
//! по снимку настроек.
//!
//! # Снимок меняется без роста поколения
//! `drain_persistence_outcomes` может заменить снимок (предупреждение `SaveFailed`), не двигая поколения, поэтому
//! смену снимка узнаём по `Arc::ptr_eq`, а не по номеру поколения.

use std::sync::Arc;

use camera_core::StreamingPause;
use camera_screen::{CameraActivityWish, DebugBadgeVisibility, ScreenAction};
use render_loop::viewfinder::{VideoProbeCommand, ViewfinderCommand};
use settings_contract::{
    AppSettings, DebugSettings, Haptics, PausePreviewSwitch, RawSceneSwitch, SettingChange, SettingsSnapshot,
    ShootingMemory,
};

use app_config::{ChangeOutcome, FlushOutcome, PersistenceOutcome, RememberOutcome, SettingsStore};
use shell_contract::turns;

use super::counters::SettingsCounters;
use super::delivery::{AcknowledgedLevel, Delivery};
use super::engine_port::EngineSettingsPort;
use super::motion_cap::motion_shutter_cap_of;
use super::translate::{
    denoise_alignment_of, denoise_mode_of, denoise_policy_of, denoise_strength_of, flicker_setting_of, follow_speed_of,
    lens_shading_control_for, low_light_priority_of, photo_auto_max_shutter_of, resume_rule_of, statistics_period_of,
    still_plan_settings_of, video_auto_low_light_fps_of, video_view_assist_of,
};
use crate::flight_recorder::{FlightRecorderLink, PostOutcome};
use crate::input_journal::SettingsInputFeed;
use crate::scene_platform::{RawSceneStreamPort, ReconcileOutcome};
use crate::still_plan_settings::StillPlanSettingsSource;
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};
use camera_contract::control::ExposureTime;
use camera_contract::three_a::{FlickerProtectionSetting, LowLightPriority, MotionShutterCap, VideoAutoLowLightFps};
use camera_core::white::{WhiteFollowSpeed as EngineFollowSpeed, WhiteResumeRule};
use render_loop::config::ViewfinderDenoisePolicy;
use settings_contract::{
    DenoiseModeSetting, DenoiseStrengthSetting, ImageAlignmentSetting, LensShadingSetting, MeteringPeriod,
};
use video_contract::ViewAssistMode;

const LOG_TARGET: &str = "fasticamera::settings";

/// Процессные части настроек, которые composition root отдаёт сервису экрана (по экрану строится свой исполнитель).
#[derive(Clone)]
pub struct SettingsWiring {
    /// Владелец значений.
    pub store: SettingsStore,
    /// Ячейка плана снимка: ТА ЖЕ, что читает сервис снимка на каждом нажатии.
    pub still_plan: StillPlanSettingsSource,
    /// Журнал «чёрный ящик»: тумблер настроек доносится до него через управляющий поток (не на потоке рендера).
    pub flight_recorder: FlightRecorderLink,
    /// Потоки кадров сцены: тумблер «RAW Scene» доносится до них здесь (флаг чтения процессором, очередь рекордера,
    /// перезапуск потока при закрытии настроек). `None` — сборка без службы сцены: тумблер ничего не меняет.
    pub scene_stream: Option<Arc<dyn RawSceneStreamPort>>,
}

impl SettingsWiring {
    /// Приложение уходит в фон: процесс могут убить раньше паузы между записями, поэтому принятые, но ещё не
    /// записанные настройки пишутся сразу. Диск не ждём (запись на потоке хранилища).
    pub fn write_pending_now(&self) {
        self.store.write_pending_now();
    }

    /// Исполнитель настроек для нового экрана.
    pub fn runtime_for_screen(
        &self,
        engine: Box<dyn EngineSettingsPort>,
        render: Arc<dyn RenderControl>,
    ) -> SettingsRuntime {
        SettingsRuntime {
            store: self.store.clone(),
            still_plan: self.still_plan.clone(),
            flight_recorder: self.flight_recorder.clone(),
            scene_stream: self.scene_stream.clone(),
            engine,
            render,
            seen_snapshot: None,
            restore_sent: false,
            flicker: AcknowledgedLevel::new("защита от мерцания"),
            low_light_priority: AcknowledgedLevel::new("приоритет в темноте"),
            low_light_max_shutter: AcknowledgedLevel::new("потолок авто-выдержки фото"),
            white_rule: AcknowledgedLevel::new("правило возврата белого"),
            white_speed: AcknowledgedLevel::new("скорость слежения за белым"),
            lens_shading: AcknowledgedLevel::new("коррекция виньетирования"),
            metering_period: AcknowledgedLevel::new("частота замера автоматики"),
            denoise_mode: AcknowledgedLevel::new("режим шумодава видоискателя"),
            denoise_policy: AcknowledgedLevel::new("политика шумодава видоискателя"),
            denoise_strength: AcknowledgedLevel::new("сила шумодава видоискателя"),
            denoise_alignment: AcknowledgedLevel::new("совмещение шумодава по картинке"),
            pause: AcknowledgedLevel::new("пауза потока камеры"),
            video_auto_low_light_fps: AcknowledgedLevel::new("авто-FPS видео в темноте"),
            video_motion_shutter_cap: AcknowledgedLevel::new("потолок выдержки видео ради резкости"),
            video_view_assist: AcknowledgedLevel::new("LOG View Assist видоискателя"),
            debug_settings: AcknowledgedLevel::new("настройки журнала Flight Recorder (тумблер, слои, сетка)"),
            raw_scene: AcknowledgedLevel::new("тумблер RAW Scene (потоки кадров сцены)"),
            debug_badge: AcknowledgedLevel::new("значок Debug на экране камеры"),
            pause_preview_fact: AcknowledgedLevel::new("действующий тумблер Pause Preview на экране камеры"),
            scene_sharing_on: false,
            stream_reconcile_pending: false,
            counters: SettingsCounters::default(),
            journal_inputs: SettingsInputFeed::new(self.flight_recorder.sink().clone()),
        }
    }
}

/// Перевод желания экрана в уровень паузы движка. Обе причины паузы для движка одинаковы: тёплая пауза (сессия
/// открыта, повторяющийся запрос остановлен). Явный `match` без `_`: новая причина без решения не соберётся.
fn streaming_pause_of(wish: CameraActivityWish) -> StreamingPause {
    match wish {
        CameraActivityWish::Live => StreamingPause::Running,
        CameraActivityWish::PausedForSettings | CameraActivityWish::PausedForSharing => StreamingPause::Paused,
    }
}

/// Исполнитель настроек одного экрана.
pub struct SettingsRuntime {
    store: SettingsStore,
    still_plan: StillPlanSettingsSource,
    flight_recorder: FlightRecorderLink,
    scene_stream: Option<Arc<dyn RawSceneStreamPort>>,
    engine: Box<dyn EngineSettingsPort>,
    render: Arc<dyn RenderControl>,
    /// Снимок, о котором экран уже знает; `None` — экрану ещё ничего не отправляли.
    seen_snapshot: Option<Arc<SettingsSnapshot>>,
    /// Запомненная съёмка этому экрану уже отправлена (один раз за экран).
    restore_sent: bool,
    /// Потоки кадров надо сверить с тумблером «RAW Scene» (перезапуск, если собраны иначе): взводится, когда
    /// настройки закрылись, и снимается, когда сверка дошла до движка (или ничего не расходилось).
    stream_reconcile_pending: bool,
    flicker: AcknowledgedLevel<FlickerProtectionSetting>,
    low_light_priority: AcknowledgedLevel<LowLightPriority>,
    low_light_max_shutter: AcknowledgedLevel<ExposureTime>,
    white_rule: AcknowledgedLevel<WhiteResumeRule>,
    white_speed: AcknowledgedLevel<EngineFollowSpeed>,
    lens_shading: AcknowledgedLevel<LensShadingSetting>,
    /// Частота замера автоматики: действующая (закрепление запуска сильнее настройки), см. `LaunchPins`.
    metering_period: AcknowledgedLevel<MeteringPeriod>,
    denoise_mode: AcknowledgedLevel<DenoiseModeSetting>,
    denoise_policy: AcknowledgedLevel<ViewfinderDenoisePolicy>,
    denoise_strength: AcknowledgedLevel<DenoiseStrengthSetting>,
    denoise_alignment: AcknowledgedLevel<ImageAlignmentSetting>,
    pause: AcknowledgedLevel<StreamingPause>,
    video_auto_low_light_fps: AcknowledgedLevel<VideoAutoLowLightFps>,
    video_motion_shutter_cap: AcknowledgedLevel<MotionShutterCap>,
    video_view_assist: AcknowledgedLevel<ViewAssistMode>,
    debug_settings: AcknowledgedLevel<DebugSettings>,
    raw_scene: AcknowledgedLevel<RawSceneSwitch>,
    /// Значок «Debug», как его видит экран: по ДЕЙСТВУЮЩЕЙ группе (закреп запуска поверх выбора человека).
    debug_badge: AcknowledgedLevel<DebugBadgeVisibility>,
    /// Тумблер «Pause Preview», как его видит экран: по ДЕЙСТВУЮЩЕЙ группе (закреп запуска `pause_preview` поверх
    /// выбора человека, FR106). Решение о самой паузе принимает экран (`camera_activity_wish`), а не исполнитель.
    pause_preview_fact: AcknowledgedLevel<PausePreviewSwitch>,
    /// Включена ли раздача сцен по сети (намерение человека): отладочная возможность, значок «Debug» её тоже показывает.
    scene_sharing_on: bool,
    counters: SettingsCounters,
    /// Записи-входы настроек в журнал (`settings_state` в начале файла, `settings_change` на изменение; E135, E136).
    journal_inputs: SettingsInputFeed,
}

impl SettingsRuntime {
    /// Счётчики (доставка получателям — из записей получателей).
    pub fn counters(&self) -> SettingsCounters {
        SettingsCounters {
            flicker: self.flicker.counters(),
            low_light_priority: self.low_light_priority.counters(),
            low_light_max_shutter: self.low_light_max_shutter.counters(),
            white_rule: self.white_rule.counters(),
            white_speed: self.white_speed.counters(),
            lens_shading: self.lens_shading.counters(),
            metering_period: self.metering_period.counters(),
            denoise_mode: self.denoise_mode.counters(),
            denoise_policy: self.denoise_policy.counters(),
            denoise_strength: self.denoise_strength.counters(),
            denoise_alignment: self.denoise_alignment.counters(),
            pause: self.pause.counters(),
            video_auto_low_light_fps: self.video_auto_low_light_fps.counters(),
            video_motion_shutter_cap: self.video_motion_shutter_cap.counters(),
            video_view_assist: self.video_view_assist.counters(),
            ..self.counters
        }
    }

    /// Что движок принял по паузе потока (диагностика и тесты); `None` — ещё ничего.
    pub fn acknowledged_pause(&self) -> Option<StreamingPause> {
        self.pause.acknowledged()
    }

    /// Действующие пользовательские настройки видеорежима (из текущего снимка `SettingsStore`).
    pub fn video_settings(&self) -> settings_contract::VideoSettings {
        self.store.snapshot().settings.video.clone()
    }

    /// Положение тумблера «Reference Frames»: закрепа запуска у него нет, это выбор человека.
    pub fn reference_frames_switch(&self) -> settings_contract::ReferenceFramesSwitch {
        self.store.snapshot().settings.debug.reference_frames
    }

    /// Тумблер «RAW Scene» (Настройки → Debug): включён — запись в режиме ВИДЕО снимает сцену.
    ///
    /// Возвращает ДЕЙСТВУЮЩЕЕ значение: закреп запуска (`--raw-scene` приёмки) сильнее выбора человека, как у
    /// частоты замера; снимок и `settings.json` закреп не содержат.
    pub fn raw_scene_switch(&self) -> settings_contract::RawSceneSwitch {
        self.store
            .launch_pins()
            .raw_scene_over(self.store.snapshot().settings.debug.raw_scene)
    }

    /// Формат фото по настройкам пользователя (`HEIF` / `JPEG`).
    pub fn photo_format(&self) -> settings_contract::PhotoFormat {
        self.store.snapshot().settings.photo.format
    }

    /// Каждый кадр UI: доносит текущие значения до получателей и возвращает действия экрану.
    ///
    /// Порядок действий экрану: сначала факты (снимок настроек), затем один раз запомненная фотосъёмка — экран
    /// применяет её уже с настройками «Сохранять …» в руках. Видео-память экрану не шлётся: живые видео-значения
    /// уже восстановлены владельцем при открытии хранилища и лежат в снимке (`AppSettings::video`).
    /// Вызывается и в начале кадра, и после исполнения эффектов: принятое изменение доходит до получателей
    /// без лишнего кадра.
    pub fn drive(&mut self, wish: CameraActivityWish) -> Vec<ScreenAction> {
        self.note_persistence_outcomes();
        let snapshot = self.store.snapshot();
        // Снимок мог смениться мимо `apply_change` (раздача сцен, тумблер сцены экрана): журнал узнаёт и об этом.
        self.journal_inputs.observe(&snapshot, &self.store.launch_pins());
        let mut actions = Vec::new();
        if self.screen_is_behind(&snapshot) {
            // Смена снимка — единственный повод заменить значения плана снимка: уже снятый кадр они не меняют
            // (план взял их при нажатии), а следующее нажатие возьмёт новые.
            self.still_plan.replace(still_plan_settings_of(&snapshot.settings));
            self.counters.still_plan_replacements += 1;
            self.seen_snapshot = Some(Arc::clone(&snapshot));
            self.counters.facts_sent += 1;
            actions.push(ScreenAction::SettingsFactsChanged(Arc::clone(&snapshot)));
        }
        if !self.restore_sent {
            self.restore_sent = true;
            self.counters.shooting_restores_sent += 1;
            actions.push(ScreenAction::ShootingRestored(self.store.restored_shooting()));
        }
        self.drive_debug_badge(&snapshot.settings.debug, &mut actions);
        self.drive_pause_preview_fact(&snapshot.settings.debug, &mut actions);
        self.drive_receivers(&snapshot.settings);
        let paused_before = self.pause.acknowledged() == Some(StreamingPause::Paused);
        self.pause
            .drive(streaming_pause_of(wish), |pause| self.engine.set_streaming_pause(pause));
        self.reconcile_scene_stream_after_settings(wish, paused_before);
        actions
    }

    /// Включена ли раздача сцен по сети: значок «Debug» на экране камеры виден, пока она включена (решает приложение).
    /// Зовётся каждый кадр перед [`Self::drive`]; значение запоминается и доходит до экрана тем же путём, что значок.
    pub fn set_scene_sharing_on(&mut self, is_on: bool) {
        self.scene_sharing_on = is_on;
    }

    /// Действующая группа «Debug»: закреп запуска поверх выбора человека. Одна точка для всех, кто должен видеть
    /// действующие тумблеры (журнал, значок на экране).
    fn effective_debug(&self, chosen: DebugSettings) -> DebugSettings {
        self.store.launch_pins().debug_over(chosen)
    }

    /// Сообщает экрану, нужен ли значок «Debug». Решает приложение, а не снимок: закреп `--raw-scene on` показывает
    /// значок, которого выбор человека не просит, а `off` скрывает значок при выбранном «вкл». Новый экран
    /// получает значение на первом кадре (запись о принятом у каждого экрана своя).
    fn drive_debug_badge(&mut self, chosen: &DebugSettings, actions: &mut Vec<ScreenAction>) {
        let wanted = if self.scene_sharing_on {
            // Раздача сцен включена: значок виден, даже когда журнал и запись сцен выключены.
            DebugBadgeVisibility::Shown
        } else {
            DebugBadgeVisibility::of_effective(self.effective_debug(*chosen))
        };
        self.debug_badge.drive(wanted, |visibility| {
            actions.push(ScreenAction::DebugBadgeFactChanged(visibility));
            Delivery::Accepted
        });
    }

    /// Сообщает экрану ДЕЙСТВУЮЩЕЕ положение тумблера «Pause Preview»: закреп запуска (`--pause-preview`) сильнее выбора
    /// человека, а в снимке закрепа нет. Новый экран получает значение на первом кадре (запись о принятом у каждого
    /// экрана своя), так что экран, поставленный заново при живой раздаче, снова просит паузу сам.
    fn drive_pause_preview_fact(&mut self, chosen: &DebugSettings, actions: &mut Vec<ScreenAction>) {
        let effective = self.effective_debug(*chosen).pause_preview;
        self.pause_preview_fact.drive(effective, |switch| {
            actions.push(ScreenAction::PausePreviewFactChanged(switch));
            Delivery::Accepted
        });
    }

    /// Настройки закрылись (пауза камеры снята): потоки кадров собираются под тумблер «RAW Scene». Перезапуск
    /// ставится в очередь движка ПОСЛЕ команды снять паузу, а во время самой паузы поток не трогается: человек ещё в
    /// настройках и может передумать. Расхождение, которое не удалось исправить сейчас (очередь полна), повторится на
    /// следующем кадре.
    fn reconcile_scene_stream_after_settings(&mut self, wish: CameraActivityWish, paused_before: bool) {
        let Some(port) = &self.scene_stream else {
            return;
        };
        if wish == CameraActivityWish::Live && paused_before {
            self.stream_reconcile_pending = true;
        }
        if !self.stream_reconcile_pending || wish != CameraActivityWish::Live {
            return;
        }
        match port.reconcile() {
            ReconcileOutcome::AlreadyMatches | ReconcileOutcome::RestartRequested => {
                self.stream_reconcile_pending = false;
            }
            // Движок не принял: оставляем взведённым, следующий кадр повторит (причина уже в логе порта).
            ReconcileOutcome::RestartNotPossible(_) => {}
        }
    }

    /// Экран ещё не видел именно этот снимок.
    fn screen_is_behind(&self, snapshot: &Arc<SettingsSnapshot>) -> bool {
        self.seen_snapshot
            .as_ref()
            .is_none_or(|seen| !Arc::ptr_eq(seen, snapshot))
    }

    /// Значения настроек → получатели (движок, рендер), каждому своё.
    fn drive_receivers(&mut self, settings: &AppSettings) {
        let engine = self.engine.as_ref();
        self.flicker
            .drive(flicker_setting_of(settings.exposure.flicker), |setting| {
                engine.set_flicker_protection(setting)
            });
        self.low_light_priority.drive(
            low_light_priority_of(
                settings.exposure.low_light_priority,
                settings.exposure.low_light_iso_threshold,
            ),
            |priority| engine.set_low_light_priority(priority),
        );
        self.low_light_max_shutter.drive(
            photo_auto_max_shutter_of(settings.exposure.low_light_max_shutter),
            |max_shutter| engine.set_photo_auto_max_shutter(max_shutter),
        );
        self.white_rule.drive(resume_rule_of(settings.white.on_return), |rule| {
            engine.set_white_resume_rule(rule)
        });
        self.white_speed
            .drive(follow_speed_of(settings.white.follow_speed), |speed| {
                engine.set_white_follow_speed(speed)
            });
        let render = self.render.as_ref();
        self.lens_shading.drive(settings.advanced.lens_shading, |setting| {
            deliver_lens_shading(render, setting)
        });
        // Частота замера: закреплённое запуском значение (флаг приёмки) сильнее выбора человека, иначе первый же кадр
        // экрана затёр бы флаг умолчанием настроек (`settings_memory none`).
        let metering_period = self
            .store
            .launch_pins()
            .metering_period_over(settings.advanced.metering_period);
        self.metering_period
            .drive(metering_period, |period| deliver_metering_period(render, period));
        self.denoise_mode
            .drive(settings.denoise.preview_mode, |mode| deliver_denoise_mode(render, mode));
        self.denoise_policy
            .drive(denoise_policy_of(settings.denoise), |policy| {
                deliver_denoise_policy(render, policy)
            });
        self.denoise_strength.drive(settings.denoise.strength, |strength| {
            deliver_denoise_strength(render, strength)
        });
        self.denoise_alignment
            .drive(settings.denoise.image_alignment, |alignment| {
                deliver_denoise_alignment(render, alignment)
            });
        self.video_auto_low_light_fps.drive(
            // Нижняя граница — от ДЕЙСТВУЮЩЕГО (живого) FPS: быстрый выбор на экране меняет и её.
            video_auto_low_light_fps_of(settings.video.auto_low_light_fps, settings.video.fps),
            |mode| engine.set_video_auto_low_light_fps(mode),
        );
        self.video_motion_shutter_cap.drive(
            // Режим стабилизации — ДЕЙСТВУЮЩИЙ (живой быстрый выбор на экране), включён ли потолок — настройка.
            motion_shutter_cap_of(settings.video.motion_shutter_cap, settings.video.stabilization.mode),
            |cap| engine.set_video_motion_shutter_cap(cap),
        );
        self.video_view_assist.drive(settings.video.view_assist, |mode| {
            deliver_video_view_assist(render, mode)
        });
        // Потоки кадров сцены: желание (флаг чтения и очередь рекордера) ставится сразу, а пересборка идущего потока —
        // позже, при закрытии настроек. Действующее значение: закреп запуска сильнее выбора человека.
        if let Some(port) = &self.scene_stream {
            let scene_switch = self.store.launch_pins().raw_scene_over(settings.debug.raw_scene);
            self.raw_scene.drive(scene_switch, |switch| {
                port.set_wanted(switch);
                Delivery::Accepted
            });
        }
        // Журнал: просьба уходит в почтовый ящик управляющего потока, службу на потоке рендера не зовём. Группа идёт
        // с ДЕЙСТВУЮЩИМ тумблером сцены (закреп запуска поверх выбора): журнал сцены решает по нему (FR43).
        let journal = &self.flight_recorder;
        let effective_debug = self.effective_debug(settings.debug);
        self.debug_settings
            .drive(effective_debug, |debug| deliver_debug_settings(journal, debug));
    }

    /// Исходы записей `settings.json`: неудачные считаем (предупреждение `SaveFailed` уже лежит в снимке).
    fn note_persistence_outcomes(&mut self) {
        // Пошаговый режим: исход записи виден на том шаге, где изменение принято, а не когда управится диск.
        if turns::driven_by_steps() && self.store.flush() == FlushOutcome::TimedOut {
            tracing::error!(target: LOG_TARGET, "settings.json не записан за срок: прогон недетерминирован");
        }
        for outcome in self.store.drain_persistence_outcomes() {
            if let PersistenceOutcome::Failed(failure) = outcome {
                self.counters.persistence_failures += 1;
                tracing::warn!(target: LOG_TARGET, %failure, "запись settings.json не удалась: прежний файл цел");
            }
        }
    }

    /// `Effect::Settings`: меняет значение у владельца. Отказ возвращается экрану действием `SettingRejected`.
    pub fn apply_change(&mut self, change: SettingChange) -> Option<ScreenAction> {
        // Журнал входов видит снимок «до» (повтор состояния стоит раньше изменения) и «после» (запись изменения).
        let pins = self.store.launch_pins();
        self.journal_inputs.observe(&self.store.snapshot(), &pins);
        match self.store.apply(change) {
            ChangeOutcome::Applied(applied) => {
                self.journal_inputs.observe(&applied, &pins);
                self.counters.changes_applied += 1;
                None
            }
            ChangeOutcome::AlreadyInState => {
                self.counters.changes_already_in_state += 1;
                None
            }
            ChangeOutcome::Rejected(rejected) => {
                self.counters.changes_rejected += 1;
                tracing::warn!(target: LOG_TARGET, ?rejected, "изменение настройки отвергнуто владельцем");
                Some(ScreenAction::SettingRejected(rejected))
            }
        }
    }

    /// `Effect::RememberShooting`: память съёмки по включённым тумблерам «Сохранять …».
    pub fn remember_shooting(&mut self, memory: ShootingMemory) {
        match self.store.remember_shooting(memory) {
            RememberOutcome::Stored => self.counters.shooting_stored += 1,
            RememberOutcome::NotPreserved => self.counters.shooting_not_preserved += 1,
            RememberOutcome::Unchanged => self.counters.shooting_unchanged += 1,
        }
    }

    /// `Effect::ClearFlightRecorderJournals`: просит управляющий поток удалить закрытые журналы. Поток рендера диск
    /// не ждёт: исход приходит в лог (и в `drain_outcomes` ссылки на журнал). Журнала нет — просьба отброшена с
    /// предупреждением.
    pub fn clear_flight_recorder_journals(&mut self) -> PostOutcome {
        let outcome = self.flight_recorder.post_clear();
        if outcome == PostOutcome::Unavailable {
            tracing::warn!(target: LOG_TARGET, reason = ?self.flight_recorder.unavailable_reason(), "очистка журналов невозможна: журнал недоступен");
        }
        outcome
    }

    /// Играть ли вибро-отклик сейчас; выключенный отклик считается.
    pub fn haptics_allowed(&mut self) -> bool {
        let allowed = self.store.snapshot().settings.feedback.haptics == Haptics::On;
        if !allowed {
            self.counters.haptics_muted += 1;
        }
        allowed
    }

    /// Экран уходит: если камера осталась на паузе, пробует её снять (конец жизни экрана — единственная точка без
    /// гонки с идущим кадром). Не принятое (полная очередь) не повторяется: новый экран начнёт с «неизвестно» и
    /// пошлёт `Running` сам.
    pub fn release_pause(&mut self) {
        if self.pause.acknowledged() == Some(StreamingPause::Paused) {
            self.pause
                .drive(StreamingPause::Running, |pause| self.engine.set_streaming_pause(pause));
        }
    }
}

/// Группа Debug (тумблер, слои, сетка) журналу: желаемое состояние в ящик управляющего потока
/// (переопределения запуска учитывает ссылка).
fn deliver_debug_settings(journal: &FlightRecorderLink, debug: DebugSettings) -> Delivery {
    match journal.post_debug_settings(debug) {
        PostOutcome::Posted => Delivery::Accepted,
        PostOutcome::Unavailable => Delivery::Unavailable,
    }
}

/// Коррекция виньетирования видоискателю: команда рендеру.
fn deliver_lens_shading(render: &dyn RenderControl, setting: LensShadingSetting) -> Delivery {
    let command = ViewfinderCommand::SetLensShading(lens_shading_control_for(setting));
    match render.adjust(RenderAdjustment::Viewfinder(command)) {
        ControlDelivery::Delivered => Delivery::Accepted,
        ControlDelivery::RenderGone | ControlDelivery::RenderUnavailable { .. } => Delivery::Unavailable,
    }
}

/// Частота замера автоматики видоискателю: команда рендеру (FR39). Расписание статистики подхватывает её на
/// ближайшем кадре, счётчик не сбрасывается.
fn deliver_metering_period(render: &dyn RenderControl, period: MeteringPeriod) -> Delivery {
    let command = ViewfinderCommand::SetStatisticsPeriod(statistics_period_of(period));
    match render.adjust(RenderAdjustment::Viewfinder(command)) {
        ControlDelivery::Delivered => Delivery::Accepted,
        ControlDelivery::RenderGone | ControlDelivery::RenderUnavailable { .. } => Delivery::Unavailable,
    }
}

/// Режим шумодава видоискателю: команда рендеру (DN103).
fn deliver_denoise_mode(render: &dyn RenderControl, mode: DenoiseModeSetting) -> Delivery {
    let command = ViewfinderCommand::SetDenoiseMode(denoise_mode_of(mode));
    match render.adjust(RenderAdjustment::Viewfinder(command)) {
        ControlDelivery::Delivered => Delivery::Accepted,
        ControlDelivery::RenderGone | ControlDelivery::RenderUnavailable { .. } => Delivery::Unavailable,
    }
}

/// Политика и слои шумодава видоискателю: команда рендеру (DN119–DN121).
fn deliver_denoise_policy(render: &dyn RenderControl, policy: ViewfinderDenoisePolicy) -> Delivery {
    let command = ViewfinderCommand::SetDenoisePolicy(policy);
    match render.adjust(RenderAdjustment::Viewfinder(command)) {
        ControlDelivery::Delivered => Delivery::Accepted,
        ControlDelivery::RenderGone | ControlDelivery::RenderUnavailable { .. } => Delivery::Unavailable,
    }
}

/// Сила базового шумодава видоискателю: команда рендеру (DN124).
fn deliver_denoise_strength(render: &dyn RenderControl, strength: DenoiseStrengthSetting) -> Delivery {
    let command = ViewfinderCommand::SetDenoiseStrength(denoise_strength_of(strength));
    match render.adjust(RenderAdjustment::Viewfinder(command)) {
        ControlDelivery::Delivered => Delivery::Accepted,
        ControlDelivery::RenderGone | ControlDelivery::RenderUnavailable { .. } => Delivery::Unavailable,
    }
}

/// Политика совмещения по картинке видоискателю: команда рендеру (DN104).
fn deliver_denoise_alignment(render: &dyn RenderControl, alignment: ImageAlignmentSetting) -> Delivery {
    let command = ViewfinderCommand::SetDenoiseAlignment(denoise_alignment_of(alignment));
    match render.adjust(RenderAdjustment::Viewfinder(command)) {
        ControlDelivery::Delivered => Delivery::Accepted,
        ControlDelivery::RenderGone | ControlDelivery::RenderUnavailable { .. } => Delivery::Unavailable,
    }
}

/// Профиль предпросмотра LOG (`FlatLog / Rec709Preview`): команда рендеру.
fn deliver_video_view_assist(render: &dyn RenderControl, mode: ViewAssistMode) -> Delivery {
    let command = VideoProbeCommand::SetViewAssist(video_view_assist_of(mode));
    match render.video_probe(command) {
        ControlDelivery::Delivered => Delivery::Accepted,
        ControlDelivery::RenderGone | ControlDelivery::RenderUnavailable { .. } => Delivery::Unavailable,
    }
}
