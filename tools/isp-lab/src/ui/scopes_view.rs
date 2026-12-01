//! Приборы продукта в нижней панели: гистограмма и waveform рядом, выбор стороны, по которой они считаются.
//!
//! Картинки приборов считает движок (тот же код, что в продукте, `gpu::stand_scopes`); окно только кладёт их в
//! текстуры и рисует. Выбор стороны уходит движку через [`UiState::set_scopes`].

use egui::{ColorImage, ComboBox, Context, RichText, TextureHandle, TextureOptions, Ui, Vec2};

use crate::engine::api::{ScopesTarget, SideSource};
use crate::gpu::stand_scopes::{SCOPE_PICTURE_HEIGHT, SCOPE_PICTURE_WIDTH, ScopePictures};

use super::state::UiState;

/// Высота картинки прибора в окне, точки.
const SCOPE_HEIGHT_POINTS: f32 = 170.0;
/// Подпись пункта «приборы выключены».
const OFF_LABEL: &str = "выключены";

/// Текстуры приборов.
#[derive(Default)]
pub(super) struct ScopesTextures {
    histogram: Option<TextureHandle>,
    waveform: Option<TextureHandle>,
    /// Поколение картинок, уже лежащих в текстурах.
    generation: Option<u64>,
}

impl ScopesTextures {
    /// Обновляет текстуры, если пришли новые картинки приборов; их исчезновение (приборы выключены) убирает текстуры.
    pub(super) fn update(&mut self, ctx: &Context, pictures: Option<&ScopePictures>) {
        let Some(pictures) = pictures else {
            self.histogram = None;
            self.waveform = None;
            self.generation = None;
            return;
        };
        if self.generation == Some(pictures.histogram.generation) {
            return;
        }
        self.generation = Some(pictures.histogram.generation);
        upload(ctx, &mut self.histogram, "isp-lab-histogram", &pictures.histogram);
        upload(ctx, &mut self.waveform, "isp-lab-waveform", &pictures.waveform);
    }
}

/// Кладёт картинку в текстуру (создаёт её или обновляет); прямая альфа приборов — без умножения на альфу.
fn upload(ctx: &Context, handle: &mut Option<TextureHandle>, name: &str, picture: &crate::engine::api::Picture) {
    let size = [picture.extent.width as usize, picture.extent.height as usize];
    if picture.rgba8.len() != size[0] * size[1] * 4 {
        return;
    }
    let image = ColorImage::from_rgba_unmultiplied(size, &picture.rgba8);
    match handle {
        Some(handle) => handle.set(image, TextureOptions::LINEAR),
        None => *handle = Some(ctx.load_texture(name, image, TextureOptions::LINEAR)),
    }
}

/// Показывает приборы под кадром.
pub(super) fn show(ui: &mut Ui, state: &mut UiState, textures: &ScopesTextures) {
    ui.separator();
    ui.horizontal(|ui| {
        ui.label("Приборы по:");
        let mut target = state.scopes;
        ComboBox::from_id_salt("scopes_target")
            .selected_text(target_label(target))
            .show_ui(ui, |ui| {
                for candidate in TARGETS {
                    ui.selectable_value(&mut target, candidate, target_label(candidate));
                }
            })
            .response
            .on_hover_text(
                "Гистограмма и waveform — тем же кодом, что в продукте, по выходу выбранной стороны (после тона и вида).",
            );
        state.set_scopes(target);
    });
    if state.scopes == ScopesTarget::Off {
        ui.label(RichText::new("приборы выключены").weak());
        return;
    }
    let Some(histogram) = textures.histogram.as_ref() else {
        ui.label(RichText::new("приборы появятся с первым кадром качественного пути").weak());
        return;
    };
    let width = SCOPE_HEIGHT_POINTS * SCOPE_PICTURE_WIDTH as f32 / SCOPE_PICTURE_HEIGHT as f32;
    let size = Vec2::new(width, SCOPE_HEIGHT_POINTS);
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label("Гистограмма");
            ui.image((histogram.id(), size));
        });
        if let Some(waveform) = textures.waveform.as_ref() {
            ui.vertical(|ui| {
                ui.label("Waveform");
                ui.image((waveform.id(), size));
            });
        }
    });
}

/// Варианты выбора стороны.
const TARGETS: [ScopesTarget; 4] = [
    ScopesTarget::Side(SideSource::SetA),
    ScopesTarget::Side(SideSource::SetB),
    ScopesTarget::Side(SideSource::Product),
    ScopesTarget::Off,
];

/// Подпись варианта выбора.
pub(super) fn target_label(target: ScopesTarget) -> &'static str {
    match target {
        ScopesTarget::Off => OFF_LABEL,
        ScopesTarget::Side(SideSource::SetA) => "набор A",
        ScopesTarget::Side(SideSource::SetB) => "набор B",
        ScopesTarget::Side(SideSource::Product) => "продукт (до)",
        ScopesTarget::Side(SideSource::Removed(_)) => "набор (убрано)",
        ScopesTarget::Side(SideSource::Alignment(_)) => "совмещение",
        ScopesTarget::Side(SideSource::CountMap(_)) => "набор (сложилось)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_choice_has_its_own_russian_label() {
        let labels: Vec<&str> = TARGETS.iter().map(|target| target_label(*target)).collect();
        assert_eq!(labels, ["набор A", "набор B", "продукт (до)", "выключены"]);
    }
}
