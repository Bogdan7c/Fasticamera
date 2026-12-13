// Проход 3b слитого шумодава: чисто пространственный {(2R+1)×(2R+1)} (`Bilateral` или `ChromaOnlyHalfRes`)
// поверх уже перенесённой во времени картинки `temporal_dn_tex` (`RGBA16F` DN):
// * без CR5 и без виньетирования гало;
// * радиус окна задаётся макросом `FUSED_SPATIAL_RADIUS` (2 для 5×5, 1 для 3×3);
// * компактный безветвевой цикл без развёртки ветвей (нет пролития регистров на Adreno 740);
// * `shared uvec2 tile_ycc` (`packHalf2x16`) + `mediump` быстрее явного `f16vec4`/`float16_t` на Adreno 740;
// * расчёт `odd_anscombe` в регистрах без лишнего массива в SLM (сохраняет высокую волновую занятость).
#extension GL_GOOGLE_include_directive : require

layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;

#ifndef FUSED_SPATIAL_RADIUS
#define FUSED_SPATIAL_RADIUS 2
#endif
#define FUSED_TILE_DIM (16 + 2 * FUSED_SPATIAL_RADIUS)
#define FUSED_TILE_STRIDE (FUSED_TILE_DIM + 1)

#define FUSED_FRAME_BINDING 4
#define FUSED_NEEDS_PLANE_MEANING
#define PLANE_MEANING_BINDING 5
#define LENS_SHADING_MAP_BINDING 6
#ifdef FUSED_OUTPUT_CELL_IMAGE
#define FUSED_FORCE_CELL_CENTRE
#endif
#include "fused_common.glsl"
#ifdef SHADER_SUMMARY_BINDING
// Сводка (flight-recorder 04): близнец `*_summary.comp` считает, что сделала чистка, по зонам кадра.
#include "fused_spatial_summary.glsl"
#endif

#ifdef FUSED_OUTPUT_CELL_IMAGE
layout(set = 0, binding = 0, rgba16f) uniform writeonly image2D cell_out;
#else
layout(set = 0, binding = 0, std430) writeonly buffer PlaneOut {
    float samples[];
} plane_out;
#endif

layout(set = 0, binding = 1) uniform texture2D temporal_dn_tex;
layout(set = 0, binding = 2) uniform utexture2D frame_count_tex;
layout(set = 0, binding = 3) uniform utexture2D current_flags_tex;

#define FHP_FLOAT mediump float
#define FHP_VEC4 mediump vec4
#define FHP_CONST(X) float(X)
shared uvec2 tile_ycc[FUSED_TILE_DIM][FUSED_TILE_STRIDE];
#define FUSED_READ_TILE(TY, TX) vec4(unpackHalf2x16(tile_ycc[TY][TX].x), unpackHalf2x16(tile_ycc[TY][TX].y))

vec4 fused_cell_to_ycc(vec4 p_dn) {
    uint cfa = plane_meaning.layout_and_policy.x;
    float r;
    float g1;
    float g2;
    float b;
    if (cfa == 0u) {
        r = p_dn.x; g1 = p_dn.y; g2 = p_dn.z; b = p_dn.w;
    } else if (cfa == 1u) {
        r = p_dn.y; g1 = p_dn.x; g2 = p_dn.w; b = p_dn.z;
    } else if (cfa == 2u) {
        r = p_dn.z; g1 = p_dn.w; g2 = p_dn.x; b = p_dn.y;
    } else {
        r = p_dn.w; g1 = p_dn.z; g2 = p_dn.y; b = p_dn.x;
    }
    float g = 0.5 * (g1 + g2);
    float dg = 0.5 * (g1 - g2);
    float y = 0.25 * (r + g1 + g2 + b);
    float cr = r - g;
    float cb = b - g;
    return vec4(y, cr, cb, dg);
}

vec4 fused_ycc_to_cell(vec4 ycc) {
    float y = ycc.x;
    float cr = ycc.y;
    float cb = ycc.z;
    float dg = ycc.w;
    float g = y - 0.25 * (cr + cb);
    float r = g + cr;
    float b = g + cb;
    float g1 = g + dg;
    float g2 = g - dg;
    uint cfa = plane_meaning.layout_and_policy.x;
    if (cfa == 0u) {
        return vec4(r, g1, g2, b);
    } else if (cfa == 1u) {
        return vec4(g1, r, b, g2);
    } else if (cfa == 2u) {
        return vec4(g2, b, r, g1);
    } else {
        return vec4(b, g2, g1, r);
    }
}

struct FusedSpatialNoise {
    float a_y_dn;
    float b_y_dn;
    float sigma_y_dn;
    float sigma_cr_dn;
    float sigma_cb_dn;
    float sigma_dg_dn;
};

FusedSpatialNoise fused_cell_ycc_noise(vec4 p_dn, vec4 gains) {
    vec4 a = FUSED_DN_SCALE * gains * fused_frame.noise_shot;
    vec4 b = (FUSED_DN_SCALE * FUSED_DN_SCALE) * gains * gains * fused_frame.noise_read;
    vec4 var = a * abs(p_dn) + b;

    uint cfa = plane_meaning.layout_and_policy.x;
    float vr;
    float vg1;
    float vg2;
    float vb;
    if (cfa == 0u) {
        vr = var.x; vg1 = var.y; vg2 = var.z; vb = var.w;
    } else if (cfa == 1u) {
        vr = var.y; vg1 = var.x; vg2 = var.w; vb = var.z;
    } else if (cfa == 2u) {
        vr = var.z; vg1 = var.w; vg2 = var.x; vb = var.y;
    } else {
        vr = var.w; vg1 = var.z; vg2 = var.y; vb = var.x;
    }

    FusedSpatialNoise out_n;
    out_n.a_y_dn = 0.0625 * (a.x + a.y + a.z + a.w);
    out_n.b_y_dn = 0.0625 * (b.x + b.y + b.z + b.w);
    out_n.sigma_y_dn = sqrt(max(0.0625 * (var.x + var.y + var.z + var.w), 1e-12));
    float var_g_mean = 0.25 * (vg1 + vg2);
    out_n.sigma_cr_dn = sqrt(max(vr + var_g_mean, 1e-12));
    out_n.sigma_cb_dn = sqrt(max(vb + var_g_mean, 1e-12));
    out_n.sigma_dg_dn = sqrt(max(var_g_mean, 1e-12));
    return out_n;
}

void fused_store_spatial_output(uvec2 cell, uint width, vec4 out_dn) {
#ifdef FUSED_OUTPUT_CELL_IMAGE
    imageStore(cell_out, ivec2(cell), out_dn);
#else
    uint x0 = cell.x * 2u;
    uint y0 = cell.y * 2u;
    uint row0 = y0 * width + x0;
    uint row1 = (y0 + 1u) * width + x0;
    vec4 out_norm = out_dn * FUSED_INV_DN_SCALE;
    plane_out.samples[row0] = out_norm.x;
    plane_out.samples[row0 + 1u] = out_norm.y;
    plane_out.samples[row1] = out_norm.z;
    plane_out.samples[row1 + 1u] = out_norm.w;
#endif
}

#ifdef SHADER_SUMMARY_BINDING
// Тело прохода вынесено из `main`, чтобы его ранние `return` не обходили `shader_summary_group_end()` с его `barrier()`:
// туда обязана дойти КАЖДАЯ нить группы. Обычный вариант собирается тем же `void main()`, что и до сводки.
void fused_spatial_body() {
#else
void main() {
#endif
    uint width = fused_frame.extent_and_flags.x;
    uint height = fused_frame.extent_and_flags.y;
    uint cw = width >> 1u;
    uint ch = height >> 1u;
    ivec2 max_cell = ivec2(int(cw) - 1, int(ch) - 1);

    uvec2 local_id = gl_LocalInvocationID.xy;
    uvec2 cell = gl_GlobalInvocationID.xy;
    uint linear_id = local_id.y * 16u + local_id.x;
    ivec2 group_origin = ivec2(gl_WorkGroupID.xy) * 16;

    vec4 orig_dn = vec4(0.0);
    // Один `texelFetch`: шаг 0 — центр 16×16, шаг 1 — гало (68 нитей для 3×3 или 144 для 5×5).
    for (uint step = 0u; step < 2u; ++step) {
        uint tx;
        uint ty;
        ivec2 load_cell;
        if (step == 0u) {
            tx = local_id.x + uint(FUSED_SPATIAL_RADIUS);
            ty = local_id.y + uint(FUSED_SPATIAL_RADIUS);
            load_cell = clamp(ivec2(cell), ivec2(0), max_cell);
        } else {
#if FUSED_SPATIAL_RADIUS == 1
            if (linear_id >= 68u) {
                break;
            }
            if (linear_id < 18u) {
                ty = 0u;
                tx = linear_id;
            } else if (linear_id < 36u) {
                ty = 17u;
                tx = linear_id - 18u;
            } else if (linear_id < 52u) {
                ty = 1u + (linear_id - 36u);
                tx = 0u;
            } else {
                ty = 1u + (linear_id - 52u);
                tx = 17u;
            }
#else
            if (linear_id >= 144u) {
                break;
            }
            if (linear_id < 40u) {
                ty = (linear_id >= 20u) ? 1u : 0u;
                tx = linear_id - ty * 20u;
            } else if (linear_id < 80u) {
                uint k = linear_id - 40u;
                uint r = (k >= 20u) ? 1u : 0u;
                ty = 18u + r;
                tx = k - r * 20u;
            } else if (linear_id < 112u) {
                uint k = linear_id - 80u;
                ty = 2u + (k >> 1u);
                tx = k & 1u;
            } else {
                uint k = linear_id - 112u;
                ty = 2u + (k >> 1u);
                tx = 18u + (k & 1u);
            }
#endif
            load_cell = clamp(
                group_origin - ivec2(FUSED_SPATIAL_RADIUS) + ivec2(int(tx), int(ty)),
                ivec2(0),
                max_cell);
        }

        vec4 dn = texelFetch(temporal_dn_tex, load_cell, 0);
        vec4 ycc = fused_cell_to_ycc(dn);
        tile_ycc[ty][tx] = uvec2(packHalf2x16(ycc.xy), packHalf2x16(ycc.zw));
        if (step == 0u) {
            orig_dn = dn;
        }
    }
    barrier();

    if (cell.x >= cw || cell.y >= ch) {
        return;
    }

    uint cy_base = local_id.y + uint(FUSED_SPATIAL_RADIUS);
    uint cx_base = local_id.x + uint(FUSED_SPATIAL_RADIUS);
    FHP_VEC4 cy = FUSED_READ_TILE(cy_base, cx_base);

    FusedCellGains center_gc = fused_exact_cell_gains_and_clip(cell);
    uint center_flags = texelFetch(current_flags_tex, ivec2(cell), 0).r;
    uint center_cbyte = texelFetch(frame_count_tex, ivec2(cell), 0).r;
    float n_eff = max(fused_decode_count_frames(center_cbyte), 1.0);
    FusedSpatialNoise cns = fused_cell_ycc_noise(orig_dn, center_gc.gains);

    float luma_strength = fused_frame.spatial_a.x;
    float chroma_strength = fused_frame.spatial_a.y;
    float shadow_boost = fused_frame.spatial_a.z;
    float shadow_level = fused_frame.spatial_a.w;
    float detail_preserve = fused_frame.spatial_b.x;
    float fresh_boost = fused_frame.shadow_and_sat.w;

    float fresh_mult = 1.0 + (fresh_boost - 1.0) / n_eff;
    float t_sh = clamp((abs(float(cy.x)) * FUSED_INV_DN_SCALE) / shadow_level, 0.0, 1.0);
    float scale = (fresh_mult / sqrt(n_eff)) * (shadow_boost + (1.0 - shadow_boost) * t_sh);
#ifdef SHADER_SUMMARY_BINDING
    // С этой точки нить — ячейка внутри кадра (нити вне кадра вышли выше): она отвечает за свою ячейку.
    ssum_active = true;
    ssum_n_eff = n_eff;
    ssum_scale = scale;
#endif

    const float SQRT_HALF_LOG2E = 0.849321800288;
    FHP_FLOAT k_sp_c = FHP_CONST((-FUSED_LOG2E * 0.5) / (1.8 * 1.8));
    FHP_FLOAT clamp8 = FHP_CONST(8.0);

    float sig_y_edge = max((cns.sigma_y_dn * scale * 2.0) / detail_preserve, 1e-4);
    FHP_FLOAT s_yedge = FHP_CONST(SQRT_HALF_LOG2E / sig_y_edge);
    float sig_cr = max(cns.sigma_cr_dn * scale * chroma_strength, 1e-4);
    FHP_FLOAT s_cr = FHP_CONST(SQRT_HALF_LOG2E / sig_cr);
    float sig_cb = max(cns.sigma_cb_dn * scale * chroma_strength, 1e-4);
    FHP_FLOAT s_cb = FHP_CONST(SQRT_HALF_LOG2E / sig_cb);

    uint clipped_mask = (center_flags >> 4u) & 0xfu;
    float clip_dn = center_gc.clip_level * FUSED_DN_SCALE;

#ifdef FUSED_SPATIAL_CHROMA_HALF
    // Smart Chroma в ОДИН компактный цикл: на накопленном фоне (`n_eff >= 3.0`) или при
    // `luma_strength == 0` зелёные G1/G2 не трогаются бит в бит; на свежих краях (`n_eff < 3.0`)
    // яркость Y чистится по готовой `cns.sigma_y_dn` без второго цикла и без `sqrt` Анскомба,
    // что убирает перерасход регистров и расхождение подгрупп (warp divergence) на Adreno 740.
    float fresh_luma_mix = (luma_strength > 0.0) ? clamp((3.0 - n_eff) * 0.5, 0.0, 1.0) : 0.0;
    if (chroma_strength == 0.0 && fresh_luma_mix == 0.0) {
#ifdef SHADER_SUMMARY_BINDING
        ssum_bypass = true;
#endif
        fused_store_spatial_output(cell, width, orig_dn);
        return;
    }

    bool do_y = fresh_luma_mix > 0.0;
    float sig_y_fresh = max((cns.sigma_y_dn * scale * luma_strength) / detail_preserve, 1e-4);
    FHP_FLOAT s_y = FHP_CONST(SQRT_HALF_LOG2E / sig_y_fresh);
    FHP_FLOAT k_sp_y = FHP_CONST((-FUSED_LOG2E * 0.5) / (1.2 * 1.2));

    FHP_FLOAT sum_w_y = FHP_CONST(0.0);
    FHP_FLOAT sum_dy = FHP_CONST(0.0);
    FHP_FLOAT sum_w_c = FHP_CONST(0.0);
    FHP_FLOAT sum_dcr = FHP_CONST(0.0);
    FHP_FLOAT sum_dcb = FHP_CONST(0.0);

    for (int dy = -FUSED_SPATIAL_RADIUS; dy <= FUSED_SPATIAL_RADIUS; ++dy) {
        uint ty = uint(int(cy_base) + dy);
        FHP_FLOAT dy2 = FHP_CONST(dy * dy);
        FHP_FLOAT sp_c_row = dy2 * k_sp_c;
        for (int dx = -FUSED_SPATIAL_RADIUS; dx <= FUSED_SPATIAL_RADIUS; ++dx) {
            uint tx = uint(int(cx_base) + dx);
            FHP_VEC4 nb = FUSED_READ_TILE(ty, tx);
            FHP_FLOAT dx2 = FHP_CONST(dx * dx);
            FHP_FLOAT dy_dn = nb.x - cy.x;

            if (do_y) {
                FHP_FLOAT sp_y = (dy2 + dx2) * k_sp_y;
                FHP_FLOAT ay_y = min(abs(dy_dn * s_y), clamp8);
                FHP_FLOAT w_y = exp2(sp_y - ay_y * ay_y);
                sum_w_y += w_y;
                sum_dy += w_y * dy_dn;
            }

            FHP_FLOAT sp_c = sp_c_row + dx2 * k_sp_c;
            FHP_FLOAT dcr = nb.y - cy.y;
            FHP_FLOAT dcb = nb.z - cy.z;
            FHP_FLOAT ay = min(abs(dy_dn * s_yedge), clamp8);
            FHP_FLOAT acr = min(abs(dcr * s_cr), clamp8);
            FHP_FLOAT acb = min(abs(dcb * s_cb), clamp8);
            FHP_FLOAT w_c = exp2(sp_c - ay * ay - acr * acr - acb * acb);
            sum_w_c += w_c;
            sum_dcr += w_c * dcr;
            sum_dcb += w_c * dcb;
        }
    }

    float y_delta_dn = do_y ? (float(sum_dy) / float(sum_w_y)) * fresh_luma_mix : 0.0;
    float cr_out = (chroma_strength == 0.0) ? float(cy.y) : (float(cy.y) + float(sum_dcr) / float(sum_w_c));
    float cb_out = (chroma_strength == 0.0) ? float(cy.z) : (float(cy.z) + float(sum_dcb) / float(sum_w_c));
#ifdef SHADER_SUMMARY_BINDING
    ssum_fresh_mix = fresh_luma_mix;
    ssum_y_cleaned = do_y;
    ssum_note_changes(
        y_delta_dn, cns.sigma_y_dn,
        cr_out - float(cy.y), cns.sigma_cr_dn,
        cb_out - float(cy.z), cns.sigma_cb_dn);
#endif

    uint cfa = plane_meaning.layout_and_policy.x;
    float g1;
    float g2;
    if (cfa == 0u) {
        g1 = orig_dn.y; g2 = orig_dn.z;
    } else if (cfa == 1u) {
        g1 = orig_dn.x; g2 = orig_dn.w;
    } else if (cfa == 2u) {
        g1 = orig_dn.w; g2 = orig_dn.x;
    } else {
        g1 = orig_dn.z; g2 = orig_dn.y;
    }
    float g1_out = (fresh_luma_mix == 0.0) ? g1 : (g1 + y_delta_dn);
    float g2_out = (fresh_luma_mix == 0.0) ? g2 : (g2 + y_delta_dn);
    float g_avg_dn = 0.5 * (g1_out + g2_out);
    float r_new = g_avg_dn + cr_out;
    float b_new = g_avg_dn + cb_out;
    vec4 clean_dn;
    if (cfa == 0u) {
        clean_dn = vec4(r_new, g1_out, g2_out, b_new);
    } else if (cfa == 1u) {
        clean_dn = vec4(g1_out, r_new, b_new, g2_out);
    } else if (cfa == 2u) {
        clean_dn = vec4(g2_out, b_new, r_new, g1_out);
    } else {
        clean_dn = vec4(b_new, g2_out, g1_out, r_new);
    }
#else
    float sigma_ans = max((luma_strength * scale) / detail_preserve, 1e-4);
    float sig_dg = max((cns.sigma_dg_dn * scale * luma_strength) / detail_preserve, 1e-4);
    FHP_FLOAT s_dg = FHP_CONST(SQRT_HALF_LOG2E / sig_dg);
    FHP_FLOAT k_sp_y = FHP_CONST((-FUSED_LOG2E * 0.5) / (1.2 * 1.2));

    bool use_ans = cns.a_y_dn > 1e-12;
    float ans_c = 0.375 * cns.a_y_dn * cns.a_y_dn + cns.b_y_dn;
    float ans_sqrt_c = sqrt(ans_c);
    float ans_scale = use_ans
        ? (2.0 / cns.a_y_dn)
        : inversesqrt(max(cns.b_y_dn, 1e-12));
    // Множитель `ans_scale` храним в highp, чтобы `2/a` не переполнил fp16 на синтетике без shot noise.
    float s_ans = (SQRT_HALF_LOG2E * ans_scale) / sigma_ans;
    float cy_y = float(cy.x);
    float ans_mag_c = sqrt(cns.a_y_dn * abs(cy_y) + ans_c) - ans_sqrt_c;
    float ans_u_c = use_ans ? ((cy_y < 0.0) ? -ans_mag_c : ((cy_y > 0.0) ? ans_mag_c : 0.0)) : cy_y;

    FHP_FLOAT sum_w_y = FHP_CONST(0.0);
    FHP_FLOAT sum_dy = FHP_CONST(0.0);
    FHP_FLOAT sum_w_dg = FHP_CONST(0.0);
    FHP_FLOAT sum_ddg = FHP_CONST(0.0);
    FHP_FLOAT sum_w_c = FHP_CONST(0.0);
    FHP_FLOAT sum_dcr = FHP_CONST(0.0);
    FHP_FLOAT sum_dcb = FHP_CONST(0.0);

    for (int dy = -FUSED_SPATIAL_RADIUS; dy <= FUSED_SPATIAL_RADIUS; ++dy) {
        uint ty = uint(int(cy_base) + dy);
        FHP_FLOAT dy2 = FHP_CONST(dy * dy);
        FHP_FLOAT sp_c_row = dy2 * k_sp_c;
        FHP_FLOAT sp_y_row = dy2 * k_sp_y;
        for (int dx = -FUSED_SPATIAL_RADIUS; dx <= FUSED_SPATIAL_RADIUS; ++dx) {
            uint tx = uint(int(cx_base) + dx);
            FHP_VEC4 nb = FUSED_READ_TILE(ty, tx);
            float nb_y = float(nb.x);
            float ans_mag_n = sqrt(cns.a_y_dn * abs(nb_y) + ans_c) - ans_sqrt_c;
            float ans_u_n = use_ans ? ((nb_y < 0.0) ? -ans_mag_n : ((nb_y > 0.0) ? ans_mag_n : 0.0)) : nb_y;
            FHP_FLOAT dx2 = FHP_CONST(dx * dx);
            FHP_FLOAT sp_c = sp_c_row + dx2 * k_sp_c;
            FHP_FLOAT sp_y = sp_y_row + dx2 * k_sp_y;
            FHP_FLOAT dy_dn = nb.x - cy.x;
            FHP_FLOAT dcr = nb.y - cy.y;
            FHP_FLOAT dcb = nb.z - cy.z;
            FHP_FLOAT ddg = nb.w - cy.w;
            FHP_FLOAT au = min(abs(FHP_CONST((ans_u_n - ans_u_c) * s_ans)), clamp8);
            FHP_FLOAT adg = min(abs(ddg * s_dg), clamp8);
            FHP_FLOAT ay = min(abs(dy_dn * s_yedge), clamp8);
            FHP_FLOAT acr = min(abs(dcr * s_cr), clamp8);
            FHP_FLOAT acb = min(abs(dcb * s_cb), clamp8);
            FHP_FLOAT e_y = sp_y - au * au;
            FHP_FLOAT w_y = exp2(e_y);
            FHP_FLOAT w_dg = exp2(e_y - adg * adg);
            FHP_FLOAT w_c = exp2(sp_c - ay * ay - acr * acr - acb * acb);
            sum_w_y += w_y;
            sum_dy += w_y * dy_dn;
            sum_w_dg += w_dg;
            sum_ddg += w_dg * ddg;
            sum_w_c += w_c;
            sum_dcr += w_c * dcr;
            sum_dcb += w_c * dcb;
        }
    }

    float y_out = (luma_strength == 0.0) ? float(cy.x) : (float(cy.x) + float(sum_dy) / float(sum_w_y));
    float dg_out = (luma_strength == 0.0) ? float(cy.w) : (float(cy.w) + float(sum_ddg) / float(sum_w_dg));
    float cr_out = (chroma_strength == 0.0) ? float(cy.y) : (float(cy.y) + float(sum_dcr) / float(sum_w_c));
    float cb_out = (chroma_strength == 0.0) ? float(cy.z) : (float(cy.z) + float(sum_dcb) / float(sum_w_c));
#ifdef SHADER_SUMMARY_BINDING
    ssum_y_cleaned = (luma_strength != 0.0);
    ssum_note_changes(
        y_out - float(cy.x), cns.sigma_y_dn,
        cr_out - float(cy.y), cns.sigma_cr_dn,
        cb_out - float(cy.z), cns.sigma_cb_dn);
#endif
    vec4 clean_dn = fused_ycc_to_cell(vec4(y_out, cr_out, cb_out, dg_out));
#endif

    vec4 final_dn = vec4(
        ((clipped_mask & 1u) != 0u || orig_dn.x >= clip_dn) ? orig_dn.x : clean_dn.x,
        ((clipped_mask & 2u) != 0u || orig_dn.y >= clip_dn) ? orig_dn.y : clean_dn.y,
        ((clipped_mask & 4u) != 0u || orig_dn.z >= clip_dn) ? orig_dn.z : clean_dn.z,
        ((clipped_mask & 8u) != 0u || orig_dn.w >= clip_dn) ? orig_dn.w : clean_dn.w);
#ifdef SHADER_SUMMARY_BINDING
    ssum_clipped_kept = (clipped_mask & 0xfu) != 0u || any(greaterThanEqual(orig_dn, vec4(clip_dn)));
#endif
    fused_store_spatial_output(cell, width, final_dn);
}

#ifdef SHADER_SUMMARY_BINDING
void main() {
    shader_summary_group_begin();
    fused_spatial_body();
    ssum_flush();
    shader_summary_group_end();
}
#endif
