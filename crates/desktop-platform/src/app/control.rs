//! Управление настольной сборкой: то, что на телефоне делает Activity, — поверхность, жизненный цикл, касания и
//! кнопки, — здесь делает окно ПК (инструмент `tools/desktop`) или агент командами.
//!
//! Всё уходит в приложение ТЕМ ЖЕ путём, что на телефоне: событиями оболочки в очередь, которую читает
//! маршрутизатор. Управление не трогает ни рендер, ни экран, ни движок напрямую. Единственное, что оно берёт у
//! собранного приложения, — порт снимка экрана (E154): им агент и тесты смотрят на экран.
//!
//! Экран телефона рисуется всегда в размере профиля (1080×2412, FR114): размер окна на мониторе рендер не
//! видит — окно лишь показывает картинку вписанной (E153). Поэтому поверхность приложения меняется только когда
//! окно появляется и уходит (сворачивание = уход, как на телефоне при уходе приложения в фон).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gpu_vulkan::swapchain::ScreenImage;
use render_loop::vulkan_backend::ScreenSnapshotError;
use shell_contract::event::ShellEvent;
use shell_contract::event_queue::SendOutcome;
use shell_contract::surface::{
    NativeSurface, PlatformWindow, SurfaceGeneration, SurfaceReleaseOutcome, surface_release_handoff,
};
use shell_contract::text_input::TextRequestId;
use shell_contract::time_source::SharedTimeSource;

use super::display::SnapshotPortSlot;
use crate::clock::MonotonicReader;
use crate::event_link::EventLink;
use crate::input::keys::{DesktopKey, KeyEdge, KeyTranslator};
use crate::input::pointer::{ButtonState, PointerInput, PointerTranslator};
use crate::screen_profile::PhoneScreenProfile;
use crate::stubs::commands::{PermissionPolicy, PermissionPolicyHandle};
use crate::text_input::{TextAnswer, TextAnswerError, TextAnswerHandle};
use crate::vsync::VsyncFeed;

/// Почему управление не выполнило шаг.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    /// Очередь событий не приняла событие (переполнена или маршрутизатор уже остановлен).
    #[error("событие {event} не принято очередью оболочки: {outcome:?}")]
    EventRejected {
        /// Какое событие.
        event: &'static str,
        /// Ответ очереди.
        outcome: SendOutcome,
    },
    /// Приложение уже остановлено: очередь закрыта.
    #[error("приложение остановлено: очередь событий закрыта")]
    Stopped,
    /// Поверхности нет, а шаг её требует (или наоборот: поверхность уже есть).
    #[error("поверхность экрана: {0}")]
    Surface(&'static str),
    /// Показ ещё не открыт или видеокарта не поднялась: снимать нечем.
    #[error("снимок экрана недоступен: показ не открыт")]
    NoDisplay,
    /// Снимок не получен.
    #[error(transparent)]
    Snapshot(#[from] ScreenSnapshotError),
    /// Ответ на ввод текста не принят.
    #[error(transparent)]
    TextAnswer(#[from] TextAnswerError),
}

/// Что известно о поверхности экрана сейчас.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScreenState {
    /// Поверхности нет (ещё не показана или ушла).
    Withdrawn,
    /// Поверхность этого поколения отдана приложению.
    Shown(SurfaceGeneration),
}

/// Части, из которых запуск собирает управление.
pub(super) struct ControlParts {
    pub(super) events: EventLink,
    pub(super) profile: PhoneScreenProfile,
    /// Часы приложения: по ним стоят времена касаний, клавиш и тиков окна.
    pub(super) time: SharedTimeSource,
    pub(super) permission: PermissionPolicyHandle,
    pub(super) snapshots: SnapshotPortSlot,
    pub(super) text_answers: TextAnswerHandle,
    pub(super) vsync: VsyncFeed,
}

/// Изменяемое состояние управления: одно на окно и агента (под одним замком).
struct ControlState {
    pointer: PointerTranslator,
    keys: KeyTranslator,
    screen: ScreenState,
    /// Последнее выданное поколение поверхности (растёт с каждым показом).
    last_generation: u64,
    /// Геометрия экрана (безопасные зоны, зоны жестов) уже объявлена приложению.
    geometry_announced: bool,
}

/// Управление собранным приложением настольной сборки. `Send + Sync`: окно (цикл событий) и агент (поток
/// команд) управляют одним приложением через общую ссылку; порядок их событий — порядок взятия замка.
pub struct DesktopControl {
    /// Связь с очередью событий (общая со службами платформы); отозвана — приложение остановлено.
    events: EventLink,
    profile: PhoneScreenProfile,
    clock: MonotonicReader,
    permission: PermissionPolicyHandle,
    snapshots: SnapshotPortSlot,
    text_answers: TextAnswerHandle,
    vsync: VsyncFeed,
    state: Mutex<ControlState>,
}

impl DesktopControl {
    pub(super) fn new(parts: ControlParts) -> Self {
        let pointer = PointerTranslator::new(parts.profile.surface_size());
        Self {
            events: parts.events,
            profile: parts.profile,
            clock: MonotonicReader::new(parts.time),
            permission: parts.permission,
            snapshots: parts.snapshots,
            text_answers: parts.text_answers,
            vsync: parts.vsync,
            state: Mutex::new(ControlState {
                pointer,
                keys: KeyTranslator::new(),
                screen: ScreenState::Withdrawn,
                last_generation: 0,
                geometry_announced: false,
            }),
        }
    }

    /// Состояние под замком. Отравленный замок не прячется: состояние — переводчики ввода и номер поверхности,
    /// они остаются согласованными (каждый шаг — короткое присваивание).
    fn state(&self) -> MutexGuard<'_, ControlState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Профиль экрана телефона (размер поверхности, безопасные зоны).
    pub fn profile(&self) -> &PhoneScreenProfile {
        &self.profile
    }

    /// Канал сигналов композитора «кадр показан» для такта экрана (E152).
    pub fn vsync_feed(&self) -> VsyncFeed {
        self.vsync.clone()
    }

    /// Показывает экран телефона на поверхности `window` (окно Wayland или «без экрана»): поверхность нового
    /// поколения, её размер из профиля, при первом показе — безопасные зоны и зоны жестов, затем «возобновлено».
    /// Это те же события, что шлёт Android при открытии Activity и при возврате приложения.
    pub fn show_screen(&self, window: Box<dyn PlatformWindow>) -> Result<SurfaceGeneration, ControlError> {
        let mut state = self.state();
        if let ScreenState::Shown(_) = state.screen {
            return Err(ControlError::Surface(
                "экран уже показан: сначала уберите прежнюю поверхность",
            ));
        }
        state.last_generation += 1;
        let generation = SurfaceGeneration::new(state.last_generation);
        self.send(
            "surface_created",
            ShellEvent::SurfaceCreated(NativeSurface::new(generation, window)),
        )?;
        self.send(
            "surface_changed",
            ShellEvent::SurfaceChanged {
                generation,
                size: self.profile.surface_size(),
            },
        )?;
        if !state.geometry_announced {
            self.send("safe_area", ShellEvent::SafeArea(self.profile.safe_area()))?;
            self.send(
                "system_gesture_zones",
                ShellEvent::SystemGestureZones(self.profile.system_gesture_zones()),
            )?;
            state.geometry_announced = true;
        }
        self.send("resumed", ShellEvent::Resumed)?;
        state.screen = ScreenState::Shown(generation);
        Ok(generation)
    }

    /// Убирает экран: «пауза», затем уход поверхности с квитанцией. Ждёт, пока рендер отпустит поверхность (не
    /// дольше `timeout`): только после этого окно можно скрыть или уничтожить, иначе Vulkan рисовал бы в мёртвый
    /// `wl_surface`. Тот же порядок, что `onPause` + `surfaceDestroyed` на телефоне.
    pub fn withdraw_screen(&self, timeout: Duration) -> Result<SurfaceReleaseOutcome, ControlError> {
        let waiter = {
            let mut state = self.state();
            let ScreenState::Shown(generation) = state.screen else {
                return Err(ControlError::Surface("убирать нечего: экран не показан"));
            };
            // Начатые жесты обрываются: палец «ушёл» вместе с экраном.
            let now = self.clock.now();
            let cancelled = state.pointer.handle(PointerInput::FocusLost, now);
            self.send_touches(cancelled)?;
            for event in state.keys.release_all(now) {
                self.send("hardware_key", event)?;
            }
            self.send("paused", ShellEvent::Paused)?;
            let (request, waiter) = surface_release_handoff(generation);
            self.send("surface_destroyed", ShellEvent::SurfaceDestroyed(request))?;
            state.screen = ScreenState::Withdrawn;
            waiter
        };
        // Ждём рендер без замка: окно и агент в это время могут слать события дальше.
        Ok(waiter.wait(timeout))
    }

    /// Показан ли сейчас экран.
    pub fn is_screen_shown(&self) -> bool {
        matches!(self.state().screen, ScreenState::Shown(_))
    }

    /// Мышь: перевод в касания телефона и отправка их приложению (FR116).
    pub fn pointer(&self, input: PointerInput) -> Result<(), ControlError> {
        let mut state = self.state();
        let touches = state.pointer.handle(input, self.clock.now());
        self.send_touches(touches)
    }

    /// Касание пальцем как на телефоне, минуя мышь (агент с несколькими пальцами, тест «мышь = палец»).
    pub fn finger(&self, touch: shell_contract::touch::TouchSample) -> Result<(), ControlError> {
        let _order = self.state();
        self.send("touch", ShellEvent::Touch(touch))
    }

    /// Текущий момент часов касаний (`CLOCK_MONOTONIC`) — для касаний пальцем снаружи.
    pub fn now(&self) -> shell_contract::clock::MonotonicNanos {
        self.clock.now()
    }

    /// Часы приложения: по ним агент отмеряет длительности жестов — иначе на другой скорости тап стал бы удержанием.
    pub fn time(&self) -> &SharedTimeSource {
        self.clock.time()
    }

    /// Окно потеряло фокус: начатые жесты мыши обрываются, зажатые кнопки громкости отпускаются (отпускание мог
    /// получить другой клиент, и без этого приложение считало бы кнопку зажатой до ухода экрана).
    pub fn focus_lost(&self) -> Result<(), ControlError> {
        let mut state = self.state();
        let now = self.clock.now();
        let cancelled = state.pointer.handle(PointerInput::FocusLost, now);
        self.send_touches(cancelled)?;
        for event in state.keys.release_all(now) {
            self.send("hardware_key", event)?;
        }
        Ok(())
    }

    /// Кадр окна: жесты, которые кончаются по времени (щипок колесом), закрываются здесь.
    pub fn on_frame(&self) -> Result<(), ControlError> {
        let mut state = self.state();
        let touches = state.pointer.on_frame(self.clock.now());
        self.send_touches(touches)
    }

    /// Клавиша ПК: кнопки громкости и поворот телефона (FR116).
    pub fn key(&self, key: DesktopKey, edge: KeyEdge, ctrl: ButtonState) -> Result<(), ControlError> {
        let mut state = self.state();
        match state.keys.handle(key, edge, ctrl, self.clock.now()) {
            Some(event) => self.send("hardware_key", event),
            None => Ok(()),
        }
    }

    /// Снимок экрана телефона: первый кадр, показанный после запроса (E154). Ждёт не дольше `timeout`.
    /// На замороженных часах тоже отвечает: такт перерисовывает стоящий миг.
    pub fn snapshot(&self, timeout: Duration) -> Result<Arc<ScreenImage>, ControlError> {
        let port = self.snapshots.port().ok_or(ControlError::NoDisplay)?;
        Ok(port.request(timeout)?)
    }

    /// Разрешение камеры, которое увидит приложение при следующем запросе (по умолчанию «выдано»).
    pub fn set_camera_permission(&self, policy: PermissionPolicy) {
        self.permission.set(policy);
    }

    /// Ответ окна ввода текста на запрос `id`.
    pub fn answer_text(&self, id: TextRequestId, answer: TextAnswer) -> Result<(), ControlError> {
        Ok(self.text_answers.answer(id, answer)?)
    }

    /// Закрывает очередь событий для всех (окна, агента и служб): маршрутизатор кончится, когда дочитает её.
    pub(super) fn close_events(&self) {
        self.events.revoke();
    }

    fn send_touches(&self, touches: Vec<shell_contract::touch::TouchSample>) -> Result<(), ControlError> {
        for touch in touches {
            self.send("touch", ShellEvent::Touch(touch))?;
        }
        Ok(())
    }

    fn send(&self, name: &'static str, event: ShellEvent) -> Result<(), ControlError> {
        if self.events.is_revoked() {
            return Err(ControlError::Stopped);
        }
        match self.events.send(event) {
            SendOutcome::Delivered => Ok(()),
            outcome => Err(ControlError::EventRejected { event: name, outcome }),
        }
    }
}
