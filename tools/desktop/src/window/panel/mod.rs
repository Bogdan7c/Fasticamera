//! Панель инструмента: второе окно настольной сборки (egui на том же цикле событий, FR113).
//!
//! Панель не рисует и не тормозит экран телефона: он рисуется потоком рендера прямо в своё окно. Содержание панели
//! камера симулятора (лупа, виды и замеры придут в `sim-15`):
//! * список сцен и подмены камер ([`scene_picker`]), воспроизведение ([`playback_bar`]), пометки ([`notices_view`]);
//! * заголовок, папка прогона и сокет агента, счётчики журнала заглушек, подсказка по клавишам;
//! * кнопка «Снимок экрана» — тот же снимок, что у агента, уменьшенной картинкой в панели (путь картинки
//!   сравнения, E67): снимок берётся на отдельном потоке, цикл событий не блокируется;
//! * окно ввода текста (имя пресета, числа настроек): Enter — готово, Esc — отмена (FR116).

mod notices_view;
mod playback_bar;
mod prompt_dialog;
mod scene_picker;
mod snapshot_view;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use desktop_platform::run_journal::JournalSnapshot;

use crate::host::AppHost;
use prompt_dialog::PromptDialog;
use scene_picker::ScenePicker;
use snapshot_view::SnapshotView;

/// Заголовок окна панели.
pub const PANEL_WINDOW_TITLE: &str = "Fasticamera — панель";
/// Начальный размер окна панели, логические пиксели (ширина, высота): колонка для картинки снимка 270 px.
pub const PANEL_INITIAL_SIZE: [f32; 2] = [460.0, 900.0];
/// Как часто панель обновляется сама, без событий: счётчики журнала и запросы ввода приходят от приложения
/// асинхронно, и без таймера панель показывала бы устаревшее до первого движения мыши.
const PANEL_REFRESH_INTERVAL: Duration = Duration::from_millis(250);
/// Подсказка по клавишам и мыши (FR116).
const CONTROLS_HINT: [&str; 8] = [
    "Левая кнопка мыши — палец (нажатие, перетаскивание, удержание)",
    "Колесо — щипок вокруг курсора; Ctrl+перетаскивание — медленный точный щипок",
    "PageUp / PageDown — кнопки громкости",
    "Ctrl+стрелки — поворот телефона",
    "Ctrl+= / Ctrl+- / Ctrl+0 — окно крупнее / мельче / по высоте монитора",
    "Ctrl+B — приложение в фон / вернуть (сворачивание Wayland приложение не видит)",
    "Окно можно тянуть мышью: экран телефона всегда вписан целиком, 1080×2412",
    "Закрытие любого из двух окон завершает приложение",
];

/// То, что панель показывает и чем управляет: запущенное приложение и сокет агента.
pub struct PanelBackend {
    /// Приложение и его общие части.
    pub host: Arc<AppHost>,
    /// Путь сокета агента.
    pub socket_path: PathBuf,
}

/// Связь панели с приложением. Панель создаётся (eframe) раньше приложения, поэтому приложение подключается
/// позже; до подключения и после отключения панель показывает, что приложения нет.
#[derive(Clone, Default)]
pub struct PanelLink {
    backend: Arc<Mutex<Option<Arc<PanelBackend>>>>,
}

impl PanelLink {
    /// Подключает запущенное приложение.
    pub fn connect(&self, backend: PanelBackend) {
        *self.backend.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(backend));
    }

    /// Отключает приложение (оно остановлено).
    pub fn disconnect(&self) {
        *self.backend.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn backend(&self) -> Option<Arc<PanelBackend>> {
        self.backend.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Приложение egui панели.
pub struct Panel {
    link: PanelLink,
    snapshot: SnapshotView,
    prompt: PromptDialog,
    scenes: ScenePicker,
    playback_error: Option<String>,
}

impl Panel {
    /// Панель, подключаемая к приложению через `link`.
    pub fn new(link: PanelLink) -> Self {
        Self {
            link,
            snapshot: SnapshotView::default(),
            prompt: PromptDialog::default(),
            scenes: ScenePicker::default(),
            playback_error: None,
        }
    }

    fn show_running(&mut self, ui: &mut egui::Ui, backend: &Arc<PanelBackend>) {
        let session = backend.host.session();
        if let Some(session) = &session {
            playback_bar::show(ui, &backend.host, session, &mut self.playback_error);
            ui.separator();
        }
        self.scenes.show(ui, &backend.host, session.as_deref());
        ui.separator();
        if let Some(session) = &session {
            notices_view::show(ui, &session.hooks.notices.snapshot());
            ui.separator();
            ui.label("Папка прогона:");
            ui.add(
                egui::Label::new(session.run_dir.display().to_string())
                    .wrap()
                    .selectable(true),
            );
            show_journal(ui, &session.journal.snapshot());
        }
        ui.label("Сокет агента:");
        ui.add(
            egui::Label::new(backend.socket_path.display().to_string())
                .wrap()
                .selectable(true),
        );
        ui.separator();
        self.snapshot.show(ui, backend);
        ui.separator();
        ui.label("Управление");
        for line in CONTROLS_HINT {
            ui.label(line);
        }
    }
}

/// Счётчики журнала заглушек: какие службы Android приложение уже трогало на ПК.
fn show_journal(ui: &mut egui::Ui, journal: &JournalSnapshot) {
    ui.label(format!("Журнал заглушек: {} обращений", journal.total()));
    if journal.write_failures() > 0 {
        ui.colored_label(
            egui::Color32::LIGHT_RED,
            format!("строк журнала не записано: {}", journal.write_failures()),
        );
    }
    egui::Grid::new("journal-counters").num_columns(2).show(ui, |ui| {
        for (service, count) in journal.touched_services() {
            ui.label(service.name());
            ui.label(count.to_string());
            ui.end_row();
        }
    });
}

impl eframe::App for Panel {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let context = ui.ctx().clone();
        context.request_repaint_after(PANEL_REFRESH_INTERVAL);
        let backend = self.link.backend();
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading(PANEL_WINDOW_TITLE);
            match &backend {
                Some(backend) => {
                    egui::ScrollArea::vertical().show(ui, |ui| self.show_running(ui, backend));
                }
                None => {
                    ui.label("Приложение не запущено или остановлено.");
                }
            }
        });
        if let Some(backend) = &backend {
            self.prompt.show(&context, backend);
        }
    }
}
