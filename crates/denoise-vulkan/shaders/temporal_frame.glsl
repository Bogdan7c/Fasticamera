// Параметры кадра временного слоя шумодава (план denoise, сессия 05). Раскладку байт (std140, 9 строк по 16 байт)
// пишет Rust: denoise-vulkan/src/uniforms.rs (`FrameUniforms::bytes`). Одна строка — один смысл, без упаковки
// чужих полей в «свободные» компоненты.
//
// Включающий файл ДО #include задаёт `TEMPORAL_FRAME_BINDING` — номер привязки uniform-блока (set 0).
#ifndef TEMPORAL_FRAME_GLSL
#define TEMPORAL_FRAME_GLSL

layout(set = 0, binding = TEMPORAL_FRAME_BINDING, std140) uniform TemporalFrame {
    // Гомография «точка плоскости текущего кадра → где она в памяти» по строкам (xyz; w = 0).
    // denoise_model::PlaneTransform::matrix в f32. Читается только при alignment == TEMPORAL_ALIGNMENT_TRANSFORM.
    vec4 transform_row0;
    vec4 transform_row1;
    vec4 transform_row2;
    // Модель шума по позициям квадрата 2×2 (x — позиция 0, …, w — позиция 3; порядок QuadPosition):
    // σ²(y) = g·shot·max(y, 0) + g²·read в единицах плоскости.
    vec4 noise_shot;
    vec4 noise_read;
    // Ручки варианта, смысл — у варианта (uniforms.rs, `variant_knobs`):
    //   кандидат 1 — x сила, y строгость (σ), z множитель строгости в тенях, w уровень теней (доля белого);
    //   кандидат 2 — x сила, y ширина коробки (σ), z порог сброса счёта (σ), w множитель ширины коробки в тенях.
    vec4 knobs;
    // x — множитель экспозиции r (текущая / опорная), y — предел накопления (кадров), z — порог насыщения
    // сенсора (доля белого), w — 0.
    vec4 frame_scalars;
    // x — ширина плоскости, y — высота (обе чётные), z — совмещение (0 — тождество, 1 — гомография), w — 0.
    uvec4 shape;
    // Вторая строка ручек варианта: кандидат 2 — x уровень теней (доля белого), y, z, w — 0; кандидат 1 — нули.
    vec4 knobs_extra;
} temporal_frame;

const uint TEMPORAL_ALIGNMENT_IDENTITY = 0u;
const uint TEMPORAL_ALIGNMENT_TRANSFORM = 1u;

uint temporal_width() {
    return temporal_frame.shape.x;
}

uint temporal_height() {
    return temporal_frame.shape.y;
}

// Индекс отсчёта плоскости по строкам.
uint temporal_index(uvec2 xy) {
    return xy.y * temporal_frame.shape.x + xy.x;
}

// Позиция отсчёта в квадрате 2×2 (канал модели шума): от угла ПЛОСКОСТИ. Угол полезной области на сенсоре чётный
// (isp_vulkan::plane_meaning), поэтому это и позиция в квадрате буфера (denoise_model::PlaneGeometry::quad_position
// при чётном угле).
uint temporal_quad_position(uvec2 xy) {
    return (xy.y & 1u) * 2u + (xy.x & 1u);
}

// Дисперсия одного кадра в единицах плоскости при значении y и усилении g (формула модели шума,
// noise_model::NoiseModel::variance_after_gain).
float temporal_noise_variance(uvec2 xy, float value, float gain) {
    uint position = temporal_quad_position(xy);
    return gain * temporal_frame.noise_shot[position] * max(value, 0.0) + gain * gain * temporal_frame.noise_read[position];
}

float temporal_exposure_ratio() {
    return temporal_frame.frame_scalars.x;
}

float temporal_accumulation_limit() {
    return temporal_frame.frame_scalars.y;
}

float temporal_saturation_level() {
    return temporal_frame.frame_scalars.z;
}

// Текущий отсчёт нельзя складывать: обрезан проходом уровней (v ≥ обрезки) или насыщен на сенсоре (v / g ≥ порога).
// Двойник CPU: SampleContext::current_clip и current_saturation (denoise_model::driver).
bool temporal_current_untrusted(float value, float gain, float clip_level) {
    return value >= clip_level || value / gain >= temporal_saturation_level();
}

#endif
