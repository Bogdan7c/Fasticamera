// Сводка выдачи очищенной картинки (flight-recorder 04, стадия `denoise_readout`, слой `denoise`): проход 3a слитого
// шумодава, только временной выход (`fused_output_temporal_only_cell_summary.comp`). Подключается ТОЛЬКО внутри
// `#ifdef SHADER_SUMMARY_BINDING` из `fused_output_spatial_main.glsl` после `fused_common.glsl`. Механизм зон — `shader_summary.glsl`
// из `gpu-vulkan`; здесь — смысл девяти полей и их подсчёт. Картинку это не меняет.
//
// Единица стадии — ЯЧЕЙКА 2×2 В СЕТКЕ ТЕКУЩЕГО КАДРА (куда пишется очищенная картинка); группа 32×2 ячеек. Режим кадра читается
// ИЗ UNIFORM-БЛОКА, как его видит шейдер (GPU-решатель мог пропатчить его после записи CPU).
//
// Поля (порядок = номер поля; имена зеркалят `DENOISE_READOUT_SUMMARY_FIELD_NAMES` в `fused/denoise_summary/fields.rs`).
// Каждая ячейка попадает РОВНО В ОДНО из полей 0..=5 (источник выдачи), а поля 6..=8 — отдельные меры её «возраста»:
//   0 restart_cells         — режим 1 (рестарт или откат на GPU): выдана память, в которую только что записан кадр;
//   1 fresh_cells           — выдан только текущий кадр: накопленной истории здесь ≤ 1 кадра или она пересвечена;
//   2 all_clipped_cells     — все четыре отсчёта кадра пересвечены: выдан кадр как есть, история не используется;
//   3 no_projection_cells   — ячейка не проецируется в якорь (вне окна истории): выдан кадр как есть;
//   4 memory_cells          — выдана накопленная память целиком (кадр не пересвечен нигде) — а также режим 2 (мягкая
//                             перевязка), где выдаётся память в сетке этого кадра;
//   5 mixed_clip_cells      — смесь: пересвеченные отсчёты взяты из кадра, остальные — из истории;
//   6 n_lt3_cells           — ячеек, у которых накоплено меньше трёх кадров (те же «свежие» ячейки, что чистит
//                             пространственный проход: `n_lt3_cells` стадии `denoise_spatial` обязано совпасть с ним);
//   7 at_limit_cells        — ячеек, накопивших предел кадров (`accumulation limit`, `temporal_params.x`): дальше
//                             шумодав уже не снижает шум; значение счёта хранится в полукадровых шагах, поэтому «на
//                             пределе» = число кадров > предел − 0,25;
//   8 n_eff_q2_sum          — сумма `round(2 × кадров)` по ячейкам (число кадров ≤ 64 → вклад ≤ 128): среднее число
//                             накопленных кадров по зоне = сумма / (2 × ячеек зоны).
// Число кадров — то же, что кодирует `frame_count_out` (байт счёта, `fused_decode_count_frames`).
//
// Запас `u32`: вклад одной ячейки ≤ 128, зона 4K 1×1 — 2 073 600 ячеек → ≤ 2,7·10⁸ (запас ×16).
#ifndef SHADER_SUMMARY_FIELDS
#error "обёртка сводки выдачи обязана определить SHADER_SUMMARY_FIELDS 9"
#endif
#if SHADER_SUMMARY_FIELDS != 9
#error "у сводки выдачи ровно 9 полей"
#endif
#include "shader_summary.glsl"

const uint RSUM_RESTART_CELLS = 0u;
const uint RSUM_FRESH_CELLS = 1u;
const uint RSUM_ALL_CLIPPED_CELLS = 2u;
const uint RSUM_NO_PROJECTION_CELLS = 3u;
const uint RSUM_MEMORY_CELLS = 4u;
const uint RSUM_MIXED_CLIP_CELLS = 5u;
const uint RSUM_N_LT3_CELLS = 6u;
const uint RSUM_AT_LIMIT_CELLS = 7u;
const uint RSUM_N_EFF_Q2_SUM = 8u;

// Пока нить не дошла до решения (вне картинки), класса нет.
const uint RSUM_CLASS_NONE = 0xffffffffu;
uint rsum_class = RSUM_CLASS_NONE;

// Складывает наблюдения нити. `cbyte` — байт счёта, который шейдер записал в `frame_count_out`.
void rsum_flush(uint cbyte) {
    if (rsum_class == RSUM_CLASS_NONE) {
        return;
    }
    float frames = fused_decode_count_frames(cbyte);
    shader_summary_add(rsum_class, 1u);
    shader_summary_add(RSUM_N_LT3_CELLS, frames < 3.0 ? 1u : 0u);
    shader_summary_add(RSUM_AT_LIMIT_CELLS, frames > fused_frame.temporal_params.x - 0.25 ? 1u : 0u);
    shader_summary_add(RSUM_N_EFF_Q2_SUM, uint(frames * 2.0 + 0.5));
}
