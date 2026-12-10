//! Размещение кадра цепочки в картинке кодера при прямой записи: окно внутри выхода цепочки, поворот на 180° и
//! вторая картинка для дубля кадра.
//!
//! Прямая запись пишет каждый пиксель готового кадра в картинку кодера из того же compute-прохода, что и сам ISP.
//! Когда картинка кодера в точности повторяет выход цепочки, этого достаточно. Но у файла бывают случаи, где кадр
//! цепочки и кадр файла различаются БЕЗ масштаба:
//!
//! * QuickTake из `PHOTO`: цепочка выдаёт кадр фото (`4:3` или `1:1`), а в файл идёт центральное окно `16:9`;
//! * переворот камеры внутри файла (тыл ↔ фронталка): кадры новой камеры в файле повёрнуты на 180°.
//!
//! Оба случая — перестановка пикселей (сдвиг окна и поворот), а не пересчёт: пиксель файла равен одному пикселю
//! цепочки. [`EncoderPlacement`] описывает такую перестановку, а шейдер (`video_fused_output.glsl`) применяет её
//! при записи в картинку кодера. Настоящий масштаб (цепочка другого размера, чем окно) этим не выражается.
//!
//! Размещение и признак дубля уходят в шейдер ОДНИМ словом ([`PlacementWord`]) через поле `frame.source_area.w`
//! блока параметров кадра: оно у видео-хвоста свободно, а блок свой у каждого слота кадра, поэтому размещение
//! меняется от кадра к кадру без пересборки пайплайнов.

use ash::vk;
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::video_encoder_target::EncoderDirectImage;

use crate::quality::QualityError;

/// Предел координаты начала окна, помещающийся в слово размещения (15 бит).
const ORIGIN_FIELD_MAX: u32 = (1 << ORIGIN_FIELD_BITS) - 1;
/// Ширина поля координаты начала окна в слове размещения, бит.
const ORIGIN_FIELD_BITS: u32 = 15;
/// Бит «окно повёрнуто на 180°» в слове размещения.
const TURN_BIT: u32 = 1 << 30;
/// Бит «писать ещё и вторую картинку кодера (дубль)» в слове размещения.
const DUPLICATE_BIT: u32 = 1 << 31;

/// Поворот окна кадра при записи в картинку кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlacementTurn {
    /// Без поворота.
    #[default]
    None,
    /// Поворот на 180° (кадр камеры, перевёрнутой относительно начала файла: тыл `90°` ↔ фронталка `270°`).
    HalfTurn,
}

/// Куда в картинке кодера ложится окно кадра цепочки.
///
/// Окно — прямоугольник выхода цепочки с левым верхним углом `window_origin` и размером картинки кодера; пиксели
/// вне окна в кодер не пишутся. Поворот действует внутри окна. Результат равен прежнему проходу переноса с
/// тем же окном чтения (`SourceWindow`) при совпадении пикселей один к одному.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EncoderPlacement {
    /// Левый верхний угол окна в координатах выхода цепочки (пиксели).
    pub window_origin: vk::Offset2D,
    /// Поворот окна.
    pub turn: PlacementTurn,
}

impl EncoderPlacement {
    /// Окно совпадает со всем выходом цепочки и не повёрнуто (кадр файла = кадр цепочки).
    pub const WHOLE_FRAME: Self = Self {
        window_origin: vk::Offset2D { x: 0, y: 0 },
        turn: PlacementTurn::None,
    };

    /// Проверяет, что окно размера `window` с этим началом целиком лежит внутри выхода цепочки `chain`.
    pub(super) fn check_window_fits(self, window: vk::Extent2D, chain: vk::Extent2D) -> Result<(), QualityError> {
        let origin_x = u32::try_from(self.window_origin.x).ok();
        let origin_y = u32::try_from(self.window_origin.y).ok();
        let fits = match (origin_x, origin_y) {
            (Some(x), Some(y)) => {
                x <= ORIGIN_FIELD_MAX
                    && y <= ORIGIN_FIELD_MAX
                    && u64::from(x) + u64::from(window.width) <= u64::from(chain.width)
                    && u64::from(y) + u64::from(window.height) <= u64::from(chain.height)
            }
            _ => false,
        };
        if fits {
            return Ok(());
        }
        Err(QualityError::InvalidInput {
            what: format!(
                "video_fast_isp: окно кодера {}×{} с началом ({}, {}) не помещается в выход цепочки {}×{}",
                window.width, window.height, self.window_origin.x, self.window_origin.y, chain.width, chain.height
            ),
        })
    }
}

/// Пишется ли в этом проходе ещё и вторая картинка кодера (дубль кадра с другой отметкой времени).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DuplicateWrite {
    /// Только основная картинка.
    NotRequested,
    /// Те же пиксели пишутся и во вторую картинку.
    Requested,
}

/// Слово размещения для шейдера: начало окна по `x` (биты 0–14), по `y` (15–29), поворот (30), дубль (31).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlacementWord(pub u32);

impl PlacementWord {
    /// Собирает слово; координаты начала должны быть проверены [`EncoderPlacement::check_window_fits`].
    pub(super) fn pack(placement: EncoderPlacement, duplicate: DuplicateWrite) -> Self {
        let origin_x = u32::try_from(placement.window_origin.x).unwrap_or(0) & ORIGIN_FIELD_MAX;
        let origin_y = u32::try_from(placement.window_origin.y).unwrap_or(0) & ORIGIN_FIELD_MAX;
        let mut word = origin_x | (origin_y << ORIGIN_FIELD_BITS);
        if placement.turn == PlacementTurn::HalfTurn {
            word |= TURN_BIT;
        }
        if duplicate == DuplicateWrite::Requested {
            word |= DUPLICATE_BIT;
        }
        Self(word)
    }
}

/// Нужна ли этому шагу собственная полноразмерная картинка цепочки, когда превью прямых шагов половинное.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FullPictureRequest {
    /// Как решено при создании: при половинном превью пишется только оно (полноразмерная картинка — с прошлого кадра).
    #[default]
    NotRequested,
    /// Кадр пишет и половинное превью НЕ нужно, а собственная полноразмерная картинка — нужна (фото во время записи:
    /// файл фото берёт полный кадр этого же шага). Работает на отдельном наборе пайплайнов, собранном заранее.
    Requested,
}

/// Куда проход видео-ISP пишет кадр в картинку кодера: основная картинка, размещение и (необязательно) дубль.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectEncoderWrite {
    /// Основная картинка кодера (метка времени кадра).
    pub image: EncoderDirectImage,
    /// Куда в ней ложится окно кадра цепочки.
    pub placement: EncoderPlacement,
    /// Вторая картинка кодера того же размера: те же пиксели, другая отметка времени (дубль кадра фронталки).
    pub duplicate: Option<EncoderDirectImage>,
    /// Нужна ли шагу собственная полноразмерная картинка (при половинном превью прямых шагов).
    pub full_picture: FullPictureRequest,
}

impl DirectEncoderWrite {
    /// Кадр целиком, без поворота и без дубля.
    pub fn whole_frame(image: EncoderDirectImage) -> Self {
        Self {
            image,
            placement: EncoderPlacement::WHOLE_FRAME,
            duplicate: None,
            full_picture: FullPictureRequest::NotRequested,
        }
    }

    /// Привязки картинок кодера для шейдера: основная и дубль. Без дубля вторая привязка указывает на ту же картинку:
    /// шейдер её не читает и не пишет (признак дубля в слове размещения сброшен), но дескриптор остаётся валидным.
    pub(super) fn storage_bindings(&self) -> EncoderBindings {
        EncoderBindings {
            main: self.image.storage_binding(),
            duplicate: self.duplicate.unwrap_or(self.image).storage_binding(),
        }
    }

    /// Картинки, которые пишет проход (для барьеров раскладки): основная и, если есть, дубль.
    pub(super) fn images(&self) -> impl Iterator<Item = EncoderDirectImage> {
        std::iter::once(self.image).chain(self.duplicate)
    }

    /// Слово размещения для шейдера.
    pub(super) fn placement_word(&self) -> PlacementWord {
        let duplicate = if self.duplicate.is_some() {
            DuplicateWrite::Requested
        } else {
            DuplicateWrite::NotRequested
        };
        PlacementWord::pack(self.placement, duplicate)
    }
}

/// Привязки двух картинок кодера, которые видит шейдер прямого варианта (две подряд идущие записи в конце списка).
#[derive(Clone)]
pub(super) struct EncoderBindings {
    /// Основная картинка.
    pub(super) main: DescriptorResource,
    /// Картинка дубля (или та же основная, если дубль не запрошен).
    pub(super) duplicate: DescriptorResource,
}

impl From<EncoderDirectImage> for DirectEncoderWrite {
    fn from(image: EncoderDirectImage) -> Self {
        Self::whole_frame(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extent(width: u32, height: u32) -> vk::Extent2D {
        vk::Extent2D { width, height }
    }

    #[test]
    fn the_word_carries_origin_turn_and_duplicate_in_separate_bits() {
        let placement = EncoderPlacement {
            window_origin: vk::Offset2D { x: 5, y: 840 },
            turn: PlacementTurn::HalfTurn,
        };
        let word = PlacementWord::pack(placement, DuplicateWrite::Requested).0;
        assert_eq!(word & ORIGIN_FIELD_MAX, 5);
        assert_eq!((word >> ORIGIN_FIELD_BITS) & ORIGIN_FIELD_MAX, 840);
        assert_ne!(word & TURN_BIT, 0);
        assert_ne!(word & DUPLICATE_BIT, 0);

        let plain = PlacementWord::pack(EncoderPlacement::WHOLE_FRAME, DuplicateWrite::NotRequested).0;
        assert_eq!(
            plain, 0,
            "кадр целиком без поворота и дубля — нулевое слово (прежняя запись)"
        );
    }

    #[test]
    fn a_window_must_lie_inside_the_chain_output() {
        let chain = extent(3840, 2880);
        let window = extent(3840, 2160);
        let centered = EncoderPlacement {
            window_origin: vk::Offset2D { x: 0, y: 360 },
            turn: PlacementTurn::None,
        };
        assert!(centered.check_window_fits(window, chain).is_ok());
        let too_low = EncoderPlacement {
            window_origin: vk::Offset2D { x: 0, y: 721 },
            turn: PlacementTurn::None,
        };
        assert!(too_low.check_window_fits(window, chain).is_err());
        let negative = EncoderPlacement {
            window_origin: vk::Offset2D { x: -2, y: 0 },
            turn: PlacementTurn::None,
        };
        assert!(negative.check_window_fits(window, chain).is_err());
    }

    #[test]
    fn a_window_origin_beyond_the_word_field_is_refused_instead_of_wrapping() {
        let chain = extent(60_000, 60_000);
        let far = EncoderPlacement {
            window_origin: vk::Offset2D {
                x: i32::try_from(ORIGIN_FIELD_MAX + 1).unwrap_or(i32::MAX),
                y: 0,
            },
            turn: PlacementTurn::None,
        };
        assert!(far.check_window_fits(extent(16, 16), chain).is_err());
    }
}
