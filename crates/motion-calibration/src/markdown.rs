//! Markdown-отчёт замера для отчёта сессии: главная таблица по сериям и пояснительные таблицы.
//! Только форматирование: расчётов здесь нет. Нет числа — «—», нечисла не печатаются.

use std::fmt::Write as _;

use crate::axes_fit::AxesVerdict;
use crate::clock_scan::ClockScanResult;
use crate::report::{AxesResult, FailedSeries, MotionClass, MotionReport, SeriesReport, StabilizationAbsorbed};
use crate::stats::Quantiles;

const MISSING: &str = "—";

fn number(value: Option<f64>, digits: usize) -> String {
    value
        .filter(|value| value.is_finite())
        .map_or_else(|| MISSING.to_owned(), |value| format!("{value:.digits$}"))
}

fn slash(values: &[Option<f64>], digits: usize) -> String {
    values
        .iter()
        .map(|value| number(*value, digits))
        .collect::<Vec<_>>()
        .join(" / ")
}

fn class_name(class: MotionClass) -> &'static str {
    match class {
        MotionClass::Still => "покой",
        MotionClass::HandShake => "дрожь рук",
        MotionClass::SlowMotion => "медленное",
        MotionClass::FastMotion => "быстрое",
        MotionClass::Unknown => "нет данных",
    }
}

fn percent(value: Option<f64>) -> String {
    value.map_or_else(|| MISSING.to_owned(), |value| format!("{:.1} %", value * 100.0))
}

fn clock_cell(report: &SeriesReport) -> String {
    match &report.clock.scan {
        ClockScanResult::Estimated {
            best_offset_ms,
            at_range_edge,
            ..
        } => {
            let mut cell = format!("{best_offset_ms:+.1}");
            if report.clock.stabilization_interferes {
                cell.push_str(" (стаб. мешает)");
            }
            if *at_range_edge {
                cell.push_str(" (край диапазона)");
            }
            cell
        }
        ClockScanResult::NotEstimated { .. } => MISSING.to_owned(),
    }
}

fn focal_cell(report: &SeriesReport) -> String {
    match &report.axes {
        AxesResult::Fitted(fit) => {
            let verdict = match fit.verdict {
                AxesVerdict::Consistent => "ок",
                AxesVerdict::FocalOff => "фокус не тот",
                AxesVerdict::AxesMismatch => "ОСИ НЕ СОВПАДАЮТ",
            };
            format!("{:.3} ({verdict})", fit.focal_ratio)
        }
        AxesResult::NotFitted(_) => MISSING.to_owned(),
    }
}

fn absorbed_value(absorbed: &StabilizationAbsorbed) -> String {
    match absorbed {
        StabilizationAbsorbed::Measured { fraction, .. } => percent(Some(*fraction)),
        StabilizationAbsorbed::NotMeasured { .. } => MISSING.to_owned(),
    }
}

fn absorbed_cell(report: &SeriesReport) -> String {
    format!(
        "{} / {}",
        absorbed_value(&report.stabilization_absorbed),
        absorbed_value(&report.stabilization_absorbed_product_path)
    )
}

fn pair_quantiles(quantiles: &Quantiles, digits: usize) -> String {
    slash(&[quantiles.p50, quantiles.p90], digits)
}

fn main_table(out: &mut String, series: &[SeriesReport]) {
    out.push_str(
        "| Серия | Камера | Сцена | Класс | Пар (годных/без правды/всего) | \\|Сдвиг\\| картинки p50/p90, px | \\|Сдвиг\\| гироскопа p50, px \
         | Остаток центр p50/p90/max, px | Остаток центр к пути продукта p50/p90, px | Края p50/p90, px | Верх−низ (картинка) p50/p90, px | Погашено стабилизацией (правда / путь продукта) \
         | Сдвиг часов, мс | Эфф. фокус / профиль | Выбросы плиток | Движущееся (блоки) p50/p90 | Мерцание p50 |\n",
    );
    out.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for report in series {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {}/{}/{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {}{} |",
            report.series_id,
            report.camera,
            report.scene,
            class_name(report.motion_class),
            report.pairs.usable,
            report.pairs.no_truth,
            report.pairs.adjacent,
            pair_quantiles(&report.image_shift, 2),
            number(report.gyro_shift.p50, 2),
            slash(
                &[
                    report.residual.center.p50,
                    report.residual.center.p90,
                    report.residual.center.max
                ],
                2
            ),
            pair_quantiles(&report.residual.center_vs_product_path, 2),
            pair_quantiles(&report.residual.edges, 2),
            pair_quantiles(&report.shutter.image_top_minus_bottom, 2),
            absorbed_cell(report),
            clock_cell(report),
            focal_cell(report),
            percent(report.outlier_tile_share),
            report
                .moving_block_share
                .p50
                .map_or(MISSING.to_owned(), |value| percent(Some(value)))
                + " / "
                + &percent(report.moving_block_share.p90),
            percent(report.flicker.swing.p50),
            if report.flicker.flagged { " ⚠" } else { "" },
        );
    }
}

fn camera_table(out: &mut String, report: &MotionReport) {
    out.push_str("\n### По камерам\n\n| Камера | Серий | Сдвиг часов, мс (медиана) | Разброс между сериями, мс | Погашено стабилизацией (медиана) | Эфф. фокус / профиль (медиана) | Серии с неверными осями |\n|---|---|---|---|---|---|---|\n");
    for camera in &report.summary.cameras {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} |",
            camera.camera,
            camera.series,
            number(camera.clock_median_ms, 2),
            number(camera.clock_spread_ms, 2),
            percent(camera.stabilization_absorbed_median),
            number(camera.focal_ratio_median, 3),
            if camera.axes_mismatch_series.is_empty() {
                MISSING.to_owned()
            } else {
                camera.axes_mismatch_series.join(", ")
            },
        );
    }
}

fn shutter_table(out: &mut String, series: &[SeriesReport]) {
    out.push_str("\n### Перекос затвора: хватает ли одного переноса на кадр\n\nОстаток гироскоп→картинка в серединах верхней и нижней трети (среднеквадратичный по двум точкам), px.\n\n| Серия | Камера | Одна полоса p50/p90 | 8 полос p50/p90 | Выигрыш полос по медиане | Верх−низ по гироскопу (8 полос) p50 |\n|---|---|---|---|---|---|\n");
    for report in series.iter().filter(|report| report.pairs.usable > 0) {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} |",
            report.series_id,
            report.camera,
            pair_quantiles(&report.shutter.residual_one_band, 2),
            pair_quantiles(&report.shutter.residual_banded, 2),
            percent(report.shutter.banded_improvement),
            number(report.shutter.gyro_banded_top_minus_bottom.p50, 2),
        );
    }
}

fn ratio_text(value: Option<f64>) -> String {
    number(value, 3)
}

fn parallax_table(out: &mut String, series: &[SeriesReport]) {
    out.push_str("\n### Картинка / гироскоп: по осям, по кольцам радиуса, разброс плиток\n\nОтношение «сдвиг картинки (без подсказки) / сдвиг по гироскопу» через ноль; 1 — совпадает, больше 1 — картинка сдвигается сильнее гироскопа. Кольца: центр / середина / край (границы по доле радиуса в настройках); дисторсия даёт радиальную закономерность при любом движении, параллакс — рост разброса плиток с движением.\n\n| Серия | Камера | Сцена | Класс | Ось x | Ось y | Центр | Середина | Край | Разброс плиток: мало движения / много, px | Наклон разброса |\n|---|---|---|---|---|---|---|---|---|---|---|\n");
    for report in series.iter().filter(|report| report.pairs.usable > 0) {
        let ring = |wanted: crate::tile_rings::Ring| {
            report
                .rings
                .iter()
                .find(|ring| ring.ring == wanted)
                .and_then(|ring| ring.image_over_gyro)
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            report.series_id,
            report.camera,
            report.scene,
            class_name(report.motion_class),
            ratio_text(report.axis_gains.x),
            ratio_text(report.axis_gains.y),
            ratio_text(ring(crate::tile_rings::Ring::Center)),
            ratio_text(ring(crate::tile_rings::Ring::Middle)),
            ratio_text(ring(crate::tile_rings::Ring::Edge)),
            slash(&[report.scatter.low_motion_p50, report.scatter.high_motion_p50], 2),
            number(report.scatter.slope, 3),
        );
    }
}

fn product_table(out: &mut String, series: &[SeriesReport]) {
    out.push_str("\n### Путь продукта (гироскоп + картинка)\n\n«К совмещению от подсказки» — должно быть ≈ 0 (то же совмещение от той же подсказки). «К правде» (картинка с нуля) — насколько ответ продукта отличается от правды.\n\n| Серия | Гироскоп+картинка | Только гироскоп | Только картинка | Нет ответа | К совмещению от подсказки p50/p90/max, px | К правде p50/p90/max, px |\n|---|---|---|---|---|---|---|\n");
    for report in series {
        let product = &report.product;
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} |",
            report.series_id,
            product.gyro_refined_by_image,
            product.gyro_only,
            product.image_only,
            product.unavailable,
            slash(
                &[
                    product.center_difference_to_hinted_image.p50,
                    product.center_difference_to_hinted_image.p90,
                    product.center_difference_to_hinted_image.max
                ],
                3
            ),
            slash(
                &[
                    product.center_difference_to_free_image.p50,
                    product.center_difference_to_free_image.p90,
                    product.center_difference_to_free_image.max
                ],
                3
            ),
        );
    }
}

fn floor_table(out: &mut String, report: &MotionReport) {
    if report.summary.floor_by_iso.is_empty() {
        return;
    }
    out.push_str("\n### Дно оценки по картинке (штатив: сдвиг должен быть ≈ 0)\n\n| Камера | ISO | Серия | \\|Сдвиг\\| p50, px | \\|Сдвиг\\| p90, px |\n|---|---|---|---|---|\n");
    for row in &report.summary.floor_by_iso {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
            row.camera,
            row.iso.map_or(MISSING.to_owned(), |iso| iso.to_string()),
            row.series_id,
            number(row.image_shift_p50_px, 3),
            number(row.image_shift_p90_px, 3),
        );
    }
}

fn notes(out: &mut String, series: &[SeriesReport], failed: &[FailedSeries]) {
    let mut lines: Vec<String> = failed
        .iter()
        .map(|failed| {
            format!(
                "- {} (камера {}, {}): серия НЕ ПОСЧИТАНА: {}",
                failed.series_id, failed.camera, failed.scene, failed.reason
            )
        })
        .collect();
    for report in series {
        for skipped in &report.pairs.across_recording_gap {
            lines.push(format!(
                "- {}: пара кадров {}→{} через пропуск записи ({} кадров) в итог не вошла",
                report.series_id, skipped.reference_frame, skipped.target_frame, skipped.missing_frames
            ));
        }
        if report.pairs.no_truth > 0 {
            lines.push(format!(
                "- {}: в {} парах совмещение «с нуля» не сошлось — у них нет правды, в итог не вошли",
                report.series_id, report.pairs.no_truth
            ));
        }
        if report.pairs.left_out_by_limit > 0 {
            lines.push(format!(
                "- {}: {} пар не взято из-за --max-pairs",
                report.series_id, report.pairs.left_out_by_limit
            ));
        }
        if report.flicker.flagged {
            lines.push(format!(
                "- {}: мерцание выше порога — полосы света могут сдвигать оценку по y",
                report.series_id
            ));
        }
        if let ClockScanResult::NotEstimated { reason } = &report.clock.scan {
            lines.push(format!("- {}: сдвиг часов не оценён: {reason}", report.series_id));
        }
        if let AxesResult::NotFitted(not_fitted) = &report.axes {
            lines.push(format!(
                "- {}: оси и фокус не подогнаны: {}",
                report.series_id, not_fitted.reason
            ));
        }
        if let StabilizationAbsorbed::NotMeasured { reason } = &report.stabilization_absorbed {
            lines.push(format!(
                "- {}: доля стабилизации не оценена: {reason}",
                report.series_id
            ));
        }
    }
    if lines.is_empty() {
        return;
    }
    out.push_str("\n### Что не вошло или не оценено\n\n");
    out.push_str(&lines.join("\n"));
    out.push('\n');
}

/// Markdown всего отчёта.
pub fn render_markdown(report: &MotionReport) -> String {
    let mut out = String::from("# Замер движения камеры по сериям (denoise, сессия 04)\n\n");
    let _ = writeln!(
        out,
        "Серий: {} (не посчитано: {}), соседних пар в итоге: {}. Время прогона: {} с.\n",
        report.summary.series_total,
        report.failed_series.len(),
        report.summary.adjacent_pairs_total,
        number(report.elapsed_seconds, 1),
    );
    out.push_str("Остаток = |сдвиг по гироскопу − сдвиг по картинке| в точке кадра (пиксели буфера). «Правда» — совмещение по картинке «с нуля», БЕЗ подсказки гироскопа: от него считаются все заголовочные числа (сдвиг картинки, остатки, края, перекос, дно, «погашено», часы, оси). Пары, где «с нуля» не сошлось, правды не имеют и пропущены (столбец «без правды»). Совмещение от подсказки гироскопа — путь продукта — дано отдельными столбцами для сравнения. Края — наибольший остаток среди четырёх углов (отступ 10 % от края). «Погашено стабилизацией» = 1 − k по МНК через ноль «сдвиг картинки против сдвига гироскопа» (отрицательное или >100 % — признак шума или чужой оси).\n\n");
    main_table(&mut out, &report.series);
    camera_table(&mut out, report);
    shutter_table(&mut out, &report.series);
    parallax_table(&mut out, &report.series);
    product_table(&mut out, &report.series);
    floor_table(&mut out, report);
    notes(&mut out, &report.series, &report.failed_series);
    out
}
