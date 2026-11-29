//! Текстура кадра: картинку движка кладём в egui один раз на новое поколение, пиксель в пиксель.

use egui::{ColorImage, Context, TextureHandle, TextureId, TextureOptions};

use crate::engine::api::Picture;

/// Текстура с последней картинкой движка.
#[derive(Default)]
pub(super) struct FrameTexture {
    handle: Option<TextureHandle>,
    /// Поколение картинки, уже лежащей в текстуре.
    generation: Option<u64>,
    /// Размер картинки в пикселях (для показа 1 пиксель = 1 физический).
    size_px: [usize; 2],
    /// Почему картинку нельзя показать (битый размер от движка) — окно покажет текст, а не упадёт.
    problem: Option<String>,
}

impl FrameTexture {
    /// Обновляет текстуру, если пришла новая картинка; та же картинка (то же поколение) ничего не стоит.
    pub(super) fn update(&mut self, ctx: &Context, picture: Option<&Picture>) {
        let Some(picture) = picture else {
            return;
        };
        if self.generation == Some(picture.generation) {
            return;
        }
        self.generation = Some(picture.generation);
        let width = picture.extent.width as usize;
        let height = picture.extent.height as usize;
        let max_side = ctx.input(|input| input.max_texture_side);
        self.problem = picture_problem(width, height, picture.rgba8.len(), max_side);
        if self.problem.is_some() {
            return;
        }
        // Картинка уже в sRGB и непрозрачна: чтение «как есть», без умножения на альфу.
        let image = ColorImage::from_rgba_unmultiplied([width, height], &picture.rgba8);
        self.size_px = [width, height];
        match &mut self.handle {
            Some(handle) => handle.set(image, TextureOptions::NEAREST),
            None => self.handle = Some(ctx.load_texture("isp-lab-frame", image, TextureOptions::NEAREST)),
        }
    }

    /// Идентификатор текстуры для рисования (`None` — картинки ещё нет).
    pub(super) fn id(&self) -> Option<TextureId> {
        self.handle.as_ref().map(TextureHandle::id)
    }

    /// Размер картинки в физических пикселях.
    pub(super) fn size_px(&self) -> [usize; 2] {
        self.size_px
    }

    /// Причина, по которой картинку не показали.
    pub(super) fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }
}

/// Годится ли картинка от движка для текстуры: непустая, помещается в текстуру, байтов ровно RGBA.
fn picture_problem(width: usize, height: usize, byte_count: usize, max_side: usize) -> Option<String> {
    if width == 0 || height == 0 {
        return Some("картинка движка пуста".to_owned());
    }
    if width > max_side || height > max_side {
        return Some(format!(
            "картинка {width}×{height} не помещается в текстуру (предел {max_side} пикселей)"
        ));
    }
    if byte_count != width * height * 4 {
        return Some(format!(
            "картинка {width}×{height}: байтов {byte_count}, ожидалось {}",
            width * height * 4
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn good_picture_has_no_problem() {
        assert_eq!(picture_problem(4, 2, 32, 2048), None);
    }

    #[test]
    fn empty_oversized_and_short_pictures_are_named() {
        assert!(picture_problem(0, 2, 0, 2048).is_some_and(|text| text.contains("пуста")));
        assert!(picture_problem(4096, 2, 4096 * 8, 2048).is_some_and(|text| text.contains("не помещается")));
        let short = picture_problem(4, 2, 31, 2048).expect("байтов не хватает");
        assert!(short.contains("31") && short.contains("32"), "{short}");
    }
}
