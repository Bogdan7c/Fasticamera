//! Генератор детерминированных [`VideoWarpGrid`] для группы стенда `video_stab_07` (сессия `07`).

use std::time::Duration;

use ash::vk;
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::LensFacing;
use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop, ZoomFactor};
use camera_motion::{
    BufferPoint, CameraGeometry, CameraGeometrySpec, ClockOffset, FrameTiming, FrameTimingParts, GyroAxes,
    OpticalStabilization,
};
use isp_vulkan::video::VideoWarpGrid;
use video_contract::DynamicFramingCenter;
use video_stabilization::{
    FrameRollingShutterLut, GridDimensions, ModeCropConfig, RadialDistortion, StabilizerConfigSpec, UnitQuat,
    WarpBuildParams, WarpGrid, build_warp_grid, full_360_lock_base_crop,
};

use crate::saturation_bench::catalog::VideoChainBenchWarp;

const BENCH_GRID: GridDimensions = GridDimensions { cols: 33, rows: 19 };

/// Строит детерминированную GPU-сетку `VideoWarpGrid` для профиля стенда `video_stab_07`.
///
/// Для `VideoChainBenchWarp::Off` возвращает `None`, чтобы сравнить с эталоном без варпа.
pub(super) fn build_bench_warp_grid(
    frame_size: PixelSize,
    target_extent: vk::Extent2D,
    sensor_orientation: SensorOrientation,
    warp: VideoChainBenchWarp,
) -> Result<Option<VideoWarpGrid>, String> {
    if matches!(warp, VideoChainBenchWarp::Off) {
        return Ok(None);
    }
    // «Точка в точку»: окно ровно в файл по центру поля — продукт не строит варп вовсе (`build_digital_zoom_warp`).
    if matches!(warp, VideoChainBenchWarp::ProductOffPixelExact) {
        return Ok(None);
    }
    if matches!(
        warp,
        VideoChainBenchWarp::ProductOff | VideoChainBenchWarp::LegacyProductOff
    ) {
        return Ok(Some(product_off_grid(frame_size, target_extent)?));
    }

    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: frame_size,
    };
    let output_extent = PixelSize::new(target_extent.width, target_extent.height);
    // Фокусное ~3400 px для ширины 4096 px масштабируется пропорционально размеру тестового буфера.
    let focal_px = f64::from(frame_size.width) * (3400.0 / 4096.0);
    let geometry = CameraGeometry::new(CameraGeometrySpec {
        focal_px,
        principal_point: BufferPoint::new(f64::from(frame_size.width) * 0.5, f64::from(frame_size.height) * 0.5),
        gyro_axes: GyroAxes::derived(sensor_orientation, LensFacing::Back),
        stabilization: OpticalStabilization::Absent,
        clock_offset: ClockOffset::ZERO,
    })
    .map_err(|e| e.to_string())?;

    let (readout_skew, roll_deg, pitch_deg, crop_scale) = match warp {
        VideoChainBenchWarp::Off
        | VideoChainBenchWarp::ProductOff
        | VideoChainBenchWarp::ProductOffPixelExact
        | VideoChainBenchWarp::LegacyProductOff => {
            unreachable!("checked above")
        }
        VideoChainBenchWarp::Action => (Duration::from_millis(8), 2.5_f64, 1.2_f64, 1.12),
        VideoChainBenchWarp::Horizon4kLeveling => (Duration::from_millis(8), 25.0_f64, 0.0_f64, 1.32),
        VideoChainBenchWarp::Horizon1080p360Lock => {
            let lock_scale = full_360_lock_base_crop(frame_size, output_extent, 1.05, 8.0).max(1.0);
            (Duration::from_millis(8), 35.0_f64, 0.0_f64, lock_scale)
        }
        // Продуктовые строки (`11a`): кропы и запасы режимов — умолчания стабилизатора, окно того же размера, что у продукта.
        VideoChainBenchWarp::ProductStandard => (
            Duration::from_millis(8),
            0.8_f64,
            0.6_f64,
            ModeCropConfig::default().standard,
        ),
        VideoChainBenchWarp::ProductAction => (
            Duration::from_millis(8),
            2.5_f64,
            1.2_f64,
            ModeCropConfig::default().action,
        ),
        VideoChainBenchWarp::ProductHorizon4kLeveling => (
            Duration::from_millis(8),
            25.0_f64,
            0.0_f64,
            ModeCropConfig::default().horizon_4k_leveling,
        ),
        VideoChainBenchWarp::ProductHorizon360Lock => {
            let defaults = StabilizerConfigSpec::default();
            let lock_scale = full_360_lock_base_crop(
                frame_size,
                output_extent,
                defaults.crops.horizon_360_extra_margin,
                defaults.safety_margin_px,
            )
            .max(1.0);
            (Duration::from_millis(8), 35.0_f64, 0.0_f64, lock_scale)
        }
    };

    let timing = FrameTiming::new(FrameTimingParts {
        exposure_start: SensorTimestamp::from_nanos(10_000_000),
        exposure: Duration::from_millis(4),
        readout_skew,
        rows: frame_size.height,
    })
    .map_err(|e| e.to_string())?;

    let rs_lut = FrameRollingShutterLut::identity(frame_size.height);

    let q_roll = UnitQuat::from_axis_angle([0.0, 0.0, 1.0], roll_deg.to_radians());
    let q_pitch = UnitQuat::from_axis_angle([1.0, 0.0, 0.0], pitch_deg.to_radians());
    let camera_correction = q_roll.then(q_pitch);

    let cpu_grid = build_warp_grid(
        &WarpBuildParams {
            grid: BENCH_GRID,
            valid_area,
            output_extent,
            geometry: &geometry,
            distortion: RadialDistortion::None,
            timing: &timing,
            camera_correction,
            total_crop_scale: crop_scale,
            framing: DynamicFramingCenter::default(),
            applied_roll_deg: roll_deg as f32,
            applied_auto_zoom: 1.0,
            boundary_clamped: false,
            user_zoom_center_uv: [0.5, 0.5],
        },
        &rs_lut,
    );

    let gpu_grid = VideoWarpGrid::new(
        cpu_grid.cols() as u32,
        cpu_grid.rows() as u32,
        cpu_grid.sensor_uv().to_vec(),
    )
    .map_err(|e| e.to_string())?;
    Ok(Some(gpu_grid))
}

/// Сетка продуктового режима без стабилизации: окно 1.0× (вписанный 16:9) без сдвига, как строит продукт при `Off`.
fn product_off_grid(frame_size: PixelSize, target_extent: vk::Extent2D) -> Result<VideoWarpGrid, String> {
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: frame_size,
    };
    let window = ViewfinderCrop::centered(CropAspect::SIXTEEN_BY_NINE, ZoomFactor::NONE)
        .resolve(valid_area)
        .map_err(|e| e.to_string())?;
    let grid = WarpGrid::from_crop_rect(
        BENCH_GRID,
        valid_area,
        window,
        PixelSize::new(target_extent.width, target_extent.height),
        RadialDistortion::None,
    );
    VideoWarpGrid::new(grid.cols() as u32, grid.rows() as u32, grid.sensor_uv().to_vec()).map_err(|e| e.to_string())
}
