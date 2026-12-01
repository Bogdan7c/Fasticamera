//! Буфер карты виньетирования для смысла плоскости в тестах слоя.
//!
//! Упаковщик `isp-vulkan` (`lens_shading_map::pack_lens_shading_map`) закрыт внутри crate-а, поэтому здесь —
//! зеркало его раскладки (таблица в `isp-vulkan/src/lens_shading_map.rs`, std430):
//! `uvec4` [включено, столбцов, строк, 0], `uvec4` [ширина, высота полезной области, 0, 0],
//! `vec4` [масштаб x, масштаб y, 0, 0], затем точки `[R, G_even, G_odd, B]` по строкам.
//! Ошибка зеркала не прячется: усиление и обрезку эталон берёт у CPU-фактов смысла (`PlaneMeaningFacts`), шейдер —
//! из этого буфера, и паритет с картой (`clip_per_point.rs`) разойдётся.

use std::sync::Arc;

use ash::vk;
use camera_contract::geometry::PixelSize;
use isp_model::lens_shading::LensShadingGainMap;

use super::Shading;

/// Байты буфера карты для смысла `shading` над плоскостью `extent` (= полезная область).
pub fn pack(shading: &Shading, extent: vk::Extent2D) -> Vec<u8> {
    match shading {
        Shading::NotApplied => header(false, 0, 0, (0, 0), [0.0, 0.0]),
        Shading::Map(map) => {
            let scales = map.grid_scales(PixelSize::new(extent.width, extent.height));
            let mut bytes = header(
                true,
                map.columns(),
                map.rows(),
                (extent.width, extent.height),
                [scales.x, scales.y],
            );
            for point in map.points() {
                bytes.extend(point.iter().flat_map(|gain| gain.to_ne_bytes()));
            }
            bytes
        }
    }
}

fn header(enabled: bool, columns: u32, rows: u32, valid_area: (u32, u32), scales: [f32; 2]) -> Vec<u8> {
    let words = [
        [u32::from(enabled), columns, rows, 0],
        [valid_area.0, valid_area.1, 0, 0],
        [scales[0].to_bits(), scales[1].to_bits(), 0, 0],
    ];
    words.iter().flatten().flat_map(|word| word.to_ne_bytes()).collect()
}

/// Крутая неоднородная карта 7×5: у каналов разный размах (до ≈ 3 в «синем» углу), квадратичная форма по X,
/// линейная по Y и перекрёстный член. «Свой белый точки» `min_c(s_c · wb_c)` поэтому меняется по кадру почти вдвое.
pub fn steep_map() -> Arc<LensShadingGainMap> {
    let (columns, rows) = (7_u32, 5_u32);
    let points = (0..rows)
        .flat_map(|row| {
            (0..columns).map(move |column| {
                let horizontal = column as f32 / (columns - 1) as f32;
                let vertical = row as f32 / (rows - 1) as f32;
                let mut gains = [1.0_f32; 4];
                for (channel, gain) in gains.iter_mut().enumerate() {
                    let strength = 0.6 + 0.4 * channel as f32;
                    *gain = 1.0 + strength * (horizontal * horizontal + 0.5 * vertical + 0.3 * horizontal * vertical);
                }
                gains
            })
        })
        .collect();
    Arc::new(LensShadingGainMap::new(columns, rows, points).unwrap())
}
