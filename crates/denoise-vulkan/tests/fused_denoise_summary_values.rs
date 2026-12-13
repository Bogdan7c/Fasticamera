//! Числа сводок стадий шумодава (flight-recorder 04, слой `denoise`) на реальном GPU (RADV, validation): что стадии
//! насчитали по зонам кадра СОВПАДАЕТ с тем, что в кадре на самом деле происходило.
//!
//! Что доказываем (результат, а не вызов):
//! 1. **Движение.** Объект с текстурой, сдвинутый на несколько пикселей за кадр, отвергается ровно в зонах, которые его
//!    накрывают (`denoise_temporal.rejected_cells`), и не отвергается вдали от него.
//! 2. **Скрытое смешивание.** Фон + малоконтрастная текстура, сдвинутая на доли пикселя (отличие < 2σ): её зоны почти не
//!    отвергнуты, но средний `d2` принятых ячеек явно выше, чем у фона — сводка видит то, чего порог «отвергнуто» не видит.
//! 3. **Свежие ячейки.** Ячейки, где пространственный проход чистит яркость (`y_cleaned_cells`), — те же, где выдача
//!    накопила меньше трёх кадров (`n_lt3_cells`), зона в зону.
//! 4. **Горячие пиксели.** Внедрённые горячие/холодные пиксели посчитаны в тех зонах, где лежат, и заменены в картинке.
//! 5. **Разбиение.** Каждая ячейка кадра попадает ровно в одну категорию временной стадии и стадии выдачи.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use denoise_vulkan::{DenoiseStageCollect, DenoiseSummaryStage};
use support::summary_rig::{RigConfig, SummaryRig, ZoneTable, cells_in, collect, noisy_frame};

const SENSOR: (u32, u32) = (256, 192);

/// Хэш-текстура объекта: значение в долях сигнала, привязано к координатам ОБЪЕКТА (двигается вместе с ним).
fn object_texture(u: i64, v: i64) -> f32 {
    let mut hash = (u as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (v as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
    hash = (hash ^ (hash >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    0.10 + 0.70 * ((hash >> 40) as f32 / (1_u64 << 24) as f32)
}

/// Фон: плавный наклон 0,18..0,30 (без резких деталей: ложных отказов нет).
fn background(x: u32, y: u32) -> f32 {
    0.18 + 0.0004 * x as f32 + 0.0003 * y as f32
}

#[test]
fn a_textured_object_moving_several_pixels_is_rejected_in_exactly_the_zones_that_cover_it() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SENSOR));
    rig.gpu.ensure_denoise_summaries().unwrap();
    let params = rig.params().clone();
    // Объект 96×64 пикселя сенсора (48×32 ячейки), сдвиг +6 пикселей за кадр (3 ячейки).
    let object = |frame: u32| (40 + 6 * i64::from(frame), 60_i64, 96_i64, 64_i64);
    let frame_codes = |frame: u32| {
        let (left, top, width, height) = object(frame);
        noisy_frame(SENSOR, &params, 500 + u64::from(frame), |x, y| {
            let (x, y) = (i64::from(x), i64::from(y));
            if x >= left && x < left + width && y >= top && y < top + height {
                object_texture(x - left, y - top)
            } else {
                background(x as u32, y as u32)
            }
        })
    };
    rig.step(&frame_codes(0), collect(8, 6));
    let step = rig.step(&frame_codes(1), collect(8, 6));
    assert!(matches!(
        step.summaries.unwrap().temporal,
        DenoiseStageCollect::Ready(_)
    ));
    let temporal = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Temporal);
    let rejected = temporal.field("rejected_cells");
    let full = temporal.field("full_trust_cells");
    // Область, где в двух кадрах лежат разные тексели: объединение двух положений объекта (в ячейках).
    let (left0, top, width, height) = object(0);
    let (left1, ..) = object(1);
    let union = (left0 / 2, left1 / 2 + width / 2, top / 2, top / 2 + height / 2);
    let in_union = |x: u32, y: u32| {
        let (x, y) = (i64::from(x), i64::from(y));
        x >= union.0 && x < union.1 && y >= union.2 && y < union.3
    };
    // Окно проверки 3×3 размазывает отказ не дальше чем на ячейку за границу объекта.
    let dilated_union = |x: u32, y: u32| {
        let (x, y) = (i64::from(x), i64::from(y));
        x >= union.0 - 1 && x < union.1 + 1 && y >= union.2 - 1 && y < union.3 + 1
    };
    let near_union = |x: u32, y: u32| {
        let (x, y) = (i64::from(x), i64::from(y));
        x >= union.0 - 2 && x < union.1 + 2 && y >= union.2 - 2 && y < union.3 + 2
    };
    let (mut covered_zones, mut free_zones, mut edge_zones) = (0, 0, 0);
    let (mut free_cells, mut free_full) = (0_u64, 0_u64);
    for (zone, rect) in temporal.rects().into_iter().enumerate() {
        let cells = rect.units();
        let moving = cells_in(rect, in_union);
        let moving_dilated = cells_in(rect, dilated_union);
        // В любой зоне: отвергнуто почти всё, что движется, и не больше, чем движется (с ячейкой запаса по краю).
        assert!(
            rejected[zone] * 100 >= moving * 85,
            "зона {zone}: движется {moving} ячеек, отвергнуто только {}",
            rejected[zone]
        );
        assert!(
            rejected[zone] <= moving_dilated + cells / 50,
            "зона {zone}: отвергнуто {} при {moving_dilated} движущихся с запасом",
            rejected[zone]
        );
        if moving * 10 >= cells * 9 {
            covered_zones += 1;
        } else if cells_in(rect, near_union) == 0 {
            free_zones += 1;
            free_cells += cells;
            free_full += full[zone];
        } else {
            edge_zones += 1;
        }
    }
    assert!(
        free_full * 100 >= free_cells * 97,
        "вдали от объекта доверие полное почти везде: {free_full} из {free_cells}"
    );
    assert!(
        covered_zones >= 3 && edge_zones >= 6 && free_zones >= 8,
        "сцена содержательна: накрытых {covered_zones}, краевых {edge_zones}, свободных {free_zones}"
    );
    support::assert_no_validation_errors(&context);
}

/// Средний `d2` принятых ячеек зоны (сумма / (64 × число принятых)); `None` — принятых нет.
fn accepted_mean_d2(temporal: &ZoneTable, zone: usize) -> Option<f64> {
    let accepted = temporal.field("full_trust_cells")[zone] + temporal.field("partial_trust_cells")[zone];
    (accepted > 0).then(|| {
        temporal.field("accepted_d2_q64_sum")[zone] as f64
            / (f64::from(denoise_vulkan::TEMPORAL_ACCEPTED_D2_SCALE) * accepted as f64)
    })
}

#[test]
fn a_faint_texture_shifting_by_a_fraction_of_a_pixel_is_blended_but_its_zones_show_a_higher_d2_than_the_background() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SENSOR));
    rig.gpu.ensure_denoise_summaries().unwrap();
    let params = rig.params().clone();
    // Пятно 140×80 пикселей сенсора: синусоида яркости (период 20 px, размах 0,12) едет на 0,5 px за кадр. Разница
    // кадров на пиксель — не больше 0,019 при σ ≈ 0,019 (меньше 2σ): объект для порога «отвергнуто» невидим.
    let patch = (60_u32..200, 40_u32..120);
    let frame_codes = |frame: u32| {
        noisy_frame(SENSOR, &params, 900 + u64::from(frame), |x, y| {
            if patch.0.contains(&x) && patch.1.contains(&y) {
                let phase = (x as f32 - 0.5 * frame as f32) * std::f32::consts::TAU / 20.0;
                0.30 + 0.12 * phase.sin()
            } else {
                0.30
            }
        })
    };
    for frame in 0..3_u32 {
        let step = rig.step(&frame_codes(frame), collect(8, 6));
        if frame == 0 {
            continue;
        }
        assert!(matches!(
            step.summaries.unwrap().temporal,
            DenoiseStageCollect::Ready(_)
        ));
        let temporal = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Temporal);
        let in_patch = |x: u32, y: u32| patch.0.contains(&(x * 2)) && patch.1.contains(&(y * 2));
        let near_patch = |x: u32, y: u32| (26..104).contains(&x) && (16..64).contains(&y);
        let (mut patch_d2, mut background_d2) = (Vec::new(), Vec::new());
        // Доля веса истории (сколько истории вошло в ячейку) и отказов — по зонам пятна и по зонам фона.
        let (mut patch_weight, mut patch_rejected, mut patch_cells) = (0_u64, 0_u64, 0_u64);
        let (mut background_weight, mut background_cells) = (0_u64, 0_u64);
        for (zone, rect) in temporal.rects().into_iter().enumerate() {
            let cells = rect.units();
            let Some(d2) = accepted_mean_d2(&temporal, zone) else {
                continue;
            };
            if cells_in(rect, in_patch) * 100 >= cells * 95 {
                patch_d2.push(d2);
                patch_weight += temporal.field("weight_q1023_sum")[zone];
                patch_rejected += temporal.field("rejected_cells")[zone];
                patch_cells += cells;
            } else if cells_in(rect, near_patch) == 0 {
                background_d2.push(d2);
                background_weight += temporal.field("weight_q1023_sum")[zone];
                background_cells += cells;
            }
        }
        assert!(
            patch_d2.len() >= 4 && background_d2.len() >= 8,
            "кадр {frame}: зон пятна {}, фона {}",
            patch_d2.len(),
            background_d2.len()
        );
        let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
        let (patch_mean, background_mean) = (mean(&patch_d2), mean(&background_d2));
        // Замер (RADV, продуктовый пресет): у чистого шума `max(d2_cell, d2_patch)` ≈ 1,33–1,40, а не 1.
        eprintln!(
            "кадр {frame}: d2 принятых — пятно {patch_mean:.3} ({} зон), фон {background_mean:.3} ({} зон); отвергнуто в \
             пятне {patch_rejected} из {patch_cells}",
            patch_d2.len(),
            background_d2.len()
        );
        assert!(
            background_mean > 1.0,
            "кадр {frame}: у шума максимум двух оценок не меньше среднего квадрата (≥ 1): {background_mean:.3}"
        );
        assert!(
            patch_mean > 1.8 * background_mean && patch_mean > background_mean + 1.0,
            "кадр {frame}: d2 пятна {patch_mean:.3} обязан явно превышать фон {background_mean:.3}"
        );
        assert!(
            patch_rejected * 50 <= patch_cells,
            "кадр {frame}: пятно смешивается, а не отвергается: {patch_rejected} из {patch_cells}"
        );
        // Смешивание реально идёт: средний вес истории пятна не меньше 70 % фонового (замер: 79–100 %; частичное доверие
        // у ячеек с d2 > 4 слегка снижает вес, но не обнуляет его).
        assert!(
            patch_weight * background_cells * 100 >= background_weight * patch_cells * 70,
            "кадр {frame}: вес истории пятна {patch_weight}/{patch_cells} против фона {background_weight}/{background_cells}"
        );
    }
    support::assert_no_validation_errors(&context);
}

const SMALL_SENSOR: (u32, u32) = (128, 96);

#[test]
fn luma_cleaned_cells_of_the_spatial_pass_are_the_fresh_cells_of_the_readout_zone_for_zone() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SMALL_SENSOR));
    rig.gpu.ensure_denoise_summaries().unwrap();
    let params = rig.params().clone();
    let preset = support::summary_rig::product_preset();
    assert_eq!(
        preset.spatial_params.luma_strength.value(),
        1.0,
        "продуктовый пресет: чистка яркости свежих ячеек включена (luma_strength = 1.0)"
    );
    // Объект 40×24 px едет на 6 px за кадр: на последнем кадре свежие ячейки — только вокруг него.
    let object = |frame: u32| (8 + 6 * i64::from(frame), 28_i64, 40_i64, 24_i64);
    let frame_codes = |frame: u32| {
        let (left, top, width, height) = object(frame);
        noisy_frame(SMALL_SENSOR, &params, 1300 + u64::from(frame), |x, y| {
            let (x, y) = (i64::from(x), i64::from(y));
            if x >= left && x < left + width && y >= top && y < top + height {
                object_texture(x - left, y - top)
            } else {
                background(x as u32, y as u32)
            }
        })
    };
    let mut last = None;
    for frame in 0..7 {
        last = Some(rig.step(&frame_codes(frame), collect(2, 3)));
    }
    let summaries = last.unwrap().summaries.unwrap();
    assert!(matches!(summaries.readout, DenoiseStageCollect::Ready(_)));
    assert!(matches!(summaries.spatial, DenoiseStageCollect::Ready(_)));
    let readout = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Readout);
    let spatial = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Spatial);
    // Прямоугольники зон двух стадий совпадают (группы 32×2 и 16×16 делят кадр 64×48 ячеек одинаково при сетке 2×3).
    assert_eq!(
        readout.rects(),
        spatial.rects(),
        "зоны сравнимы только при одинаковых прямоугольниках"
    );
    let fresh_readout = readout.field("n_lt3_cells");
    let fresh_spatial = spatial.field("n_lt3_cells");
    let cleaned = spatial.field("y_cleaned_cells");
    assert_eq!(
        cleaned, fresh_readout,
        "чистка яркости = свежие ячейки выдачи, зона в зону"
    );
    assert_eq!(
        fresh_spatial, fresh_readout,
        "одно определение «свежей» ячейки у обеих стадий"
    );
    assert_eq!(
        spatial.field("n_eff_q2_sum"),
        readout.field("n_eff_q2_sum"),
        "одно и то же накопление кадров по зонам"
    );
    let mix = spatial.field("fresh_luma_mix_q255_sum");
    for (zone, &count) in cleaned.iter().enumerate() {
        assert_eq!(
            mix[zone] > 0,
            count > 0,
            "зона {zone}: доля чистки яркости только там, где чистили"
        );
    }
    assert!(
        cleaned.iter().any(|&count| count > 0) && cleaned.contains(&0),
        "сцена содержательна: свежие ячейки есть не везде: {cleaned:?}"
    );
    assert_eq!(spatial.total("bypass_cells"), 0, "цвет включён: пропуска нет");
    assert!(spatial.total("chroma_change_q64_sum") > 0, "чистка цвета что-то меняет");
    support::assert_no_validation_errors(&context);
}

#[test]
fn injected_hot_and_cold_pixels_are_counted_in_their_zones_and_repaired_in_the_picture() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SMALL_SENSOR));
    rig.gpu.ensure_denoise_summaries().unwrap();
    let params = rig.params().clone();
    // Горячие (яркие) и холодные (чёрные) отсчёты на плавном фоне 0,18..0,30, далеко друг от друга и от краёв кадра.
    let hot = [(30_u32, 20_u32), (90, 60), (50, 41), (101, 11)];
    let cold = [(20_u32, 70_u32), (77, 33)];
    let frame_codes = |frame: u64| {
        noisy_frame(SMALL_SENSOR, &params, 1700 + frame, |x, y| {
            if hot.contains(&(x, y)) {
                0.90
            } else if cold.contains(&(x, y)) {
                0.0
            } else {
                background(x, y)
            }
        })
    };
    for frame in 0..2 {
        let step = rig.step(&frame_codes(frame), collect(4, 4));
        assert!(matches!(step.summaries.unwrap().hot, DenoiseStageCollect::Ready(_)));
        let table = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Hot);
        let injected = hot.iter().chain(&cold).collect::<Vec<_>>();
        let expected_in_zone: Vec<u64> = table
            .rects()
            .into_iter()
            .map(|rect| {
                injected
                    .iter()
                    .filter(|(x, y)| (rect.x0..rect.x1).contains(&(x / 2)) && (rect.y0..rect.y1).contains(&(y / 2)))
                    .count() as u64
            })
            .collect();
        assert!(
            expected_in_zone.iter().filter(|&&count| count > 0).count() >= 3,
            "сцена содержательна: выбросы лежат минимум в трёх зонах: {expected_in_zone:?}"
        );
        assert_eq!(
            table.field("replaced_px"),
            expected_in_zone,
            "кадр {frame}: замены по зонам"
        );
        assert_eq!(table.total("hot_px"), hot.len() as u64, "кадр {frame}");
        assert_eq!(table.total("cold_px"), cold.len() as u64, "кадр {frame}");
        assert_eq!(
            table.total("kept_by_support_px"),
            0,
            "кадр {frame}: выбросы одиночные, поддержки нет"
        );
        assert_eq!(table.total("static_map_px"), 0, "кадр {frame}: карты дефектов нет");
        assert_eq!(table.total("patch_overflow_cells"), 0, "кадр {frame}");
        assert_eq!(
            table.field("patched_cells"),
            expected_in_zone,
            "кадр {frame}: по одному патчу на ячейку с выбросом (все в разных ячейках)"
        );
        assert!(table.total("suspect_px") >= table.total("replaced_px"));
        // В картинке выбросы заменены: значение ближе к соседям своего цвета (±2 пикселя), чем к внедрённому 0,9 / 0,0.
        // Мозаика — в балансе белого (R ×2, B ×1,67), поэтому сравнивать надо со СВОИМИ соседями, а не с фоном.
        let mosaic = step.mosaic_bits;
        let width = SMALL_SENSOR.0 as usize;
        let at = |x: u32, y: u32| f32::from_bits(mosaic[y as usize * width + x as usize]);
        for &(x, y) in hot.iter().chain(&cold) {
            let neighbours = [at(x - 2, y), at(x + 2, y), at(x, y - 2), at(x, y + 2)];
            let expected = neighbours.iter().sum::<f32>() / 4.0;
            let value = at(x, y);
            assert!(
                (value - expected).abs() < 0.15,
                "кадр {frame}: пиксель ({x}, {y}) после чистки {value:.3}, соседи своего цвета {expected:.3}"
            );
        }
    }
    support::assert_no_validation_errors(&context);
}

#[test]
fn every_cell_of_the_frame_lands_in_exactly_one_category_of_the_temporal_and_readout_stages() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SMALL_SENSOR));
    rig.gpu.ensure_denoise_summaries().unwrap();
    let params = rig.params().clone();
    let object = |frame: u32| (10 + 6 * i64::from(frame), 20_i64, 40_i64, 30_i64);
    let frame_codes = |frame: u32| {
        let (left, top, width, height) = object(frame);
        noisy_frame(SMALL_SENSOR, &params, 2100 + u64::from(frame), |x, y| {
            let (x, y) = (i64::from(x), i64::from(y));
            if x >= left && x < left + width && y >= top && y < top + height {
                object_texture(x - left, y - top)
            } else {
                // Пересвеченная полоса: ячейки без доверия к истории.
                if y >= 80 { 1.2 } else { background(x as u32, y as u32) }
            }
        })
    };
    let cell_count = u64::from(rig.output_cells().0) * u64::from(rig.output_cells().1);
    for frame in 0..4 {
        let step = rig.step(&frame_codes(frame), collect(3, 3));
        let summaries = step.summaries.unwrap();
        let readout = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Readout);
        let readout_categories = [
            "restart_cells",
            "fresh_cells",
            "all_clipped_cells",
            "no_projection_cells",
            "memory_cells",
            "mixed_clip_cells",
        ];
        assert_eq!(
            readout_categories.iter().map(|name| readout.total(name)).sum::<u64>(),
            cell_count,
            "кадр {frame}: выдача — каждая ячейка в одной категории"
        );
        if frame == 0 {
            assert_eq!(
                summaries.temporal,
                DenoiseStageCollect::NotRun,
                "рестарт не запускает обновление памяти"
            );
            assert_eq!(
                readout.total("restart_cells"),
                cell_count,
                "первый кадр — рестарт у всех ячеек"
            );
            continue;
        }
        let temporal = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Temporal);
        let temporal_categories = [
            "restart_cells",
            "full_trust_cells",
            "partial_trust_cells",
            "rejected_cells",
            "unexplained_cells",
            "no_history_cells",
            "out_of_frame_cells",
            "saturated_cells",
        ];
        assert_eq!(
            temporal_categories.iter().map(|name| temporal.total(name)).sum::<u64>(),
            cell_count,
            "кадр {frame}: обновление памяти — каждая ячейка якоря в одной категории"
        );
        assert!(
            temporal.total("saturated_cells") > 0,
            "кадр {frame}: пересвеченная полоса видна"
        );
        assert!(
            temporal.total("rejected_cells") > 0,
            "кадр {frame}: движущийся объект виден"
        );
        assert_eq!(
            temporal.total("restart_cells") + temporal.total("rebase_cells"),
            0,
            "обычное сложение"
        );
    }
    support::assert_no_validation_errors(&context);
}
