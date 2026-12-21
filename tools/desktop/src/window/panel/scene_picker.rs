//! Список сцен и подмены камер. Папку читает отдельный поток, сцену открывает хозяин на своём — панель не ждёт.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use camera_contract::ids::CameraId;
use replay_camera::device::{PLAN_FILE_NAME, Substitution, VirtualDevicePlan};

use crate::host::{AppHost, Session, SwitchState};
use crate::simulator::library::{SceneRow, date_text, scan_scenes};
use crate::simulator::plan::save_plan;

/// Результат чтения папки сцен.
type ScanResult = Result<Vec<SceneRow>, String>;

/// Строка подмены в редакторе: «камера ← сцена».
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SwapRow {
    camera: String,
    /// `None` — сцена ещё не выбрана.
    scene: Option<PathBuf>,
    /// Камера внутри этой сцены; `None` — камера её первого отрезка.
    inside: Option<CameraId>,
}

/// Состояние списка сцен и редактора подмен.
#[derive(Default)]
pub struct ScenePicker {
    scan: Option<Receiver<ScanResult>>,
    scenes: Option<ScanResult>,
    swaps: Vec<SwapRow>,
    /// Для какого запуска приложения заполнен редактор подмен.
    swaps_generation: u64,
    message: Option<String>,
}

impl ScenePicker {
    /// Рисует список сцен и подмены.
    pub fn show(&mut self, ui: &mut egui::Ui, host: &Arc<AppHost>, session: Option<&Session>) {
        self.collect_scan();
        if self.scenes.is_none() && self.scan.is_none() {
            self.start_scan(ui.ctx().clone(), &host.scenes_root);
        }
        let switch = host.switch_state();
        match &switch {
            SwitchState::Settled => {}
            SwitchState::Opening(scene) => {
                ui.label(format!("Открываю сцену {}…", scene.display()));
            }
            SwitchState::Failed(reason) => {
                ui.colored_label(egui::Color32::LIGHT_RED, format!("Не открылось: {reason}"));
            }
        }
        let idle = !matches!(switch, SwitchState::Opening(_));
        self.show_list(ui, host, idle);
        egui::CollapsingHeader::new("Подложить сцену на другую камеру")
            .id_salt("swaps")
            .show(ui, |ui| self.show_swaps(ui, host, session, idle));
        if let Some(message) = &self.message {
            ui.label(message);
        }
    }

    fn show_list(&mut self, ui: &mut egui::Ui, host: &Arc<AppHost>, idle: bool) {
        ui.horizontal(|ui| {
            ui.label("Сцены");
            if ui
                .add_enabled(self.scan.is_none(), egui::Button::new("Обновить"))
                .clicked()
            {
                self.start_scan(ui.ctx().clone(), &host.scenes_root);
            }
        });
        ui.add(egui::Label::new(host.scenes_root.display().to_string()).wrap());
        let mut chosen = None;
        match &self.scenes {
            None => {
                ui.label("Читаю папку…");
            }
            Some(Err(reason)) => {
                ui.colored_label(egui::Color32::LIGHT_RED, reason);
            }
            Some(Ok(rows)) if rows.is_empty() => {
                ui.label("В папке нет сцен.");
            }
            Some(Ok(rows)) => {
                for row in rows {
                    let readable = row.scene.is_ok();
                    ui.group(|ui| {
                        // Все карточки во всю ширину панели, а не по длине своей строки.
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.strong(date_text(&row.name));
                            if ui.add_enabled(idle && readable, egui::Button::new("Открыть")).clicked() {
                                chosen = Some(row.directory.clone());
                            }
                        });
                        let text = egui::RichText::new(row.summary());
                        // Битая сцена — серым, с причиной.
                        ui.add(egui::Label::new(if readable { text } else { text.weak() }).wrap());
                    });
                }
            }
        }
        if let Some(directory) = chosen {
            self.open(host, VirtualDevicePlan::single(directory));
        }
    }

    fn show_swaps(&mut self, ui: &mut egui::Ui, host: &Arc<AppHost>, session: Option<&Session>, idle: bool) {
        if let Some(session) = session
            && session.generation != self.swaps_generation
        {
            self.swaps_generation = session.generation;
            self.swaps = session.plan.as_ref().map(rows_of).unwrap_or_default();
        }
        let source = session.and_then(|session| session.source.as_ref());
        for line in source.iter().flat_map(|source| &source.details) {
            ui.add(egui::Label::new(readable_arrows(line)).wrap());
        }
        self.show_swap_rows(ui);
        let plan = session.and_then(|session| session.plan.as_ref());
        let app_file = host.app_dir().join(PLAN_FILE_NAME);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Добавить строку").clicked() {
                self.swaps.push(SwapRow::default());
            }
            if ui
                .add_enabled(idle && plan.is_some(), egui::Button::new("Применить"))
                .clicked()
                && let Some(plan) = plan
            {
                match plan_with(&plan.scene, &self.swaps) {
                    Ok(plan) => self.open(host, plan),
                    Err(reason) => self.message = Some(reason),
                }
            }
            if ui.add_enabled(plan.is_some(), egui::Button::new("Сохранить")).clicked()
                && let Some(plan) = plan
            {
                self.message = Some(match save_plan(&app_file, plan) {
                    Ok(()) => format!("Сохранено: {}", app_file.display()),
                    Err(error) => format!("Не сохранено: {error}"),
                });
            }
            if ui.add_enabled(idle, egui::Button::new("Загрузить")).clicked() {
                match VirtualDevicePlan::load(&app_file) {
                    Ok(plan) => self.open(host, plan),
                    Err(error) => self.message = Some(error.to_string()),
                }
            }
        });
        if plan.is_none() {
            ui.label("Сначала откройте сцену из списка.");
        }
    }

    fn show_swap_rows(&mut self, ui: &mut egui::Ui) {
        let rows = self.scenes.as_ref().and_then(|scan| scan.as_ref().ok());
        let mut removed = None;
        for (index, swap) in self.swaps.iter_mut().enumerate() {
            if show_swap_row(ui, index, swap, rows) {
                removed = Some(index);
            }
        }
        if let Some(index) = removed {
            self.swaps.remove(index);
        }
    }

    fn open(&mut self, host: &Arc<AppHost>, plan: VirtualDevicePlan) {
        self.message = host.open_scene_in_background(plan).err().map(|error| error.to_string());
    }

    fn start_scan(&mut self, context: egui::Context, root: &Path) {
        let (sender, receiver) = channel();
        let root = root.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("panel-scenes".to_owned())
            .spawn(move || {
                let result = scan_scenes(&root).map_err(|error| format!("папка сцен не читается: {error}"));
                // Панель могла закрыться: тогда список никому не нужен.
                let _panel_gone = sender.send(result);
                context.request_repaint();
            });
        match spawned {
            Ok(_) => self.scan = Some(receiver),
            Err(error) => self.scenes = Some(Err(format!("поток чтения сцен не запущен: {error}"))),
        }
    }

    fn collect_scan(&mut self) {
        let Some(receiver) = &self.scan else { return };
        match receiver.try_recv() {
            Ok(result) => {
                self.scenes = Some(result);
                self.scan = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.scenes = Some(Err("поток чтения сцен оборвался".to_owned()));
                self.scan = None;
            }
        }
    }
}

/// Одна строка «камера ← сцена, камера в сцене»; `true` — строку просят убрать.
fn show_swap_row(ui: &mut egui::Ui, index: usize, swap: &mut SwapRow, rows: Option<&Vec<SceneRow>>) -> bool {
    // Две строки: «камера N играет сцену» и «какую камеру из неё» — в одну узкая панель это не вмещает.
    let removed = ui
        .horizontal(|ui| {
            ui.label("камера");
            ui.add(egui::TextEdit::singleline(&mut swap.camera).desired_width(32.0));
            ui.label("играет");
            show_scene_choice(ui, index, swap, rows);
            ui.button("убрать").clicked()
        })
        .inner;
    ui.horizontal(|ui| show_inside_choice(ui, index, swap, rows));
    removed
}

/// Выбор сцены для строки подмены.
fn show_scene_choice(ui: &mut egui::Ui, index: usize, swap: &mut SwapRow, rows: Option<&Vec<SceneRow>>) {
    let chosen = swap.scene.as_ref().and_then(|path| path.file_name()).map_or_else(
        || "выберите сцену".to_owned(),
        |name| date_text(&name.to_string_lossy()),
    );
    let mut scene = swap.scene.clone();
    egui::ComboBox::from_id_salt(("swap-scene", index))
        .selected_text(chosen)
        .show_ui(ui, |ui| {
            for row in rows.into_iter().flatten().filter(|row| row.scene.is_ok()) {
                ui.selectable_value(&mut scene, Some(row.directory.clone()), date_text(&row.name));
            }
        });
    if scene != swap.scene {
        swap.scene = scene;
        // У другой сцены свой набор камер: прежний выбор к ней не относится.
        swap.inside = None;
    }
}

/// Выбор камеры внутри выбранной сцены.
fn show_inside_choice(ui: &mut egui::Ui, index: usize, swap: &mut SwapRow, rows: Option<&Vec<SceneRow>>) {
    let cameras = rows
        .into_iter()
        .flatten()
        .find(|row| Some(&row.directory) == swap.scene.as_ref())
        .and_then(|row| row.scene.as_ref().ok())
        .map(|card| &card.cameras);
    ui.label("камера в сцене");
    egui::ComboBox::from_id_salt(("swap-inside", index))
        .width(70.0)
        .selected_text(inside_text(swap.inside.as_ref()))
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut swap.inside, None, inside_text(None));
            for camera in cameras.into_iter().flatten() {
                ui.selectable_value(&mut swap.inside, Some(camera.clone()), inside_text(Some(camera)));
            }
        });
}

/// В шрифте панели (egui) стрелки «←» нет — вместо неё квадратик; в строках проигрывателя заменяем её.
fn readable_arrows(line: &str) -> String {
    line.replace('←', "<-")
}

fn inside_text(camera: Option<&CameraId>) -> String {
    camera.map_or_else(|| "первая".to_owned(), ToString::to_string)
}

/// Строки редактора по подменам открытого плана.
fn rows_of(plan: &VirtualDevicePlan) -> Vec<SwapRow> {
    plan.cameras
        .iter()
        .map(|(camera, substitution)| SwapRow {
            camera: camera.to_string(),
            scene: Some(substitution.scene.clone()),
            inside: substitution.camera.clone(),
        })
        .collect()
}

/// План «основная сцена + подмены из редактора»; незаполненная или неверная строка называется.
fn plan_with(scene: &Path, swaps: &[SwapRow]) -> Result<VirtualDevicePlan, String> {
    let mut plan = VirtualDevicePlan::single(scene);
    for swap in swaps {
        let camera = CameraId::new(swap.camera.trim())
            .map_err(|error| format!("номер камеры «{}» не годится: {error}", swap.camera))?;
        let scene = swap
            .scene
            .clone()
            .ok_or_else(|| format!("для камеры {camera} не выбрана сцена"))?;
        let substitution = Substitution {
            scene,
            camera: swap.inside.clone(),
        };
        if plan.cameras.insert(camera.clone(), substitution).is_some() {
            return Err(format!("камера {camera} названа дважды"));
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn missing_arrow_glyph_is_replaced() {
        assert_eq!(readable_arrows("камера 2 ← сцена a"), "камера 2 <- сцена a");
    }

    #[test]
    fn a_plan_survives_the_editor_unchanged() {
        // «Применить» без правок не должно менять, какая камера сцены подложена.
        let mut plan = VirtualDevicePlan::single("/a");
        for (camera, inside) in [("1", Some("3")), ("3", None)] {
            let substitution = Substitution {
                scene: "/b".into(),
                camera: inside.map(|id| CameraId::new(id).unwrap()),
            };
            plan.cameras.insert(CameraId::new(camera).unwrap(), substitution);
        }

        assert_eq!(plan_with(&plan.scene, &rows_of(&plan)).unwrap(), plan);
    }

    #[test]
    fn editor_rows_become_a_plan_and_bad_rows_are_refused() {
        let row = |camera: &str, scene: Option<&str>| SwapRow {
            camera: camera.to_owned(),
            scene: scene.map(PathBuf::from),
            inside: None,
        };
        let plan = plan_with(Path::new("/a"), &[row(" 1 ", Some("/b"))]).unwrap();
        assert_eq!(plan.scene, Path::new("/a"));
        assert_eq!(rows_of(&plan), [row("1", Some("/b"))]);

        assert!(plan_with(Path::new("/a"), &[row("", Some("/b"))]).is_err());
        assert!(plan_with(Path::new("/a"), &[row("1", None)]).is_err());
        let twice = [row("1", Some("/b")), row("1", Some("/c"))];
        assert!(plan_with(Path::new("/a"), &twice).unwrap_err().contains("дважды"));
    }
}
