//! Окно экрана телефона: создание, события, показ и уход поверхности.
//!
//! Владелец окна — этот модуль (а цикл событий — `app`). Что где происходит:
//! * рисует в окно НЕ winit, а поток рендера продукта прямо в `wl_surface` (FR113, E153): кадр всегда 1080×2412
//!   (FR114), вьюпорт окна winit ставит сам, и композитор вписывает буфер в окно без копий и без прохода рендера;
//! * такт экрана (E152) — каждый `RedrawRequested`: сигнал «кадр показан» уходит приложению, затем окно просит у
//!   композитора сигнал на следующий коммит Vulkan (`pre_present_notify`) и новый `RedrawRequested`;
//! * мышь и клавиши переводятся в нейтральные события `desktop-platform` (`input_map`) и уходят приложению через
//!   `DesktopControl` — тем же путём, что касания на телефоне;
//! * поверхность показывается при первом кадре окна и при возврате на передний план, убирается при уходе в
//!   фон. Уход и возврат — два намерения окна ([`CameraWindow::send_to_background`],
//!   [`CameraWindow::bring_to_foreground`]); их зовут сворачивание окна, команды сокета `background` /
//!   `foreground` и клавиша Ctrl+B — логика одна.

use std::sync::Arc;

use desktop_platform::app::control::{ControlError, DesktopControl};
use desktop_platform::input::keys::KeyEdge;
use desktop_platform::input::pointer::{ButtonState, PointerInput};
use desktop_platform::screen_profile::PhoneScreenProfile;
use desktop_platform::vsync::VsyncFeed;
use desktop_platform::window_fit::{LogicalSize, PhysicalSize, WindowPoint, WindowScale, snap_to_phone_proportions};
use shell_contract::surface::SurfaceReleaseOutcome;
use winit::dpi::{LogicalSize as WinitLogicalSize, PhysicalSize as WinitPhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowAttributes, WindowId};

use super::geometry::{MonitorMetrics, ProportionKeeper, ScaleController, work_area_height};
use super::input_map::{KeyAction, ScaleStep, button_state, classify_key, wheel_lines};
use super::surface::{SurfaceWindowError, WaylandSurfaceWindow};
use crate::agent_socket::executor::WindowControlError;
use crate::agent_socket::protocol::{ScreenOutcome, ScreenSide, ScreenTransition, WindowSizeRequest};
use crate::host::{AppHost, HostError};

/// Заголовок окна экрана телефона.
pub const CAMERA_WINDOW_TITLE: &str = "Fasticamera — экран телефона";
/// Сколько ждать ухода поверхности при сворачивании окна: рендер занят кадром доли секунды, а свёрнутое окно ждать
/// не должно (поток цикла событий стоит, пока мы ждём).
pub const MINIMIZE_RELEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Почему окно не создано.
#[derive(Debug, thiserror::Error)]
pub enum CameraWindowError {
    /// Размеры окна не вычислены.
    #[error("размер окна: {0}")]
    Geometry(#[from] desktop_platform::window_fit::WindowGeometryError),
    /// Оконная система отказала в создании окна.
    #[error("окно не создано: {0}")]
    Create(#[from] winit::error::OsError),
    /// Приложение не запущено.
    #[error("окно не создано: приложение не запущено")]
    NoApp,
}

/// Что делать циклу событий после события окна.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowFlow {
    /// Работать дальше.
    Continue,
    /// Окно закрыли: завершать приложение.
    Close,
    /// Показ экрана в этом окне невозможен (окно не Wayland): работать нельзя, причина — в тексте.
    Abort(String),
}

/// Состояние показа экрана в окне.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Presence {
    /// Окно создано, первого кадра ещё не было: поверхность показывать рано (окно не подтверждено композитором).
    AwaitingFirstFrame,
    /// Окно видно: экран показан.
    Visible,
    /// Приложение в фоне (окно свёрнуто, команда `background`, Ctrl+B): экран убран, рендер живёт без поверхности.
    Hidden,
}

/// Почему экран не показан в окне.
#[derive(Debug, thiserror::Error)]
enum ShowError {
    /// Показ на этом окне невозможен совсем (окно не Wayland): работать нельзя.
    #[error(transparent)]
    Window(#[from] SurfaceWindowError),
    /// Приложение отказалось принять экран.
    #[error("приложение не приняло экран: {0}")]
    Refused(HostError),
}

impl ShowError {
    /// Ошибка для ответа сокету.
    fn into_control_error(self) -> WindowControlError {
        WindowControlError::ScreenRefused(self.to_string())
    }
}

/// Окно экрана телефона.
pub struct CameraWindow {
    window: Arc<Window>,
    host: Arc<AppHost>,
    /// Профиль экрана телефона: один на все запуски приложения.
    profile: PhoneScreenProfile,
    /// Такт экрана того запуска приложения, чей номер рядом.
    vsync: Option<(u64, VsyncFeed)>,
    /// Зажат ли Ctrl (по `ModifiersChanged`).
    ctrl: ButtonState,
    scale: ScaleController,
    proportions: ProportionKeeper,
    presence: Presence,
}

impl CameraWindow {
    /// Создаёт окно, вписанное в рабочую область монитора `monitor` по высоте.
    pub fn create(
        event_loop: &ActiveEventLoop,
        host: Arc<AppHost>,
        monitor: Option<MonitorMetrics>,
    ) -> Result<Self, CameraWindowError> {
        let session = host.session().ok_or(CameraWindowError::NoApp)?;
        let profile = session.control.profile();
        let scale = ScaleController::new(profile, work_area_height(monitor))?;
        let start = scale.current_size(profile);
        let smallest = profile.window_size_at(WindowScale::MIN);
        let largest = profile.window_size_at(WindowScale::MAX);
        let attributes = WindowAttributes::default()
            .with_title(CAMERA_WINDOW_TITLE)
            .with_inner_size(logical(start))
            // Меньше самого мелкого и больше натурального размера окно не бывает (границы масштаба).
            .with_min_inner_size(logical(smallest))
            .with_max_inner_size(logical(largest))
            .with_resizable(true);
        let window = Arc::new(event_loop.create_window(attributes)?);
        let profile = profile.clone();
        let vsync = Some((session.generation, session.control.vsync_feed()));
        Ok(Self {
            window,
            host,
            profile,
            vsync,
            ctrl: ButtonState::Released,
            scale,
            proportions: ProportionKeeper::default(),
            presence: Presence::AwaitingFirstFrame,
        })
    }

    /// Номер окна в цикле событий.
    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// Просит окно принять размер (команда сокета `window-size`): запрошенное подгоняется под пропорции телефона
    /// (наибольшее окно с такими пропорциями внутри запрошенного), отвечаем реальным размером окна.
    pub fn request_size(&mut self, request: WindowSizeRequest) -> Result<WindowSizeRequest, WindowControlError> {
        let requested = PhysicalSize {
            width_px: request.width_px,
            height_px: request.height_px,
        };
        // Подгонка не удалась (нулевой размер) — прошёл бы только мусор: просим размер как есть, оконная система решит.
        let wanted = snap_to_phone_proportions(requested, &self.profile).unwrap_or(requested);
        self.apply_inner_size(WinitPhysicalSize::new(wanted.width_px, wanted.height_px));
        let applied = self.window.inner_size();
        Ok(WindowSizeRequest {
            width_px: applied.width,
            height_px: applied.height,
        })
    }

    /// Разбирает событие окна.
    pub fn handle(&mut self, event: WindowEvent) -> WindowFlow {
        match event {
            WindowEvent::CloseRequested => return WindowFlow::Close,
            WindowEvent::RedrawRequested => return self.on_redraw(),
            WindowEvent::Resized(size) => self.on_resized(size),
            WindowEvent::Occluded(occluded) => return self.on_occluded(occluded),
            WindowEvent::Focused(false) => {
                // Отпускание Ctrl и кнопок мог «съесть» другой клиент: считаем их отпущенными.
                self.ctrl = ButtonState::Released;
                if let Some(control) = self.control() {
                    report("потеря фокуса", control.focus_lost());
                }
            }
            WindowEvent::CursorLeft { .. } => self.send_pointer(PointerInput::CursorLeft),
            WindowEvent::CursorMoved { position, .. } => self.on_cursor_moved(position.x, position.y),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => self.send_pointer(PointerInput::LeftButton(button_state(state))),
            WindowEvent::MouseWheel { delta, .. } => self.send_pointer(PointerInput::Wheel {
                lines: wheel_lines(delta),
            }),
            WindowEvent::ModifiersChanged(modifiers) => {
                let ctrl = if modifiers.state().control_key() {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                };
                if ctrl != self.ctrl {
                    self.ctrl = ctrl;
                    self.send_pointer(PointerInput::Ctrl(ctrl));
                }
            }
            WindowEvent::KeyboardInput { event, .. } => return self.on_key(&event),
            _ => {}
        }
        WindowFlow::Continue
    }

    /// Такт экрана (E152) и первый показ поверхности.
    fn on_redraw(&mut self) -> WindowFlow {
        if self.presence == Presence::AwaitingFirstFrame
            && let Some(abort) = self.show_or_abort()
        {
            return abort;
        }
        if let Some(session) = self.host.session() {
            // Сигнал композитора «кадр показан» — тик `VsyncSource` приложения (аналог Choreographer телефона).
            // Такт принадлежит запуску приложения: после смены сцены он берётся у нового.
            if self
                .vsync
                .as_ref()
                .is_none_or(|(generation, _)| *generation != session.generation)
            {
                self.vsync = Some((session.generation, session.control.vsync_feed()));
            }
            if let Some((_, vsync)) = &self.vsync {
                vsync.frame_shown(session.control.now());
            }
            report("кадр окна", session.control.on_frame());
        }
        // `pre_present_notify` просит у композитора сигнал на СЛЕДУЮЩИЙ коммит Vulkan, а `request_redraw` ставит
        // следующий `RedrawRequested`: winit отдаст его, когда сигнал придёт (E152: рисует не winit, а рендер).
        self.window.pre_present_notify();
        self.window.request_redraw();
        WindowFlow::Continue
    }

    /// Первый показ и возврат из сворачивания: невозможность показа (окно не Wayland) обрывает работу, отказ
    /// приложения пишется в лог. `Some` — работу пора оборвать.
    fn show_or_abort(&mut self) -> Option<WindowFlow> {
        match self.show_screen() {
            Ok(_transition) => None,
            Err(ShowError::Window(error)) => Some(WindowFlow::Abort(error.to_string())),
            Err(ShowError::Refused(error)) => {
                tracing::error!(%error, "экран телефона не показан в окне");
                None
            }
        }
    }

    /// Показывает экран на поверхности этого окна. `AlreadyThere` — экран уже показан.
    fn show_screen(&mut self) -> Result<ScreenTransition, ShowError> {
        if self.control().is_some_and(|control| control.is_screen_shown()) {
            self.presence = Presence::Visible;
            return Ok(ScreenTransition::AlreadyThere);
        }
        let surface = WaylandSurfaceWindow::new(Arc::clone(&self.window))?;
        self.host.show_screen(Box::new(surface)).map_err(ShowError::Refused)?;
        self.presence = Presence::Visible;
        // Петля такта могла остановиться, пока поверхности не было: композитор не пришлёт сигнал на коммит,
        // которого не было, и без этого `RedrawRequested` больше не придёт.
        self.window.request_redraw();
        Ok(ScreenTransition::Changed)
    }

    /// Приложение сменилось (открыли другую сцену), а окно видно — показываем экран новому.
    ///
    /// Зовётся на каждом обороте цикла: после смены поверхности нет, и `RedrawRequested` сам не придёт.
    pub fn sync_with_host(&mut self) {
        if self.presence != Presence::Visible || self.control().is_none_or(|control| control.is_screen_shown()) {
            return;
        }
        if let Err(error) = self.show_screen() {
            // Без этого отказ повторялся бы на каждом обороте цикла; вернуть экран — Ctrl+B.
            self.presence = Presence::Hidden;
            tracing::error!(%error, "экран не показан после смены сцены");
        }
    }

    /// Намерение «приложение в фон»: экран убирается с поверхности окна, рендер живёт без неё (как `onPause` +
    /// `surfaceDestroyed` на телефоне). Повтор при убранном экране — `AlreadyThere`, не ошибка.
    pub fn send_to_background(&mut self) -> Result<ScreenTransition, WindowControlError> {
        let Some(control) = self.control() else {
            return Err(WindowControlError::ScreenRefused(
                "идёт смена сцены, повторите чуть позже".to_owned(),
            ));
        };
        if !control.is_screen_shown() {
            self.presence = Presence::Hidden;
            return Ok(ScreenTransition::AlreadyThere);
        }
        let release = control.withdraw_screen(MINIMIZE_RELEASE_TIMEOUT);
        // Экран убран приложением в любом случае, даже если рендер не подтвердил уход: окно считается фоновым.
        self.presence = Presence::Hidden;
        match release {
            Ok(SurfaceReleaseOutcome::Confirmed) => Ok(ScreenTransition::Changed),
            Ok(unconfirmed) => Err(WindowControlError::ScreenRefused(format!(
                "рендер не подтвердил, что отпустил поверхность: {unconfirmed:?}"
            ))),
            Err(error) => Err(WindowControlError::ScreenRefused(error.to_string())),
        }
    }

    /// Намерение «вернуть приложение»: на окне поднимается новая поверхность, такт оживает. Повтор при показанном
    /// экране — `AlreadyThere`, не ошибка.
    pub fn bring_to_foreground(&mut self) -> Result<ScreenTransition, WindowControlError> {
        self.show_screen().map_err(ShowError::into_control_error)
    }

    /// Переносит экран на сторону `side` (команда сокета).
    pub fn move_screen(&mut self, side: ScreenSide) -> Result<ScreenOutcome, WindowControlError> {
        let transition = match side {
            ScreenSide::Background => self.send_to_background()?,
            ScreenSide::Foreground => self.bring_to_foreground()?,
        };
        Ok(ScreenOutcome { side, transition })
    }

    /// Клавиша Ctrl+B: экран показан — в фон, иначе — вернуть.
    fn toggle_background(&mut self) {
        let side = if self.control().is_some_and(|control| control.is_screen_shown()) {
            ScreenSide::Background
        } else {
            ScreenSide::Foreground
        };
        match self.move_screen(side) {
            Ok(outcome) => tracing::info!(?outcome, "Ctrl+B: экран переключён"),
            Err(error) => tracing::error!(%error, "Ctrl+B: экран не переключён"),
        }
    }

    /// Сворачивание окна = уход приложения в фон, разворачивание = возврат (те же намерения, что у команд сокета).
    ///
    /// ОГРАНИЧЕНИЕ (найдено на приёмке `sim-07`): winit 0.30 на Wayland `Occluded` НЕ присылает — состояние
    /// xdg-shell «suspended», которым KWin говорит о сворачивании, он намеренно отбрасывает. Поэтому в окне Wayland
    /// эта ветка сегодня не срабатывает: свёрнутое окно продолжает получать кадры (Mesa притормаживает показ в
    /// скрытое окно), рендер не падает. Путь ухода и возврата поверхности на настоящем окне проверяется командами
    /// `background` / `foreground` и клавишей Ctrl+B; сама ветка включится, как только оконная библиотека начнёт
    /// сообщать о сворачивании.
    fn on_occluded(&mut self, occluded: bool) -> WindowFlow {
        if occluded {
            match self.send_to_background() {
                Ok(transition) => tracing::info!(?transition, "окно свёрнуто: экран убран"),
                Err(error) => tracing::error!(%error, "при сворачивании экран не убран"),
            }
        } else if self.presence != Presence::AwaitingFirstFrame
            && let Some(abort) = self.show_or_abort()
        {
            return abort;
        }
        WindowFlow::Continue
    }

    fn on_resized(&mut self, size: WinitPhysicalSize<u32>) {
        let profile = &self.profile;
        let actual = PhysicalSize {
            width_px: size.width,
            height_px: size.height,
        };
        tracing::info!(
            width_px = size.width,
            height_px = size.height,
            "окно экрана телефона: размер изменён"
        );
        self.scale
            .observe_window_width(profile, actual, self.window.scale_factor());
        // Экран телефона в окне всегда с пропорциями телефона (FR114): растянули не так — подгоняем.
        if let Some(wanted) = self.proportions.correction(profile, actual) {
            tracing::info!(
                width_px = wanted.width_px,
                height_px = wanted.height_px,
                "окно экрана телефона: подгоняем под пропорции телефона"
            );
            self.apply_inner_size(WinitPhysicalSize::new(wanted.width_px, wanted.height_px));
        }
    }

    /// Просит окно новый размер и запоминает тот, что получилось.
    ///
    /// На Wayland размер окна задаёт само приложение: `request_inner_size` применяется сразу (`Some(размер)`), а
    /// событие `Resized` приходит только когда размер меняет композитор (растягивание мышью, пользовательский
    /// режим окна). Поэтому применённый размер запоминаем здесь, а не ждём события, которого не будет.
    fn apply_inner_size(&mut self, size: impl Into<winit::dpi::Size>) {
        let Some(applied) = self.window.request_inner_size(size) else {
            // Размер придёт позже событием `Resized`: там он и будет учтён.
            return;
        };
        let profile = &self.profile;
        self.scale.observe_window_width(
            profile,
            PhysicalSize {
                width_px: applied.width,
                height_px: applied.height,
            },
            self.window.scale_factor(),
        );
        tracing::info!(
            width_px = applied.width,
            height_px = applied.height,
            "окно экрана телефона: размер применён"
        );
    }

    fn on_cursor_moved(&self, x_px: f64, y_px: f64) {
        let inner = self.window.inner_size();
        let mapping = self.profile.window_to_surface(
            WindowPoint { x_px, y_px },
            PhysicalSize {
                width_px: inner.width,
                height_px: inner.height,
            },
        );
        match mapping {
            Ok(mapping) => self.send_pointer(PointerInput::Moved(mapping)),
            Err(error) => tracing::warn!(%error, "положение курсора не переведено в пиксели экрана телефона"),
        }
    }

    fn on_key(&mut self, event: &KeyEvent) -> WindowFlow {
        let PhysicalKey::Code(code) = event.physical_key else {
            return WindowFlow::Continue;
        };
        let Some(action) = classify_key(code, self.ctrl) else {
            return WindowFlow::Continue;
        };
        match action {
            // Нажатие и автоповтор — `Down`, отпускание — `Up` (переводчик клавиш считает повторы сам).
            KeyAction::Phone(key) => {
                let edge = match event.state {
                    ElementState::Pressed => KeyEdge::Down,
                    ElementState::Released => KeyEdge::Up,
                };
                if let Some(control) = self.control() {
                    report("клавиша", control.key(key, edge, self.ctrl));
                }
            }
            KeyAction::Window(step) if event.state == ElementState::Pressed => self.step_scale(step),
            // Переключатель срабатывает один раз на нажатие: автоповтор зажатой клавиши гонял бы экран туда-сюда.
            KeyAction::ToggleBackground if event.state == ElementState::Pressed && !event.repeat => {
                self.toggle_background();
            }
            KeyAction::Window(_) | KeyAction::ToggleBackground => {}
        }
        WindowFlow::Continue
    }

    fn step_scale(&mut self, step: ScaleStep) {
        let profile = &self.profile;
        let size = match step {
            ScaleStep::Larger => self.scale.step_larger(profile),
            ScaleStep::Smaller => self.scale.step_smaller(profile),
            ScaleStep::FitHeight => self.scale.step_fit(profile),
        };
        self.apply_inner_size(logical(size));
    }

    fn send_pointer(&self, input: PointerInput) {
        if let Some(control) = self.control() {
            report("мышь", control.pointer(input));
        }
    }

    /// Управление текущим приложением; `None` — идёт смена сцены, событие некому отдать.
    fn control(&self) -> Option<Arc<DesktopControl>> {
        self.host.session().map(|session| Arc::clone(&session.control))
    }
}

/// Размер для winit.
fn logical(size: LogicalSize) -> WinitLogicalSize<f64> {
    WinitLogicalSize::new(size.width, size.height)
}

/// Ошибка управления не молчит: пишется в лог с названием шага (после остановки приложения они ожидаемы).
fn report(step: &'static str, result: Result<(), ControlError>) {
    if let Err(error) = result {
        tracing::warn!(step, %error, "управление приложением отказало");
    }
}
