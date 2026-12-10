//! Сквозные GPU-тесты размещения кадра в картинке кодера при прямой записи видео-ISP: окно внутри выхода цепочки
//! (вырезка QuickTake из `PHOTO`), поворот окна на 180° (переворот камеры внутри файла) и вторая картинка для дубля.
//!
//! Эталон — выход цепочки, прочитанный с видеокарты, и формула прежнего прохода переноса: пиксель файла `j` равен
//! пикселю цепочки `window_origin + R(j)`, где `R` — тождество или поворот окна на 180°. Что доказываем:
//! 1. **10 бит побитово**: окно с чётным и нечётным началом, без поворота и с поворотом.
//! 2. **8 бит**: то же, в пределах одного округления (как у прямой записи без размещения).
//! 3. **Дубль** побитово равен основной картинке и пишется только по запросу.
//! 4. **Отказы явные**: окно за пределами цепочки — ошибка, выход цепочки не тронут.
//! 5. VVL: 0 ошибок.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod saturation_support;
mod video_direct_support;

use ash::vk;
use isp_model::demosaic::DemosaicMethod;
use isp_model::image::DisplayGamut;
use isp_vulkan::quality::QualityError;
use isp_vulkan::video::{
    DirectEncoderWrite, EncoderPlacement, FullPictureRequest, PlacementTurn, VideoEncoderOutput,
    VideoEncoderWriteSupport, VideoTailColorMode,
};
use saturation_support::quality_params;
use saturation_support::viewfinder_support::{assert_no_validation_errors, gpu_context_or_skip};
use video_direct_support::{EncoderTarget, Frame, chain_codes, synthetic_raw, target_extent};

/// Окно кодера внутри выхода цепочки `128×72`: на 24 строки ниже верха, чётное и нечётное начало проверяются
/// отдельными случаями.
const WINDOW: vk::Extent2D = vk::Extent2D { width: 128, height: 48 };

fn placement(origin_y: i32, turn: PlacementTurn) -> EncoderPlacement {
    EncoderPlacement {
        window_origin: vk::Offset2D { x: 0, y: origin_y },
        turn,
    }
}

/// Что должно лежать в картинке кодера: пиксели окна цепочки, при повороте — окно повёрнуто на 180° внутри себя.
fn expected_window(chain: &[[u32; 4]], chain_extent: vk::Extent2D, placement: EncoderPlacement) -> Vec<[u32; 4]> {
    let origin_x = placement.window_origin.x as u32;
    let origin_y = placement.window_origin.y as u32;
    let mut window = Vec::with_capacity((WINDOW.width * WINDOW.height) as usize);
    for y in 0..WINDOW.height {
        for x in 0..WINDOW.width {
            let (local_x, local_y) = match placement.turn {
                PlacementTurn::None => (x, y),
                PlacementTurn::HalfTurn => (WINDOW.width - 1 - x, WINDOW.height - 1 - y),
            };
            let index = ((origin_y + local_y) * chain_extent.width + origin_x + local_x) as usize;
            window.push(chain[index]);
        }
    }
    window
}

fn lut_params() -> isp_model::params::IspParams {
    let mut params = quality_params(DisplayGamut::Srgb);
    params.demosaic = DemosaicMethod::Preview;
    params
}

#[test]
fn ten_bit_window_and_half_turn_are_bit_identical_to_the_chain_pixels_moved_into_place() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let params = lut_params();
    let chain_extent = target_extent(false);
    let frame = Frame {
        context: &context,
        raw: &raw,
        params: &params,
        warp: None,
        color_mode: VideoTailColorMode::DualLut65,
    };
    // Начало 24 (чётное, центр), 11 (нечётное: ячейки 2×2 цепочки делятся окном пополам) и 0 (окно у края).
    for origin_y in [24, 11, 0] {
        for turn in [PlacementTurn::None, PlacementTurn::HalfTurn] {
            let Some(target) = EncoderTarget::ten_bit(&context, WINDOW) else {
                return;
            };
            let placed = placement(origin_y, turn);
            let video = frame
                .record(
                    VideoEncoderWriteSupport::Direct,
                    VideoEncoderOutput::DirectImage(DirectEncoderWrite {
                        placement: placed,
                        ..target.direct_image().into()
                    }),
                )
                .unwrap();
            let chain = chain_codes(&video);
            assert!(
                chain.iter().any(|pixel| pixel[..3].iter().any(|&code| code > 0)),
                "кадр цепочки не чёрный (иначе сравнение ничего не доказывает)"
            );
            assert_eq!(
                target.read_codes(&context),
                expected_window(&chain, chain_extent, placed),
                "начало окна y={origin_y}, поворот {turn:?}: картинка кодера = пиксели цепочки на своих местах"
            );
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn eight_bit_window_with_half_turn_is_the_single_rounding_of_the_placed_chain_pixels() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let params = lut_params();
    let frame = Frame {
        context: &context,
        raw: &raw,
        params: &params,
        warp: None,
        color_mode: VideoTailColorMode::DualLut65,
    };
    let placed = placement(24, PlacementTurn::HalfTurn);
    let target = EncoderTarget::rgba8(&context, WINDOW);
    let video = frame
        .record(
            VideoEncoderWriteSupport::Direct,
            VideoEncoderOutput::DirectImage(DirectEncoderWrite {
                placement: placed,
                ..target.direct_image().into()
            }),
        )
        .unwrap();
    let expected = expected_window(&chain_codes(&video), target_extent(false), placed);
    let written = target.read_codes(&context);
    assert_eq!(written.len(), expected.len());
    for (index, (pixel, expected_pixel)) in written.iter().zip(&expected).enumerate() {
        for channel in 0..3 {
            let exact = f64::from(expected_pixel[channel]) * 255.0 / 1023.0;
            assert!(
                (f64::from(pixel[channel]) - exact).abs() <= 0.625 + 1e-9,
                "пиксель {index} канал {channel}: {} против {exact:.3}",
                pixel[channel]
            );
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn the_duplicate_image_equals_the_main_image_bit_for_bit_in_the_same_pass() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let params = lut_params();
    let frame = Frame {
        context: &context,
        raw: &raw,
        params: &params,
        warp: None,
        color_mode: VideoTailColorMode::DualLut65,
    };
    let placed = placement(24, PlacementTurn::HalfTurn);
    let (Some(main), Some(duplicate)) = (
        EncoderTarget::ten_bit(&context, WINDOW),
        EncoderTarget::ten_bit(&context, WINDOW),
    ) else {
        return;
    };
    let video = frame
        .record(
            VideoEncoderWriteSupport::Direct,
            VideoEncoderOutput::DirectImage(DirectEncoderWrite {
                placement: placed,
                duplicate: Some(duplicate.direct_image()),
                ..main.direct_image().into()
            }),
        )
        .unwrap();
    let expected = expected_window(&chain_codes(&video), target_extent(false), placed);
    assert_eq!(main.read_codes(&context), expected, "основная картинка");
    assert_eq!(
        duplicate.read_codes(&context),
        expected,
        "дубль — те же пиксели побитово"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn a_window_outside_the_chain_output_or_a_duplicate_of_another_size_is_refused() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let params = lut_params();
    let frame = Frame {
        context: &context,
        raw: &raw,
        params: &params,
        warp: None,
        color_mode: VideoTailColorMode::DualLut65,
    };
    let target = EncoderTarget::rgba8(&context, WINDOW);
    // Окно 128×48 с началом y = 30 вылезает за низ цепочки 128×72.
    let outside = frame.record(
        VideoEncoderWriteSupport::Direct,
        VideoEncoderOutput::DirectImage(DirectEncoderWrite {
            placement: placement(30, PlacementTurn::None),
            ..target.direct_image().into()
        }),
    );
    assert!(
        matches!(outside, Err(QualityError::InvalidInput { .. })),
        "{:?}",
        outside.err()
    );
    let other_size = EncoderTarget::rgba8(
        &context,
        vk::Extent2D {
            width: WINDOW.width,
            height: WINDOW.height + 2,
        },
    );
    let wrong_duplicate = frame.record(
        VideoEncoderWriteSupport::Direct,
        VideoEncoderOutput::DirectImage(DirectEncoderWrite {
            duplicate: Some(other_size.direct_image()),
            ..target.direct_image().into()
        }),
    );
    assert!(
        matches!(wrong_duplicate, Err(QualityError::InvalidInput { .. })),
        "{:?}",
        wrong_duplicate.err()
    );
    assert_no_validation_errors(&context);
}

#[test]
fn a_half_preview_step_writes_the_full_own_picture_in_the_same_pass_when_asked() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let params = lut_params();
    let frame = Frame {
        context: &context,
        raw: &raw,
        params: &params,
        warp: None,
        color_mode: VideoTailColorMode::DualLut65,
    };
    let Some(target) = EncoderTarget::ten_bit(&context, target_extent(false)) else {
        return;
    };
    // Прежний путь: собственная картинка цепочки (её же читает фото во время записи).
    let legacy = chain_codes(
        &frame
            .record(VideoEncoderWriteSupport::PreviewOnly, VideoEncoderOutput::NotRequested)
            .unwrap(),
    );
    let video = frame
        .record(
            VideoEncoderWriteSupport::DirectWithHalfPreview,
            VideoEncoderOutput::DirectImage(DirectEncoderWrite {
                full_picture: FullPictureRequest::Requested,
                ..target.direct_image().into()
            }),
        )
        .unwrap();
    assert!(
        legacy.iter().any(|pixel| pixel[..3].iter().any(|&code| code > 0)),
        "кадр не чёрный"
    );
    assert_eq!(
        chain_codes(&video),
        legacy,
        "собственная полноразмерная картинка записана тем же проходом и равна прежнему выходу цепочки"
    );
    assert_eq!(
        target.read_codes(&context),
        legacy,
        "картинка кодера того же шага побитово равна полной картинке"
    );
    assert_no_validation_errors(&context);
}
