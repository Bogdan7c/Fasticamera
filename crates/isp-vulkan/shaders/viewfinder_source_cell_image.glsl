// Вход ISP видоискателя: ячейковое изображение RGBA16F (одна ячейка CFA 2×2 на тексел, DN в масштабе 0..1024).
//
// Пишет проход `ViewfinderFrontPass` (`FrontPassOutputStorage::CellImageDn`) или слитый шумодав `FusedDenoiser`.
// Включается ПОСЛЕ `viewfinder_isp.glsl`. Порядок компонент соответствует `read_raw_cell`:
// (x, y), (x+1, y), (x, y+1), (x+1, y+1); отрицательные значения ниже чёрного зажимаются в 0 перед демозаиком.
layout(set = 0, binding = 0) uniform texture2D cleaned_cell_image;

vec4 read_normalized_cell(uvec2 origin) {
    ivec2 cell = ivec2((origin - parameters.lens_shading_origin.xy - parameters.lens_shading_origin.zw) >> 1u);
    return max(texelFetch(cleaned_cell_image, cell, 0) * (1.0 / 1024.0), vec4(0.0));
}
