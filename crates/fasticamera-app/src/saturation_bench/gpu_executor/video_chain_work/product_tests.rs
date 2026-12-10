//! Строки группы `video_product_areas` меряют ПРОДУКТОВЫЕ области: план каждой строки совпадает с тем, что строит
//! поток рендера (`render_loop::video_processing_area`), а варп строки не выходит за обработанные пиксели.

use camera_contract::geometry::PixelRect;
use isp_vulkan::saturation::ViewfinderSaturationConfig;
use isp_vulkan::viewfinder::PreviewSamplingMode;

use super::*;
use crate::saturation_bench::catalog::{WorkloadGroup, WorkloadKind, group_entries};

/// Ожидаемые обработанные пиксели (ячейки × 2) на основной камере 4096×3072: `(строка, ширина, высота)`.
const EXPECTED_PROCESSED_PX: [(&str, u32, u32); 10] = [
    ("vp_4k30_off", 4096, 2368),
    ("vp_4k60_off_before_exact", 4096, 2368),
    ("vp_4k60_off", 3856, 2176),
    ("vp_4k60_standard", 4096, 2502),
    ("vp_4k60_action", 4096, 2642),
    ("vp_4k30_horizon", 4096, 3072),
    ("vp_1080p60_off", 1920, 1110),
    ("vp_1080p60_standard", 2074, 1266),
    ("vp_1080p60_horizon", 2336, 2336),
    ("vp_720p60_horizon", 1558, 1558),
];

fn row_parts(name: &str) -> (VideoChainBenchGrid, VideoChainBenchWarp) {
    let entry = group_entries(WorkloadGroup::VideoProductAreas)
        .into_iter()
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("строка {name} должна быть в группе video_product_areas"));
    match entry.kind {
        WorkloadKind::VideoStab07 { grid, warp, .. } => (grid, warp),
        other => panic!("строка {name}: неожиданный вид работы {other:?}"),
    }
}

#[test]
fn product_rows_exist_and_resolve_to_the_areas_the_render_thread_builds() {
    let all = group_entries(WorkloadGroup::VideoProductAreas);
    let before = all.iter().filter(|entry| entry.name.starts_with("vp_before_")).count();
    assert_eq!(all.len() - before, EXPECTED_PROCESSED_PX.len(), "продуктовые строки");
    assert_eq!(before, 7, "строки «до» для сравнения");
    for (name, expected_width, expected_height) in EXPECTED_PROCESSED_PX {
        let (grid, warp) = row_parts(name);
        let (target_extent, _) = target_extent_for(grid);
        let mut config = ViewfinderSaturationConfig::default();
        let (_, plan) = resolve_video_crop_plan(&mut config, target_extent, (0, 0), warp).expect("план строки");
        assert_eq!(
            (plan.output_cells.width * 2, plan.output_cells.height * 2),
            (expected_width, expected_height),
            "{name}: область строки не совпала с продуктовой"
        );
        // В 4K окно читается 1:1, в 1080p/720p поле уменьшено до шумодава.
        let shrunk = matches!(plan.sampling, PreviewSamplingMode::AreaBox { .. });
        assert_eq!(
            shrunk,
            target_extent.width < 3840,
            "{name}: режим чтения {:?}",
            plan.sampling
        );
    }
}

#[test]
fn product_warp_stays_inside_the_processed_field() {
    // Варп строки — окно режима: его узлы лежат внутри прочитанного плана (иначе стенд мерил бы чтение «за полем»).
    for (name, _, _) in EXPECTED_PROCESSED_PX {
        let (grid, warp) = row_parts(name);
        let (target_extent, _) = target_extent_for(grid);
        let mut config = ViewfinderSaturationConfig::default();
        let (_, plan) = resolve_video_crop_plan(&mut config, target_extent, (0, 0), warp).expect("план строки");
        let sensor = config.frame_size;
        let Some(nodes) =
            warp::build_bench_warp_grid(sensor, target_extent, config.sensor_orientation, warp).expect("варп строки")
        else {
            // «Точка в точку»: варпа нет, файл — центральная вырезка поля ровно в размер файла.
            assert_eq!(
                warp,
                VideoChainBenchWarp::ProductOffPixelExact,
                "{name}: варпа нет только у «точки в точку»"
            );
            assert!(
                plan.output_cells.width * 2 >= target_extent.width
                    && plan.output_cells.height * 2 >= target_extent.height,
                "{name}: поле {:?} меньше файла",
                plan.output_cells
            );
            continue;
        };
        let field: PixelRect = plan.source_crop;
        let (sensor_w, sensor_h) = (f64::from(sensor.width), f64::from(sensor.height));
        for uv in nodes.nodes_valid_uv() {
            let (x, y) = (f64::from(uv[0]) * sensor_w, f64::from(uv[1]) * sensor_h);
            assert!(
                x >= f64::from(field.left) - 1.0
                    && x <= f64::from(field.left + field.size.width) + 1.0
                    && y >= f64::from(field.top) - 1.0
                    && y <= f64::from(field.top + field.size.height) + 1.0,
                "{name}: узел варпа ({x:.0}, {y:.0}) вне поля {field:?}"
            );
        }
    }
}

#[test]
fn legacy_rows_keep_the_old_policy_for_comparison_with_earlier_reports() {
    // Строки старых групп мерят прежнее поле: 4K с варпом — весь сенсор 4096×3072 (запас «на глаз»).
    let mut config = ViewfinderSaturationConfig::default();
    let target = vk::Extent2D {
        width: 3840,
        height: 2160,
    };
    let (_, plan) = resolve_video_crop_plan(
        &mut config,
        target,
        LEGACY_ACTIVE_STAB_MARGIN_CELLS,
        VideoChainBenchWarp::Action,
    )
    .expect("план");
    assert_eq!(
        (plan.output_cells.width * 2, plan.output_cells.height * 2),
        (4096, 3072)
    );
}

/// Прежние области строк «до» (политика до пакета `P1`): без стабилизации — окно + запас `64×72`, со стабилизацией —
/// весь сенсор. Число обработанных пикселей строк «после» меньше или равно — иначе пакет ничего не даёт.
const EXPECTED_BEFORE_PROCESSED_PX: [(&str, &str); 7] = [
    ("vp_before_4k60_off", "vp_4k60_off"),
    ("vp_before_4k60_action", "vp_4k60_action"),
    ("vp_before_4k30_horizon", "vp_4k30_horizon"),
    ("vp_before_1080p60_off", "vp_1080p60_off"),
    ("vp_before_1080p60_standard", "vp_1080p60_standard"),
    ("vp_before_1080p60_horizon", "vp_1080p60_horizon"),
    ("vp_before_720p60_horizon", "vp_720p60_horizon"),
];

fn processed_pixels(name: &str) -> u64 {
    let (grid, warp) = row_parts(name);
    let (target_extent, _) = target_extent_for(grid);
    let mut config = ViewfinderSaturationConfig::default();
    let stab_margin_cells = match warp {
        VideoChainBenchWarp::LegacyProductOff => LEGACY_OFF_STAB_MARGIN_CELLS,
        VideoChainBenchWarp::Action
        | VideoChainBenchWarp::Horizon4kLeveling
        | VideoChainBenchWarp::Horizon1080p360Lock => LEGACY_ACTIVE_STAB_MARGIN_CELLS,
        _ => (0, 0),
    };
    let (_, plan) = resolve_video_crop_plan(&mut config, target_extent, stab_margin_cells, warp).expect("план строки");
    u64::from(plan.output_cells.width * 2) * u64::from(plan.output_cells.height * 2)
}

#[test]
fn every_after_row_processes_no_more_pixels_than_its_before_row() {
    for (before, after) in EXPECTED_BEFORE_PROCESSED_PX {
        let (before_px, after_px) = (processed_pixels(before), processed_pixels(after));
        println!(
            "{before}: {before_px} px -> {after}: {after_px} px ({:.2}x)",
            after_px as f64 / before_px as f64
        );
        assert!(
            after_px <= before_px,
            "{after} обрабатывает больше пикселей, чем {before}"
        );
    }
    // Ключевые строки сильно меньше: 4K60 со стабилизацией — поле режима вместо всего сенсора.
    assert!(processed_pixels("vp_4k60_action") < processed_pixels("vp_before_4k60_action"));
    assert!(processed_pixels("vp_1080p60_off") < processed_pixels("vp_before_1080p60_off"));
}
