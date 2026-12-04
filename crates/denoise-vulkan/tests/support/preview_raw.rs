//! Общие помощники синтетического RAW10/RAW16 и чтения `CellImageDn` для GPU-тестов превью.

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::read_storage_image_rgba;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw10;
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::params::IspParams;
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};

use super::Noise;

pub fn make_raw10_padded(context: &GpuContext, width: u32, height: u32, samples: &[u16]) -> SyntheticRaw10 {
    let row_bytes = width * 5 / 4 + 8;
    let mut packed = vec![0xA5_u8; (row_bytes * height) as usize];
    for y in 0..height {
        let row = &mut packed[(y * row_bytes) as usize..((y + 1) * row_bytes) as usize];
        for g in 0..(width / 4) {
            let i = (y * width + g * 4) as usize;
            let p = [samples[i], samples[i + 1], samples[i + 2], samples[i + 3]];
            let out = (g * 5) as usize;
            row[out] = (p[0] >> 2) as u8;
            row[out + 1] = (p[1] >> 2) as u8;
            row[out + 2] = (p[2] >> 2) as u8;
            row[out + 3] = (p[3] >> 2) as u8;
            row[out + 4] = ((p[0] & 3) | ((p[1] & 3) << 2) | ((p[2] & 3) << 4) | ((p[3] & 3) << 6)) as u8;
        }
    }
    SyntheticRaw10::new(context, width, height, row_bytes, &packed).unwrap()
}

pub fn synthetic_raw_frame(width: u32, height: u32, params: &IspParams, seed: u64, dx: f32) -> (Vec<u16>, Vec<f32>) {
    let mut rng = Noise::new(seed);
    let black = params.levels.black_pattern();
    let white = params.levels.white();
    let mut raw = vec![0_u16; (width * height) as usize];
    let mut norm = vec![0.0_f32; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let fx = (x as f32 + dx) / width as f32;
            let fy = y as f32 / height as f32;
            let clean = (0.14 + 0.32 * fx + 0.20 * fy + 0.05 * ((fx * 8.0).sin() * (fy * 6.0).cos())).clamp(0.02, 0.85);
            let sigma = (0.0008_f64 * f64::from(clean) + 3.0e-5).sqrt();
            let val = clean + (sigma * rng.gaussian()) as f32;
            let idx = (y * width + x) as usize;
            let b = black[((y % 2) * 2 + (x % 2)) as usize];
            let code = (val * (white - b) + b).round().clamp(0.0, 1023.0) as u16;
            raw[idx] = code;
            norm[idx] = (f32::from(code) - b) / (white - b);
        }
    }
    (raw, norm)
}

pub fn read_cell_dn_as_mosaic(
    cleaned: CleanedMosaic<'_>,
    expected_extent: vk::Extent2D,
    expected_origin: vk::Offset2D,
) -> Vec<f32> {
    let CleanedMosaic::Ready(frame) = cleaned else {
        panic!("ожидалась Ready мозаика");
    };
    let CleanedMosaicStorage::CellImageDn(cell_img) = frame.storage else {
        panic!("ожидалось CellImageDn");
    };
    assert_eq!(cell_img.mosaic_extent(), expected_extent);
    assert_eq!(cell_img.origin_in_valid_area(), expected_origin);

    let texels = read_storage_image_rgba(
        cell_img.image(),
        StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
    )
    .unwrap();
    let tex_w = cell_img.image().extent().width;
    let cw = expected_extent.width / 2;
    let ch = expected_extent.height / 2;
    let mut out = vec![0.0_f32; (expected_extent.width * expected_extent.height) as usize];
    for cy in 0..ch {
        for cx in 0..cw {
            let px = texels[(cy * tex_w + cx) as usize];
            let x0 = (cx * 2) as usize;
            let y0 = (cy * 2) as usize;
            let w = expected_extent.width as usize;
            out[y0 * w + x0] = px[0] / 1024.0;
            out[y0 * w + x0 + 1] = px[1] / 1024.0;
            out[(y0 + 1) * w + x0] = px[2] / 1024.0;
            out[(y0 + 1) * w + x0 + 1] = px[3] / 1024.0;
        }
    }
    out
}
