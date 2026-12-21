//! Цикл событий настольной сборки в режиме окна: ОДИН цикл winit и ДВА окна (FR113).
//!
//! Владелец цикла — [`WindowApp`] (`ApplicationHandler`). Окно камеры — его собственное окно winit без
//! GL-контекста: рисует в него поток рендера продукта, а здесь только события и такт (см. `camera_window`).
//! Окно панели принадлежит eframe: события окон панели `WindowApp` пересылает ему.
//!
//! Жизнь приложения:
//! * запуск — в первом `resumed` (только там winit даёт монитор): монитор → частота такта → приложение, сокет,
//!   окно камеры;
//! * остановка — в `exiting`, ВНУТРИ цикла: сначала экран убирается и рендер подтверждает, что отпустил
//!   поверхность, потом окно уничтожается, потом приложение останавливается. После возврата из `run_app` цикл
//!   уже не нужен, но `wl_display` и окно, на которых рисует рендер, обязаны пережить остановку рендера;
//! * закрытие любого из двух окон — выход из цикла: окно камеры закрывает [`WindowFlow::Close`], панель закрывает
//!   сам eframe (`event_loop.exit()`); оба пути проходят через `exiting`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use desktop_platform::app::display::DesktopSurfaceKind;
use desktop_platform::vsync::RefreshRate;
use eframe::{EframeWinitApplication, UserEvent};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::window::WindowId;

use super::camera_window::{CameraWindow, WindowFlow};
use super::commands::WindowCommandQueue;
use super::geometry::MonitorMetrics;
use super::panel::{PanelBackend, PanelLink};
use crate::agent_socket::executor::WindowControlError;
use crate::cli::RunArgs;
use crate::run::{RunError, RunSummary};
use crate::runtime::{RuntimeSettings, ToolRuntime, default_refresh_rate};

/// Как часто цикл просыпается сам. Свёрнутое окно кадров не получает, и цикл спал бы бесконечно, а в это время
/// сокет агента кладёт в очередь команды (`window-size`, `background`, `foreground`, `quit`). 50 мс — незаметно для человека и дёшево для процессора.
pub const LOOP_WAKE_INTERVAL: Duration = Duration::from_millis(50);

/// Запущенная часть приложения.
struct Running {
    runtime: ToolRuntime,
    camera: CameraWindow,
}

/// Этап жизни приложения.
enum Phase {
    /// Первый `resumed` ещё не пришёл.
    NotStarted,
    /// Приложение работает.
    Running(Box<Running>),
    /// Приложение остановлено (или не запустилось).
    Stopped,
}

/// Обработчик цикла событий режима окна.
pub struct WindowApp<'a> {
    args: RunArgs,
    eframe: EframeWinitApplication<'a>,
    panel_link: PanelLink,
    commands: Arc<WindowCommandQueue>,
    phase: Phase,
    failure: Option<RunError>,
    summary: Option<RunSummary>,
}

impl<'a> WindowApp<'a> {
    /// Обработчик над приложением панели eframe.
    pub fn new(
        args: RunArgs,
        eframe: EframeWinitApplication<'a>,
        panel_link: PanelLink,
        commands: Arc<WindowCommandQueue>,
    ) -> Self {
        Self {
            args,
            eframe,
            panel_link,
            commands,
            phase: Phase::NotStarted,
            failure: None,
            summary: None,
        }
    }

    /// Итог после выхода из цикла: сбой запуска или итог прогона.
    pub fn into_result(self) -> Result<RunSummary, RunError> {
        match (self.failure, self.summary) {
            (Some(failure), _) => Err(failure),
            (None, Some(summary)) => Ok(summary),
            (None, None) => Err(RunError::Window(
                "цикл событий завершился, не запустив приложение (панель не создана? проверьте OpenGL/EGL)".to_owned(),
            )),
        }
    }

    /// Запускает приложение и окно камеры (первый `resumed`).
    fn start(&mut self, event_loop: &ActiveEventLoop) {
        let monitor = event_loop
            .primary_monitor()
            .or_else(|| event_loop.available_monitors().next())
            .map(|monitor| MonitorMetrics {
                logical_height: f64::from(monitor.size().height) / monitor.scale_factor(),
                refresh_millihertz: monitor.refresh_rate_millihertz(),
            });
        let refresh_rate = monitor
            .and_then(|metrics| metrics.refresh_millihertz)
            .and_then(|millihertz| RefreshRate::from_millihertz(millihertz).ok())
            .unwrap_or_else(default_refresh_rate);
        let runtime = match ToolRuntime::start(RuntimeSettings {
            args: self.args.clone(),
            surface: DesktopSurfaceKind::WaylandWindow,
            refresh_rate,
            windowing: Arc::clone(&self.commands) as Arc<_>,
        }) {
            Ok(runtime) => runtime,
            Err(error) => return self.abort(event_loop, error.into()),
        };
        let camera = match CameraWindow::create(event_loop, Arc::clone(&runtime.host), monitor) {
            Ok(camera) => camera,
            Err(error) => {
                self.stop_runtime(runtime);
                return self.abort(event_loop, RunError::Window(error.to_string()));
            }
        };
        self.panel_link.connect(PanelBackend {
            host: Arc::clone(&runtime.host),
            socket_path: runtime.socket_path().to_path_buf(),
        });
        eprintln!("Окно запущено. Папка прогона: {}", runtime.host.run_dir.display());
        eprintln!("Сокет агента: {}", runtime.socket_path().display());
        self.phase = Phase::Running(Box::new(Running { runtime, camera }));
    }

    /// Запуск или работа сорвались: запоминаем причину и выходим из цикла.
    fn abort(&mut self, event_loop: &ActiveEventLoop, error: RunError) {
        self.failure.get_or_insert(error);
        self.phase = Phase::Stopped;
        event_loop.exit();
    }

    /// Останавливает приложение и запоминает итог.
    fn stop_runtime(&mut self, runtime: ToolRuntime) {
        self.panel_link.disconnect();
        let run_dir = runtime.host.run_dir.clone();
        let host = Arc::clone(&runtime.host);
        let stop_problems = runtime.stop();
        // Итог — после остановки: приложение пишет записи и уходя (экран снова может гаснуть и т. п.).
        let journal_total = host.journal_total();
        self.summary = Some(RunSummary {
            run_dir,
            journal_total,
            stop_problems,
        });
    }

    /// Разбирает очередь команд сокета и сигнал выхода (вызывается на каждом обороте цикла).
    fn serve_socket_commands(&mut self, event_loop: &ActiveEventLoop) {
        let pending = self.commands.take_pending();
        let Phase::Running(running) = &mut self.phase else {
            for request in pending {
                request.refuse(WindowControlError::WindowNotReady);
            }
            return;
        };
        // Сменили сцену — новое приложение ждёт, пока окно покажет ему экран.
        running.camera.sync_with_host();
        for request in pending {
            request.run(&mut running.camera);
        }
        if running.runtime.quit.is_requested() {
            event_loop.exit();
        }
    }
}

impl ApplicationHandler<UserEvent> for WindowApp<'_> {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        self.eframe.new_events(event_loop, cause);
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.resumed(event_loop);
        if !matches!(self.phase, Phase::NotStarted) {
            return;
        }
        if event_loop.exiting() {
            // eframe завершил цикл прямо при запуске: панель не создалась (чаще всего нет OpenGL/EGL).
            return self.abort(
                event_loop,
                RunError::Window(
                    "панель не создана: eframe завершил цикл при запуске (см. предупреждения выше)".to_owned(),
                ),
            );
        }
        self.start(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.eframe.user_event(event_loop, event);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        let flow = match &mut self.phase {
            Phase::Running(running) if running.camera.id() == window_id => running.camera.handle(event),
            _ => {
                self.eframe.window_event(event_loop, window_id, event);
                return;
            }
        };
        match flow {
            WindowFlow::Continue => {}
            WindowFlow::Close => event_loop.exit(),
            WindowFlow::Abort(reason) => self.abort(event_loop, RunError::Window(reason)),
        }
    }

    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        self.eframe.device_event(event_loop, device_id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.about_to_wait(event_loop);
        self.serve_socket_commands(event_loop);
        // eframe выставляет ожидание под перерисовки панели; сокет ждёт нас не дольше LOOP_WAKE_INTERVAL.
        let wake_at = Instant::now() + LOOP_WAKE_INTERVAL;
        let flow = match event_loop.control_flow() {
            ControlFlow::WaitUntil(deadline) if deadline < wake_at => ControlFlow::WaitUntil(deadline),
            ControlFlow::Poll => ControlFlow::Poll,
            _ => ControlFlow::WaitUntil(wake_at),
        };
        event_loop.set_control_flow(flow);
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        // Сначала приложение: экран уходит, рендер подтверждает, остановка. Окно камеры (Arc у поверхности рендера)
        // живёт до конца `Running`, то есть до возврата из этого метода.
        if let Phase::Running(running) = std::mem::replace(&mut self.phase, Phase::Stopped) {
            let Running { runtime, camera } = *running;
            self.stop_runtime(runtime);
            drop(camera);
        }
        // Запросы, которые успели встать в очередь, не должны висеть: им отвечаем отказом.
        for request in self.commands.take_pending() {
            request.refuse(WindowControlError::WindowNotReady);
        }
        self.eframe.exiting(event_loop);
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.memory_warning(event_loop);
    }
}
