//! Кнопка «Снимок экрана» панели: снимок на отдельном потоке и уменьшенная картинка текстурой egui.
//!
//! Снимок ждёт следующего показанного кадра (до секунд при первом кадре), поэтому цикл событий не ждёт: запрос
//! идёт потоком, результат приходит каналом и забирается на ближайшем кадре панели. Уменьшение делает процессор
//! (целым множителем, усреднением блоков): текстура 270×603 вместо 1080×2412 — загрузка в GL быстрая.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use gpu_vulkan::swapchain::ScreenImage;

use super::PanelBackend;

/// Срок снимка: первый кадр после запроса (с запасом на компиляцию пайплайнов при первом показе).
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);
/// Во сколько раз уменьшается снимок для показа в панели (1080×2412 → 270×603).
pub const PREVIEW_DOWNSCALE: usize = 4;
/// Ширина картинки в панели, логические пиксели: колонка панели, без прокрутки вширь.
const PREVIEW_WIDTH: f32 = 270.0;
/// Байт на пиксель RGBA8.
const BYTES_PER_PIXEL: usize = 4;

/// Результат снимка с потока: картинка или текст причины.
type SnapshotResult = Result<Arc<ScreenImage>, String>;

/// Состояние запроса снимка.
#[derive(Default)]
enum Job {
    #[default]
    Idle,
    /// Поток снимает; результат придёт в канал.
    Running(Receiver<SnapshotResult>),
}

/// Кнопка снимка, подпись и последняя картинка.
#[derive(Default)]
pub struct SnapshotView {
    job: Job,
    texture: Option<egui::TextureHandle>,
    caption: Option<String>,
}

impl SnapshotView {
    /// Рисует кнопку и последнюю картинку.
    pub fn show(&mut self, ui: &mut egui::Ui, backend: &Arc<PanelBackend>) {
        self.collect_finished(ui.ctx());
        let running = matches!(self.job, Job::Running(_));
        if ui.add_enabled(!running, egui::Button::new("Снимок экрана")).clicked() {
            self.start(ui.ctx().clone(), backend);
        }
        if running {
            ui.label("Снимаю…");
        }
        if let Some(caption) = &self.caption {
            ui.label(caption);
        }
        if let Some(texture) = &self.texture {
            let size = texture.size_vec2();
            ui.add(
                egui::Image::new(texture).fit_to_exact_size(egui::vec2(PREVIEW_WIDTH, PREVIEW_WIDTH * size.y / size.x)),
            );
        }
    }

    fn start(&mut self, context: egui::Context, backend: &Arc<PanelBackend>) {
        let (sender, receiver) = channel();
        let host = Arc::clone(&backend.host);
        let spawned = std::thread::Builder::new()
            .name("panel-snapshot".to_owned())
            .spawn(move || {
                let result = match host.session() {
                    Some(session) => session
                        .control
                        .snapshot(SNAPSHOT_TIMEOUT)
                        .map_err(|error| error.to_string()),
                    None => Err("идёт смена сцены".to_owned()),
                };
                // Панель могла закрыться: тогда результат никому не нужен.
                let _panel_gone = sender.send(result);
                context.request_repaint();
            });
        match spawned {
            Ok(_handle) => self.job = Job::Running(receiver),
            Err(error) => self.caption = Some(format!("поток снимка не создан: {error}")),
        }
    }

    /// Забирает готовый снимок (если поток закончил) и превращает его в текстуру.
    fn collect_finished(&mut self, context: &egui::Context) {
        let Job::Running(receiver) = &self.job else { return };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("поток снимка завершился, не ответив".to_owned()),
        };
        self.job = Job::Idle;
        match result {
            Ok(image) => {
                self.caption = Some(format!("Снимок {}×{}", image.width, image.height));
                let preview = downscale_to_color_image(&image, PREVIEW_DOWNSCALE);
                match &mut self.texture {
                    Some(texture) => texture.set(preview, egui::TextureOptions::LINEAR),
                    None => {
                        self.texture =
                            Some(context.load_texture("screen-snapshot", preview, egui::TextureOptions::LINEAR))
                    }
                }
            }
            Err(reason) => self.caption = Some(format!("Снимок не получен: {reason}")),
        }
    }
}

/// Уменьшает снимок в `factor` раз усреднением блоков `factor × factor` (края, не кратные множителю, отбрасываются).
/// Усреднение идёт по каждому каналу отдельно, цвета не смешиваются между пикселями иначе, чем по блоку.
pub fn downscale_to_color_image(image: &ScreenImage, factor: usize) -> egui::ColorImage {
    let factor = factor.max(1);
    let width = image.width as usize;
    let out_width = width / factor;
    let out_height = image.height as usize / factor;
    let block_pixels = factor * factor;
    let mut rgba = Vec::with_capacity(out_width * out_height * BYTES_PER_PIXEL);
    for out_y in 0..out_height {
        for out_x in 0..out_width {
            let mut sums = [0_usize; BYTES_PER_PIXEL];
            for block_y in 0..factor {
                let row_start = ((out_y * factor + block_y) * width + out_x * factor) * BYTES_PER_PIXEL;
                for block_x in 0..factor {
                    let pixel_start = row_start + block_x * BYTES_PER_PIXEL;
                    for (channel, sum) in sums.iter_mut().enumerate() {
                        *sum += usize::from(image.rgba8.get(pixel_start + channel).copied().unwrap_or(0));
                    }
                }
            }
            rgba.extend(sums.iter().map(|sum| (sum / block_pixels) as u8));
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([out_width, out_height], &rgba)
}

#[cfg(test)]
#[path = "snapshot_view_tests.rs"]
mod tests;
