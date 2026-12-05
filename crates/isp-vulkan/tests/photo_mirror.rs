//! Зеркало снимка фронтальной камеры (решения 115, 352) на настоящем GPU: переворот пикселей ВЫХОДНОГО прохода.
//!
//! Что доказывается:
//! * переворот по X и по Y даёт картинку, РАВНУЮ CPU-перевороту той же картинки без переворота — бит-в-бит:
//!   переворот только переносит пиксели, значения не пересчитываются (виньетирование и прочее считаются по
//!   исходной позиции пикселя), полосы проявления (по 16 строк) не ломают ось Y;
//! * без переворота картинка равна прежней (`AsSensor` бит-в-бит как раньше — её же сверяют старые тесты с эталоном);
//! * зеркальная картинка отличается от незеркальной (тест не вырожден: пластинка кропнута мимо центра, симметрии нет);
//! * миниатюра зеркального снимка согласована с файлом: она равна эталону миниатюры от ЗЕРКАЛЬНОЙ картинки и
//!   отличается от миниатюры незеркального снимка (миниатюра читает уже перевёрнутую картинку, отдельного
//!   переворота в её шейдере нет и быть не должно: был бы двойной переворот);
//! * кадр размера кропа не по центру, нечётные размеры — оси не путаются с обменом сторон.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod photo_support;
mod quality_support;

use camera_contract::geometry::PixelSize;
use isp_model::cfa::BayerPattern;
use isp_vulkan::photo::{
    DevelopRequest, PhotoConfig, PhotoDeveloper, RawCapturer, RgbaReadback, ThumbnailOutcome, reference_thumbnail,
};
use photo_support::{Placement, SourceKind, capture, crop_in_buffer, develop_with, upload, zone_plate_frame};
use quality_support::{assert_no_validation_errors, gpu_context_or_skip};
use still_contract::mirror::PixelFlip;
use still_contract::shot::StillRotation;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const LONG_SIDE: u32 = 16;
/// Кроп не по центру зонной пластинки: у картинки нет зеркальной симметрии (иначе переворот не отличить от нуля).
const CROP: (u32, u32, u32, u32) = (5, 3, 51, 41);

/// RGBA кропа, перевёрнутый на CPU по оси `flip`.
fn flipped_on_cpu(rgba: &[u8], size: PixelSize, flip: PixelFlip) -> Vec<u8> {
    let (width, height) = (size.width as usize, size.height as usize);
    let mut out = vec![0_u8; rgba.len()];
    for y in 0..height {
        for x in 0..width {
            let (source_x, source_y) = match flip {
                PixelFlip::None => (x, y),
                PixelFlip::AlongX => (width - 1 - x, y),
                PixelFlip::AlongY => (x, height - 1 - y),
            };
            let (to, from) = ((y * width + x) * 4, (source_y * width + source_x) * 4);
            out[to..to + 4].copy_from_slice(&rgba[from..from + 4]);
        }
    }
    out
}

struct Developed {
    rgba: Vec<u8>,
    thumbnail: (PixelSize, Vec<u8>),
}

fn develop_once(
    context: &gpu_vulkan::context::GpuContext,
    flip: PixelFlip,
    rotation: StillRotation,
    readback: RgbaReadback,
) -> Developed {
    let mut capturer = RawCapturer::new(context, &PhotoConfig::default()).unwrap();
    let frame = zone_plate_frame(WIDTH, HEIGHT, BayerPattern::BGGR);
    let gpu_frame = upload(context, &frame.raw, SourceKind::Raw10, Placement::PADDED);
    let captured = capture(context, &mut capturer, &gpu_frame);
    let config = PhotoConfig {
        slice_rows: 16,
        thumbnail_long_side_px: LONG_SIDE,
        demosaic: isp_vulkan::photo::PhotoDemosaic::MenonReference,
        ..PhotoConfig::default()
    };
    let mut developer = PhotoDeveloper::new(context, &config, WIDTH).unwrap();
    let (left, top, width, height) = CROP;
    let crop = crop_in_buffer(gpu_frame.valid_area, left, top, width, height);
    let mut developed = develop_with(
        context,
        &mut developer,
        &DevelopRequest {
            raw: &captured,
            params: &frame.params,
            crop,
            readback,
            rotation,
            flip,
        },
        |_, _| {},
    );
    let ThumbnailOutcome::Ready { size, rgba } = developed.photo.take_thumbnail() else {
        panic!("миниатюра обязана быть");
    };
    Developed {
        rgba: developed.image_rgba,
        thumbnail: (size, rgba),
    }
}

fn crop_size() -> PixelSize {
    PixelSize::new(CROP.2, CROP.3)
}

#[test]
fn flipped_picture_equals_the_cpu_flip_of_the_unflipped_one_bit_for_bit_on_both_axes() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let plain = develop_once(&context, PixelFlip::None, StillRotation::None, RgbaReadback::ForJpeg);
    for flip in [PixelFlip::AlongX, PixelFlip::AlongY] {
        let mirrored = develop_once(&context, flip, StillRotation::None, RgbaReadback::ForJpeg);
        assert_ne!(
            mirrored.rgba, plain.rgba,
            "{flip:?}: переворот изменил картинку (пластинка несимметрична)"
        );
        assert_eq!(
            mirrored.rgba,
            flipped_on_cpu(&plain.rgba, crop_size(), flip),
            "{flip:?}: GPU-переворот = CPU-переворот картинки без переворота"
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn unflipped_picture_is_the_same_whatever_else_is_requested() {
    // `AsSensor`: пути без переворота не затронуты — две проявки одного кадра идентичны, читаемая и нечитаемая.
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let first = develop_once(&context, PixelFlip::None, StillRotation::None, RgbaReadback::ForJpeg);
    let second = develop_once(
        &context,
        PixelFlip::None,
        StillRotation::Clockwise90,
        RgbaReadback::NotNeeded,
    );
    assert_eq!(
        first.rgba, second.rgba,
        "поворот миниатюры и копия в память не меняют картинку"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn the_thumbnail_of_a_mirrored_still_matches_the_mirrored_file_for_rotation_none_and_270() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    // Поворот 0° — ось X, поворот 270° — ось Y (вывод в `still_contract::mirror`).
    for (rotation, flip) in [
        (StillRotation::None, PixelFlip::AlongX),
        (StillRotation::Clockwise270, PixelFlip::AlongY),
    ] {
        let plain = develop_once(&context, PixelFlip::None, rotation, RgbaReadback::ForJpeg);
        let mirrored = develop_once(&context, flip, rotation, RgbaReadback::ForJpeg);
        let (want_size, want) = reference_thumbnail(&mirrored.rgba, crop_size(), rotation, LONG_SIDE).unwrap();
        assert_eq!(mirrored.thumbnail.0, want_size, "{rotation:?}: размер миниатюры");
        let worst = mirrored
            .thumbnail
            .1
            .iter()
            .zip(&want)
            .map(|(got, want)| got.abs_diff(*want))
            .max()
            .unwrap();
        assert!(
            worst <= 1,
            "{rotation:?}: миниатюра расходится с эталоном от зеркального файла на {worst}"
        );
        assert_ne!(
            mirrored.thumbnail.1, plain.thumbnail.1,
            "{rotation:?}: миниатюра зеркального снимка отличается от незеркального"
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn mirror_with_the_frozen_runtime_output_path_is_refused_up_front() {
    use isp_vulkan::photo::{PhotoError, ToneModelSpecialization};
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mut capturer = RawCapturer::new(&context, &PhotoConfig::default()).unwrap();
    let frame = zone_plate_frame(WIDTH, HEIGHT, BayerPattern::BGGR);
    let gpu_frame = upload(&context, &frame.raw, SourceKind::Raw10, Placement::PADDED);
    let captured = capture(&context, &mut capturer, &gpu_frame);
    let config = PhotoConfig {
        tone_model_specialization: ToneModelSpecialization::Runtime,
        ..PhotoConfig::default()
    };
    let developer = PhotoDeveloper::new(&context, &config, WIDTH).unwrap();
    let crop = crop_in_buffer(gpu_frame.valid_area, 0, 0, WIDTH, HEIGHT);
    let request = |flip| DevelopRequest {
        raw: &captured,
        params: &frame.params,
        crop,
        readback: RgbaReadback::NotNeeded,
        rotation: StillRotation::None,
        flip,
    };
    assert!(matches!(
        developer.check_request(&request(PixelFlip::AlongX)),
        Err(PhotoError::InvalidInput { .. })
    ));
    assert!(
        developer.check_request(&request(PixelFlip::None)).is_ok(),
        "без переворота путь Runtime жив"
    );
}
