//! [`SourceWindow`] — какую часть картинки-источника показать и как: содержимое в левом верхнем
//! прямоугольнике картинки, зеркало по горизонтали и увеличение вокруг центра содержимого.
//!
//! # Зачем (сессия 13)
//! * **Зум без пересоздания картинок.** Выход ISP живёт в картинке постоянной ёмкости (кадр при
//!   зуме 1×), а реальное содержимое кадра при большем зуме меньше и лежит в левом верхнем
//!   прямоугольнике. Компоновщик и подложка стекла обязаны читать ТОЛЬКО этот прямоугольник — иначе на
//!   экран попали бы остатки прежнего (более широкого) кадра.
//! * **Зеркало превью фронтальной камеры.** Зеркало делается здесь, а не через `SurfaceTransform`:
//!   тот описывает поворот дисплея, и компоновщик отвергает его зеркальные варианты.
//! * **Увеличение удержанного кадра** (решение 112): пока палец крутит колесо во время смены объектива,
//!   удержанная картинка масштабируется вокруг центра. Не меньше 1 — чёрных полей не бывает.
//!
//! Окно — чистые данные: одна и та же [`TexelMapping`] кладётся в push-константы компоновщика, первой
//! ступени пирамиды размытия и шейдера стекла, а [`TexelMapping::texel_at`] — её CPU-эталон для тестов.
//!
//! # Формула
//! Для точки назначения `relative ∈ [0, 1)²` (доля прямоугольника, уже без зеркала):
//! `texel = origin + relative · step`, затем зажим в `[0.5, content − 0.5]` по каждой оси. Зажим на
//! полтекселя внутрь не даёт билинейной выборке на краю содержимого подмешать соседние (чужие) текселя
//! картинки ёмкости. Картинка без зума, зеркала и увеличения даёт `origin = 0`, `step = content`.

use ash::vk;

use crate::display_roll::DisplayRoll;
use crate::error::GpuError;

/// Зеркалить ли картинку по горизонтали (на экране, после всех поворотов).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HorizontalMirror {
    /// Как есть.
    #[default]
    Off,
    /// Слева направо наоборот.
    On,
}

/// Поворот содержимого источника по часовой стрелке, чтобы поставить его прямо для показа
/// (например, альбомный выход [`VideoOutputImage`] для вертикального дисплея).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceRotation {
    #[default]
    Identity,
    Rotate90Cw,
    Rotate180,
    Rotate270Cw,
}

impl SourceRotation {
    /// Число четвертей оборота по часовой стрелке (`0..=3`).
    pub const fn quarter_turns(self) -> u32 {
        match self {
            Self::Identity => 0,
            Self::Rotate90Cw => 1,
            Self::Rotate180 => 2,
            Self::Rotate270Cw => 3,
        }
    }

    /// Меняет ли поворот ширину и высоту местами (`90°` или `270°`).
    pub const fn swaps_axes(self) -> bool {
        matches!(self, Self::Rotate90Cw | Self::Rotate270Cw)
    }
}

/// Окно чтения картинки-источника (см. модуль).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SourceWindow {
    /// Размер содержимого (левый верхний прямоугольник картинки), текселей.
    content: vk::Extent2D,
    mirror: HorizontalMirror,
    /// Поворот по часовой стрелке при чтении содержимого.
    rotation: SourceRotation,
    /// Увеличение вокруг центра содержимого, ≥ 1.
    magnification: f32,
    /// Доли видимой области `[x, y]` в `(0..=1]` в координатах буфера-источника (aspect-fill подрезка).
    aspect_scale: [f32; 2],
    /// Поворот ПОКАЗА вокруг центра прямоугольника назначения («окно в мир», см. [`crate::display_roll`]).
    /// Читает только компоновщик экрана; кодер, подложка стекла и приборы окно без поворота собирают сами.
    display_roll: Option<DisplayRoll>,
}

/// Окно, переведённое в числа для шейдера: `texel = origin + relative · step`, затем зажим по `content`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TexelMapping {
    /// Текселя источника в точке `relative = (0, 0)`.
    pub origin: [f32; 2],
    /// Приращение текселей на единицу `relative` (отрицательное по x при зеркале).
    pub step: [f32; 2],
    /// Размер содержимого, текселей: зажим выборки в `[0.5, content − 0.5]`.
    pub content: [f32; 2],
}

impl SourceWindow {
    /// Вся картинка `extent` целиком, без зеркала и увеличения.
    pub fn full(extent: vk::Extent2D) -> Self {
        Self::of_content(extent)
    }

    /// Содержимое размера `content` в левом верхнем углу картинки (ёмкость может быть больше).
    pub fn of_content(content: vk::Extent2D) -> Self {
        Self {
            content,
            mirror: HorizontalMirror::Off,
            rotation: SourceRotation::Identity,
            magnification: 1.0,
            aspect_scale: [1.0, 1.0],
            display_roll: None,
        }
    }

    /// То же окно с зеркалом.
    pub fn with_mirror(mut self, mirror: HorizontalMirror) -> Self {
        self.mirror = mirror;
        self
    }

    /// То же окно с поворотом содержимого по часовой стрелке (до зеркала на экране).
    pub fn with_rotation(mut self, rotation: SourceRotation) -> Self {
        self.rotation = rotation;
        self
    }

    /// То же окно с увеличением вокруг центра. Меньше 1 или не число — отказ (чёрные поля недопустимы).
    pub fn with_magnification(mut self, magnification: f32) -> Result<Self, GpuError> {
        if !(magnification.is_finite() && magnification >= 1.0) {
            return Err(GpuError::InvalidArgument {
                what: format!("увеличение окна источника {magnification}: нужно конечное число не меньше 1"),
            });
        }
        self.magnification = magnification;
        Ok(self)
    }

    /// То же окно с поворотом показа на `roll`. Нулевой угол ([`DisplayRoll::is_identity`]) поворота не задаёт:
    /// окно остаётся таким же, как без него (шейдер ветку поворота пропускает).
    pub fn with_display_roll(mut self, roll: DisplayRoll) -> Self {
        self.display_roll = if roll.is_identity() { None } else { Some(roll) };
        self
    }

    /// То же окно без поворота показа (кодер, Dual-Cam, удержанный кадр).
    pub fn without_display_roll(mut self) -> Self {
        self.display_roll = None;
        self
    }

    /// Центральная подрезка под целевые пропорции `target_width × target_height` в пространстве
    /// уже повёрнутого кадра (`upright_content`), чтобы картинка заполняла карточку без растягивания.
    pub fn crop_to_aspect_fill(mut self, target_width: u32, target_height: u32) -> Self {
        if target_width == 0 || target_height == 0 || self.content.width == 0 || self.content.height == 0 {
            return self;
        }
        let upright = self.upright_content();
        let src_aspect = upright.width as f32 / upright.height as f32;
        let dst_aspect = target_width as f32 / target_height as f32;
        if !src_aspect.is_finite() || !dst_aspect.is_finite() || src_aspect <= 0.0 || dst_aspect <= 0.0 {
            return self;
        }
        // Коэффициенты уменьшения в повёрнутом пространстве `(uw, uh)`.
        let (scale_u, scale_v) = if src_aspect > dst_aspect {
            (dst_aspect / src_aspect, 1.0)
        } else if src_aspect < dst_aspect {
            (1.0, src_aspect / dst_aspect)
        } else {
            (1.0, 1.0)
        };
        let (buf_x, buf_y) = if self.rotation.swaps_axes() {
            (scale_v, scale_u)
        } else {
            (scale_u, scale_v)
        };
        self.aspect_scale = [
            (self.aspect_scale[0] * buf_x).clamp(0.01, 1.0),
            (self.aspect_scale[1] * buf_y).clamp(0.01, 1.0),
        ];
        self
    }

    /// Размер содержимого в координатах буфера-источника (без учёта `rotation`).
    pub fn content(&self) -> vk::Extent2D {
        self.content
    }

    /// Размер содержимого после поворота (`rotation`), для расчёта прямоугольника на экране.
    pub fn upright_content(&self) -> vk::Extent2D {
        if self.rotation.swaps_axes() {
            vk::Extent2D {
                width: self.content.height,
                height: self.content.width,
            }
        } else {
            self.content
        }
    }

    /// Поворот источника.
    pub fn rotation(&self) -> SourceRotation {
        self.rotation
    }

    /// Зеркало.
    pub fn mirror(&self) -> HorizontalMirror {
        self.mirror
    }

    /// Увеличение вокруг центра (≥ 1).
    pub fn magnification(&self) -> f32 {
        self.magnification
    }

    /// Поворот показа (`None` — без поворота).
    pub fn display_roll(&self) -> Option<DisplayRoll> {
        self.display_roll
    }

    /// Окно годится для картинки размера `image`: содержимое непусто и не больше картинки.
    pub fn validate_within(&self, image: vk::Extent2D) -> Result<(), GpuError> {
        if self.content.width == 0 || self.content.height == 0 {
            return Err(GpuError::InvalidArgument {
                what: format!("пустое содержимое окна источника {:?}", self.content),
            });
        }
        if self.content.width > image.width || self.content.height > image.height {
            return Err(GpuError::InvalidArgument {
                what: format!("содержимое {:?} больше картинки {image:?}", self.content),
            });
        }
        Ok(())
    }

    /// Окно в числах для шейдера (без учёта `SourceRotation`; для компоновщика с поворотом используйте
    /// [`Self::compositor_mapping`]).
    pub fn mapping(&self) -> TexelMapping {
        let content = [self.content.width as f32, self.content.height as f32];
        // Видимая часть содержимого при увеличении `m` — центральная 1/m его размера (плюс подрезка aspect-fill).
        let visible = [
            (content[0] / self.magnification) * self.aspect_scale[0],
            (content[1] / self.magnification) * self.aspect_scale[1],
        ];
        let first = [(content[0] - visible[0]) / 2.0, (content[1] - visible[1]) / 2.0];
        let (origin_x, step_x) = match self.mirror {
            HorizontalMirror::Off => (first[0], visible[0]),
            // Зеркало: правый край видимой части — в левом краю назначения, шаг отрицательный.
            HorizontalMirror::On => (first[0] + visible[0], -visible[0]),
        };
        TexelMapping {
            origin: [origin_x, first[1]],
            step: [step_x, visible[1]],
            content,
        }
    }

    /// Пара `(mapping, source_flags)` для [`crate::compositor::ImageCompositor`].
    ///
    /// При `Identity` возвращает `source_flags = 0` и точную раскладку [`Self::mapping`];
    /// при повороте биты `0..2` задают четверти по часовой стрелке (`1..3`), бит `2` — горизонтальное
    /// зеркало уже в прямом (повёрнутом) пространстве.
    pub fn compositor_mapping(&self) -> (TexelMapping, u32) {
        if self.rotation == SourceRotation::Identity {
            return (self.mapping(), 0);
        }
        let unmirrored = Self {
            mirror: HorizontalMirror::Off,
            ..*self
        };
        let mirror_bit = if self.mirror == HorizontalMirror::On { 4 } else { 0 };
        (unmirrored.mapping(), self.rotation.quarter_turns() | mirror_bit)
    }
}

impl TexelMapping {
    /// CPU-эталон шейдера: текселя источника (непрерывные координаты, центр первого текселя — 0.5)
    /// для точки назначения `relative`.
    pub fn texel_at(&self, relative: [f32; 2]) -> [f32; 2] {
        self.texel_at_with_flags(relative, 0)
    }

    /// CPU-эталон компоновщика с учётом `source_flags` поворота и зеркала из [`SourceWindow::compositor_mapping`].
    pub fn texel_at_with_flags(&self, relative: [f32; 2], source_flags: u32) -> [f32; 2] {
        let mut r = relative;
        if (source_flags & 4) != 0 {
            r[0] = 1.0 - r[0];
        }
        let rotated = match source_flags & 3 {
            1 => [r[1], 1.0 - r[0]],
            2 => [1.0 - r[0], 1.0 - r[1]],
            3 => [1.0 - r[1], r[0]],
            _ => r,
        };
        let raw = [
            self.origin[0] + rotated[0] * self.step[0],
            self.origin[1] + rotated[1] * self.step[1],
        ];
        [0, 1].map(|axis| raw[axis].clamp(0.5, (self.content[axis] - 0.5).max(0.5)))
    }

    /// Шесть чисел для push-констант: `origin.xy, step.xy`, затем `content.xy`.
    pub fn to_floats(&self) -> [f32; 6] {
        [
            self.origin[0],
            self.origin[1],
            self.step[0],
            self.step[1],
            self.content[0],
            self.content[1],
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extent(width: u32, height: u32) -> vk::Extent2D {
        vk::Extent2D { width, height }
    }

    #[test]
    fn plain_window_maps_the_whole_content_one_to_one() {
        let mapping = SourceWindow::of_content(extent(8, 4)).mapping();
        assert_eq!(mapping.origin, [0.0, 0.0]);
        assert_eq!(mapping.step, [8.0, 4.0]);
        assert_eq!(mapping.texel_at([0.5, 0.5]), [4.0, 2.0]);
    }

    #[test]
    fn mirror_reverses_only_the_horizontal_axis() {
        let mapping = SourceWindow::of_content(extent(8, 4))
            .with_mirror(HorizontalMirror::On)
            .mapping();
        // Левый край назначения читает правый край содержимого (с зажимом на полтекселя внутрь).
        assert_eq!(mapping.texel_at([0.0, 0.0]), [7.5, 0.5]);
        assert_eq!(mapping.texel_at([1.0, 1.0]), [0.5, 3.5]);
        assert_eq!(mapping.texel_at([0.25, 0.5]), [6.0, 2.0]);
    }

    #[test]
    fn magnification_keeps_the_centre_and_never_leaves_the_content() {
        let window = SourceWindow::of_content(extent(8, 4)).with_magnification(2.0).unwrap();
        let mapping = window.mapping();
        assert_eq!(mapping.origin, [2.0, 1.0], "видна центральная половина");
        assert_eq!(mapping.step, [4.0, 2.0]);
        assert_eq!(mapping.texel_at([0.5, 0.5]), [4.0, 2.0], "центр остался центром");
        for relative in [[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0]] {
            let texel = mapping.texel_at(relative);
            assert!(
                (0.5..=7.5).contains(&texel[0]) && (0.5..=3.5).contains(&texel[1]),
                "{texel:?}"
            );
        }
    }

    #[test]
    fn edge_texels_are_clamped_half_a_texel_inside_the_content() {
        // Ёмкость картинки больше содержимого: за краем содержимого лежат чужие текселя.
        let mapping = SourceWindow::of_content(extent(4, 4)).mapping();
        assert_eq!(mapping.texel_at([1.0, 1.0]), [3.5, 3.5]);
        assert_eq!(mapping.texel_at([0.0, 0.0]), [0.5, 0.5]);
    }

    #[test]
    fn invalid_magnification_and_oversized_content_are_rejected() {
        let window = SourceWindow::of_content(extent(8, 4));
        for bad in [0.99, 0.0, f32::NAN, f32::INFINITY, -2.0] {
            assert!(window.with_magnification(bad).is_err(), "{bad}");
        }
        assert!(window.validate_within(extent(8, 4)).is_ok());
        assert!(window.validate_within(extent(16, 8)).is_ok());
        assert!(
            window.validate_within(extent(7, 4)).is_err(),
            "содержимое шире картинки"
        );
        assert!(
            SourceWindow::of_content(extent(0, 4))
                .validate_within(extent(8, 4))
                .is_err()
        );
    }

    #[test]
    fn source_rotation_and_mirror_map_upright_corners_correctly() {
        let win = SourceWindow::of_content(extent(16, 8)).with_rotation(SourceRotation::Rotate90Cw);
        assert_eq!(win.content(), extent(16, 8));
        assert_eq!(win.upright_content(), extent(8, 16));
        let (mapping, flags) = win.compositor_mapping();
        assert_eq!(flags, 1);
        // 90 CW: верхний левый угол прямого изображения читает нижний левый угол сенсора (0, 8 -> 0.5, 7.5).
        assert_eq!(mapping.texel_at_with_flags([0.0, 0.0], flags), [0.5, 7.5]);
        assert_eq!(mapping.texel_at_with_flags([1.0, 0.0], flags), [0.5, 0.5]);

        let mirrored = win.with_mirror(HorizontalMirror::On);
        let (m_map, m_flags) = mirrored.compositor_mapping();
        assert_eq!(m_flags, 1 | 4);
        assert_eq!(m_map.texel_at_with_flags([0.0, 0.0], m_flags), [0.5, 0.5]);
        assert_eq!(m_map.texel_at_with_flags([1.0, 0.0], m_flags), [0.5, 7.5]);
    }

    #[test]
    fn display_roll_is_kept_apart_from_the_source_mapping_and_can_be_dropped() {
        let plain = SourceWindow::of_content(extent(16, 8)).with_mirror(HorizontalMirror::On);
        assert_eq!(plain.display_roll(), None);
        let roll = DisplayRoll::new(0.3).unwrap();
        let rolled = plain.with_display_roll(roll);
        assert_eq!(rolled.display_roll(), Some(roll));
        // Поворот показа не меняет ни числа окна, ни размер содержимого, ни флаги источника.
        assert_eq!(rolled.compositor_mapping(), plain.compositor_mapping());
        assert_eq!(rolled.upright_content(), plain.upright_content());
        // Снятие возвращает окно, равное исходному (кодер собирается именно так).
        assert_eq!(rolled.without_display_roll(), plain);
        // Нулевой угол поворотом не считается: окно равно исходному, а не «с нулевым поворотом».
        let zero = plain.with_display_roll(DisplayRoll::new(0.0).unwrap());
        assert_eq!(zero.display_roll(), None);
        assert_eq!(zero, plain);
        // Поворот нового угла заменяет прежний, а подрезка aspect-fill его не трогает.
        let replaced = rolled.with_display_roll(DisplayRoll::new(-0.2).unwrap());
        assert_eq!(replaced.display_roll().map(DisplayRoll::clockwise_rad), Some(-0.2));
        assert_eq!(
            replaced.crop_to_aspect_fill(4, 4).display_roll(),
            replaced.display_roll()
        );
    }

    #[test]
    fn crop_to_aspect_fill_crops_center_without_stretching_across_rotations() {
        // 4:3 буфер `160×120` при повороте `Rotate270Cw` даёт прямой `120×160` (`3:4`).
        // В карточку `9:16` (`90×160`) должна подрезаться ширина прямого пространства (= ось Y буфера) до 90/120 = 0.75.
        let win_9_16 = SourceWindow::of_content(extent(160, 120))
            .with_rotation(SourceRotation::Rotate270Cw)
            .crop_to_aspect_fill(90, 160);
        let (m, flags) = win_9_16.compositor_mapping();
        assert!(
            (m.step[0] - 160.0).abs() < 1e-4,
            "полная высота прямого пространства (ось X буфера)"
        );
        assert!(
            (m.step[1] - 90.0).abs() < 1e-4,
            "подрезанная ширина (ось Y буфера 120 -> 90): {}",
            m.step[1]
        );
        assert!(
            (m.origin[1] - 15.0).abs() < 1e-4,
            "центрированный отступ по Y: {}",
            m.origin[1]
        );
        assert_eq!(flags, 3);

        // 16:9 буфер `160×90` с поворотом `Identity` в карточку `3:4`? В альбомной ориентации `4:3` (`120×90`) -> режет X.
        let win_4_3 = SourceWindow::of_content(extent(160, 90))
            .with_rotation(SourceRotation::Identity)
            .crop_to_aspect_fill(120, 90);
        let m2 = win_4_3.mapping();
        assert!((m2.step[0] - 120.0).abs() < 1e-4, "step.x={}", m2.step[0]);
        assert!((m2.origin[0] - 20.0).abs() < 1e-4, "origin.x={}", m2.origin[0]);
        assert!((m2.step[1] - 90.0).abs() < 1e-4, "step.y={}", m2.step[1]);
    }
}
