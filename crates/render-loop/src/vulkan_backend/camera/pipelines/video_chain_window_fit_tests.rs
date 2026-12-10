//! Правило «как кадр цепочки ложится в файл» для прямой записи: целая картинка, вырезка QuickTake из `PHOTO`,
//! поворот на 180° после переворота камеры, настоящий масштаб и четверть оборота.

use ash::vk;
use camera_contract::geometry::SensorOrientation;
use isp_vulkan::video::{EncoderPlacement, PlacementTurn};

use super::{FileWindowFit, fit_chain_window_to_file};

const FILE: vk::Extent2D = vk::Extent2D {
    width: 3840,
    height: 2160,
};

fn extent(width: u32, height: u32) -> vk::Extent2D {
    vk::Extent2D { width, height }
}

fn placed(x: i32, y: i32, turn: PlacementTurn) -> FileWindowFit {
    FileWindowFit::Placed(EncoderPlacement {
        window_origin: vk::Offset2D { x, y },
        turn,
    })
}

#[test]
fn a_chain_of_the_file_size_is_the_whole_frame_without_a_turn() {
    let fit = fit_chain_window_to_file(FILE, FILE, SensorOrientation::Degrees90, SensorOrientation::Degrees90);
    assert_eq!(fit, placed(0, 0, PlacementTurn::None));
}

#[test]
fn a_quicktake_chain_cut_from_the_photo_frame_gives_the_centered_window_of_each_photo_shape() {
    // 4:3 → окно 16:9 по центру: сверху и снизу по 360 строк; 1:1 → по 840.
    for (chain, expected_y) in [(extent(3840, 2880), 360), (extent(3840, 3840), 840)] {
        let fit = fit_chain_window_to_file(chain, FILE, SensorOrientation::Degrees90, SensorOrientation::Degrees90);
        assert_eq!(fit, placed(0, expected_y, PlacementTurn::None), "{chain:?}");
    }
}

#[test]
fn the_front_camera_after_a_flip_is_a_half_turn_in_both_directions() {
    // Тыл `90°` и фронталка `270°` разведены ровно на два оборота четверти: 180° в обе стороны.
    for (frame, initial) in [
        (SensorOrientation::Degrees270, SensorOrientation::Degrees90),
        (SensorOrientation::Degrees90, SensorOrientation::Degrees270),
    ] {
        assert_eq!(
            fit_chain_window_to_file(FILE, FILE, frame, initial),
            placed(0, 0, PlacementTurn::HalfTurn),
            "{frame:?} относительно {initial:?}"
        );
    }
}

#[test]
fn a_quicktake_window_and_a_half_turn_combine() {
    let fit = fit_chain_window_to_file(
        extent(3840, 2880),
        FILE,
        SensorOrientation::Degrees270,
        SensorOrientation::Degrees90,
    );
    assert_eq!(fit, placed(0, 360, PlacementTurn::HalfTurn));
}

#[test]
fn a_real_scale_or_a_half_pixel_offset_needs_the_copy_route() {
    for chain in [
        extent(1920, 1080),
        extent(3840, 2159),
        extent(3841, 2160),
        extent(3840, 2881),
    ] {
        assert_eq!(
            fit_chain_window_to_file(chain, FILE, SensorOrientation::Degrees90, SensorOrientation::Degrees90),
            FileWindowFit::NeedsScale,
            "{chain:?}"
        );
    }
}

#[test]
fn a_quarter_turn_against_the_file_start_is_named_instead_of_being_guessed() {
    for frame in [SensorOrientation::Degrees0, SensorOrientation::Degrees180] {
        assert_eq!(
            fit_chain_window_to_file(FILE, FILE, frame, SensorOrientation::Degrees90),
            FileWindowFit::RelativeQuarterTurn,
            "{frame:?}"
        );
    }
}

/// Ориентации сенсоров всех камер продукта по фикстурам каталога (тыловые и фронтальная), без повторов. Берутся из
/// каталога, а не вписаны числом: новая камера с другой ориентацией попадёт в перебор сама.
fn product_orientations() -> Vec<SensorOrientation> {
    use camera_contract::fixtures::{front_camera, logical_back_camera, main_wide_camera, ultra_wide_camera};
    let mut orientations = Vec::new();
    for camera in [
        main_wide_camera(),
        ultra_wide_camera(),
        front_camera(),
        logical_back_camera(),
    ] {
        if !orientations.contains(&camera.capabilities.sensor_orientation) {
            orientations.push(camera.capabilities.sensor_orientation);
        }
    }
    orientations
}

#[test]
fn no_product_combination_ever_needs_the_copy_route_for_scale_or_a_quarter_turn() {
    use video_contract::{PhotoFrameShape, VideoSourceFrame, chain_extent_for_source_frame};
    let sources = [
        VideoSourceFrame::MatchesFile,
        VideoSourceFrame::PhotoFrame(PhotoFrameShape::FourByThree),
        VideoSourceFrame::PhotoFrame(PhotoFrameShape::Square),
    ];
    let orientations = product_orientations();
    assert!(
        orientations.len() >= 2,
        "в каталоге есть и тыловая, и фронтальная ориентации: {orientations:?}"
    );
    let mut checked = 0;
    // Размеры файла продукта (720p, 1080p, 4K) × форматы кадра × камера начала файла × камера текущего кадра
    // (тыл → тыл, тыл → фронталка после переворота, фронталка → тыл, фронталка → фронталка).
    for file in [extent(1280, 720), extent(1920, 1080), extent(3840, 2160)] {
        for source in sources {
            let (width, height) = chain_extent_for_source_frame(file.width, file.height, source).expect("цепочка");
            let chain = extent(width, height);
            for &initial in &orientations {
                for &frame in &orientations {
                    let fit = fit_chain_window_to_file(chain, file, frame, initial);
                    let FileWindowFit::Placed(placement) = fit else {
                        panic!(
                            "файл {file:?} из {source:?}, начало {initial:?}, кадр {frame:?}: {fit:?} — путь с копией \
                             возник на продуктовой комбинации"
                        );
                    };
                    let expected_turn = if frame == initial {
                        PlacementTurn::None
                    } else {
                        PlacementTurn::HalfTurn
                    };
                    assert_eq!(
                        placement.turn, expected_turn,
                        "{file:?} {source:?} {initial:?}->{frame:?}"
                    );
                    checked += 1;
                }
            }
        }
    }
    assert_eq!(checked, 3 * 3 * orientations.len().pow(2), "перебраны все комбинации");
}

#[test]
fn every_product_file_size_and_photo_shape_is_a_centered_window_so_no_real_scale_occurs() {
    use video_contract::{PhotoFrameShape, VideoSourceFrame, chain_extent_for_source_frame};
    let sources = [
        VideoSourceFrame::MatchesFile,
        VideoSourceFrame::PhotoFrame(PhotoFrameShape::FourByThree),
        VideoSourceFrame::PhotoFrame(PhotoFrameShape::Square),
    ];
    // Размеры файла продукта: 720p, 1080p, 4K (`VideoResolution`).
    for file in [extent(1280, 720), extent(1920, 1080), extent(3840, 2160)] {
        for source in sources {
            let (width, height) = chain_extent_for_source_frame(file.width, file.height, source).expect("цепочка");
            let chain = extent(width, height);
            let fit = fit_chain_window_to_file(chain, file, SensorOrientation::Degrees90, SensorOrientation::Degrees90);
            let FileWindowFit::Placed(placement) = fit else {
                panic!("файл {file:?} из {source:?}: {fit:?} вместо целой вырезки (настоящий масштаб)");
            };
            assert_eq!(placement.window_origin.x, 0, "ширина цепочки равна ширине файла");
            assert_eq!(
                placement.window_origin.y,
                i32::try_from((chain.height - file.height) / 2).expect("смещение"),
                "вырезка ровно по центру: {file:?} из {source:?}"
            );
        }
    }
}
