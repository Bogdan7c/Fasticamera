//! Markdown-отчёт замера: только форматирование готового [`Report`], никаких расчётов шума.
//! Главная таблица — «измерено против профиля» по камерам, ISO и позициям квадрата.

use std::fmt::Write;

use crate::bands::BandsReport;
use crate::flicker::FlickerAssessment;
use crate::report::*;

/// Формат коэффициентов `S`/`O`: научная запись с тремя значащими.
fn sci(value: f64) -> String {
    format!("{value:.3e}")
}

fn opt_sci(value: Option<f64>) -> String {
    value.map_or_else(|| "—".to_owned(), sci)
}

fn opt_ratio(value: Option<f64>) -> String {
    value.map_or_else(|| "—".to_owned(), |v| format!("{v:.3}"))
}

fn verdict_text(verdict: GateVerdict) -> &'static str {
    match verdict {
        GateVerdict::Pass => "ГОДЕН",
        GateVerdict::Fail => "НЕ ГОДЕН",
        GateVerdict::Incomplete => "НЕПОЛНО (провалов нет, но данных или профиля не везде хватило)",
    }
}

/// Строка исхода ворот: слово и числа.
fn outcome_text(outcome: &GateOutcome) -> String {
    match outcome {
        GateOutcome::Pass {
            max_deviation,
            max_deviation_without_quantization,
            ..
        } => format!(
            "годен ({:.1} %; без квантования {:.1} %)",
            max_deviation * 100.0,
            max_deviation_without_quantization * 100.0
        ),
        GateOutcome::Fail {
            max_deviation,
            max_deviation_without_quantization,
            worst_signal,
        } => format!(
            "ПРОВАЛ ({:.1} % при x={worst_signal:.4}; без квантования {:.1} %)",
            max_deviation * 100.0,
            max_deviation_without_quantization * 100.0
        ),
        GateOutcome::NoData { reason } => match reason {
            NoDataReason::NoSeriesForIso => "нет данных для ISO".to_owned(),
            NoDataReason::NoBinsInWorkingRange => "нет населённых корзин в рабочем диапазоне".to_owned(),
        },
        GateOutcome::ProfileAbsent => "профиля в кадрах нет".to_owned(),
        GateOutcome::ProfileRejected { reason } => format!("профиль отвергнут: {reason}"),
        GateOutcome::ModelUnavailable { reason } => format!("модели нет: {reason}"),
    }
}

/// Строка таблицы по позиции: измеренные коэффициенты против профиля.
fn fit_row(group: &GroupReport, fit: &ChannelFitReport, gate: Option<&ChannelGateReport>) -> String {
    let gate_text = gate.map_or_else(|| "—".to_owned(), |g| outcome_text(&g.outcome));
    let phone = fit.phone;
    match &fit.measured {
        FitReport::Fitted(n) => format!(
            "| {} | {} | p{} | {} ± {} | {} | {} | {} ± {} | {} | {} | {:.0} % | {} |\n",
            group.camera,
            group.iso,
            fit.position,
            sci(n.shot),
            opt_sci(n.shot_half_difference),
            opt_sci(phone.map(|p| p.shot)),
            opt_ratio(fit.shot_ratio_to_phone),
            sci(n.read),
            opt_sci(n.read_half_difference),
            opt_sci(phone.map(|p| p.read)),
            opt_ratio(fit.read_ratio_to_phone),
            n.quantization_share_of_read * 100.0,
            gate_text,
        ),
        FitReport::NotEnoughBins { available, required } => format!(
            "| {} | {} | p{} | мало корзин ({available} из {required}) | {} | — | — | — | — | — | {} |\n",
            group.camera,
            group.iso,
            fit.position,
            opt_sci(phone.map(|p| p.shot)),
            gate_text
        ),
        FitReport::SignalRangeTooNarrow => format!(
            "| {} | {} | p{} | узкий диапазон сигнала | {} | — | — | — | — | — | {} |\n",
            group.camera,
            group.iso,
            fit.position,
            opt_sci(phone.map(|p| p.shot)),
            gate_text
        ),
    }
}

/// Главная таблица.
fn write_main_table(out: &mut String, report: &Report) {
    out.push_str("## Измерено против профиля телефона\n\n");
    out.push_str(
        "Коэффициенты в нормированных единицах (x = (DN − чёрный)/(белый − чёрный)). «± » рядом с измеренным — \
         разница оценок по первой и второй половине кадров (повторяемость). `O` — как измерено (с квантованием), \
         «кв.» — доля квантования 1/12 DN² в нём.\n\n",
    );
    out.push_str(
        "| камера | ISO | поз. | S изм. | S проф. | S изм./проф. | O изм. | O проф. | O изм./проф. | кв. | ворота |\n",
    );
    out.push_str("|---|---|---|---|---|---|---|---|---|---|---|\n");
    for group in &report.groups {
        if group.fits.is_empty() {
            let text = group
                .gate
                .first()
                .map_or_else(|| "—".to_owned(), |g| outcome_text(&g.outcome));
            let _ = writeln!(
                out,
                "| {} | {} | все | — | — | — | — | — | — | — | {text} |",
                group.camera, group.iso
            );
            continue;
        }
        for fit in &group.fits {
            let gate = group.gate.iter().find(|g| g.position == fit.position);
            out.push_str(&fit_row(group, fit, gate));
        }
    }
    out.push('\n');
}

fn write_verdict(out: &mut String, report: &Report) {
    let _ = writeln!(
        out,
        "## Ворота DN13\n\nДопуск: {:.0} % (решение владельца сессии 03). Рабочий диапазон сигнала: {} … {}. \
         Вердикт: **{}**.\n",
        report.settings.gate_tolerance * 100.0,
        report.settings.working_range_min,
        report.settings.working_range_max,
        verdict_text(report.gate_verdict)
    );
    let _ = match &report.reference_model {
        ReferenceModelKind::PhoneProfile => writeln!(out, "Эталон ворот: профиль телефона из кадров.\n"),
        ReferenceModelKind::DeviceTable { path, measured_on } => {
            writeln!(
                out,
                "Эталон ворот: таблица устройства `{path}` (замер {measured_on}).\n"
            )
        }
    };
    out.push_str("| камера | ISO | вердикт группы |\n|---|---|---|\n");
    for group in &report.groups {
        let _ = writeln!(
            out,
            "| {} | {} | {} |",
            group.camera,
            group.iso,
            verdict_text(group.verdict)
        );
    }
    out.push('\n');
}

fn write_series_table(out: &mut String, report: &Report) {
    out.push_str("## Серии и что из них взято\n\n");
    out.push_str(
        "| серия | сцена | камера | ISO | выдержка, мс | кадров | тепло | уровни | профиль | мерцание | в подгонку |\n",
    );
    out.push_str("|---|---|---|---|---|---|---|---|---|---|---|\n");
    for series in &report.series {
        let flicker = series
            .regions
            .iter()
            .map(|region| match &region.flicker {
                FlickerAssessment::NotApplicable { .. } => "нет света".to_owned(),
                FlickerAssessment::ChannelsTooSimilar { .. } => "не отделить".to_owned(),
                FlickerAssessment::NoiseExpectationUnavailable => "нет ожидания шума".to_owned(),
                FlickerAssessment::Measured(m) => format!(
                    "{}: {:.2}/{:.2}{}",
                    region.name,
                    m.row_ratio,
                    m.frame_ratio,
                    if m.light_flicker { " light_flicker" } else { "" }
                ),
            })
            .collect::<Vec<_>>()
            .join("; ");
        let fit_data = if series.light_flicker {
            "с поправкой мерцания"
        } else {
            "сырые"
        };
        let profile = match &series.profile.status {
            ProfileStatusReport::Ready { .. } => "есть",
            ProfileStatusReport::Absent => "нет",
            ProfileStatusReport::Rejected { .. } => "отвергнут",
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {:.2} | {} | {} | {:?} | {profile} | {flicker} | {fit_data} |",
            series.series_id,
            series.scene,
            series.camera,
            series.iso,
            series.exposure_ns.map_or(f64::NAN, |ns| ns as f64 / 1e6),
            series.frames,
            series.thermal_status.as_deref().unwrap_or("—"),
            series.levels.source,
        );
    }
    out.push_str(
        "\n«Мерцание» — отношение σ колебаний к ожиданию от белого шума: по строкам/по кадру (1 — нет мерцания).\n\n",
    );
}

fn max_over_channels(values: impl Iterator<Item = f64>) -> f64 {
    values.fold(0.0, f64::max)
}

fn write_character(out: &mut String, report: &Report) {
    out.push_str("## Какой это шум\n\n");
    out.push_str("### Закрытый объектив: узор, полосы, соседи (центр / весь кадр)\n\n");
    out.push_str(
        "| камера | ISO | серия | σ пикселя, DN | DSNU/σ (макс.) | полосы строк: врем. / неподв. (σ полосы к шуму средней строки) | σ средней строки к белому | полосы столбцов: врем. / неподв. | corr. ±2×0 | 0×2 | 1×0 | 0×1 | 1×1 |\n",
    );
    out.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for series in report.series.iter().filter(|s| s.scene == "lens_covered") {
        for region in series
            .regions
            .iter()
            .filter(|r| r.role == crate::loader::RegionRole::Reference)
        {
            let dsnu = region
                .fixed_pattern
                .as_ref()
                .map(|p| max_over_channels(p.channels.iter().map(|c| c.ratio_to_temporal)))
                .unwrap_or(0.0);
            let BandsReport {
                rows,
                columns,
                pixel_sigma_dn,
                ..
            } = region.bands;
            let c = region.correlations;
            let _ = writeln!(
                out,
                "| {} | {} | {} ({}) | {:.2} | {:.3} | {:.3} / {:.3} | {:.2} | {:.3} / {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} |",
                series.camera,
                series.iso,
                series.series_id,
                region.name,
                pixel_sigma_dn,
                dsnu,
                rows.temporal_to_row_noise,
                rows.fixed_to_row_noise,
                rows.observed_to_white,
                columns.temporal_to_row_noise,
                columns.fixed_to_row_noise,
                c.same_channel_horizontal,
                c.same_channel_vertical,
                c.other_channel_horizontal,
                c.other_channel_vertical,
                c.diagonal
            );
        }
    }
    out.push_str("\n### Ровное поле: PRNU и полосы\n\n| камера | ISO | серия | PRNU, доля сигнала (макс.) | PRNU/σ |\n|---|---|---|---|---|\n");
    for series in report.series.iter().filter(|s| s.scene != "lens_covered") {
        for region in series
            .regions
            .iter()
            .filter(|r| r.role == crate::loader::RegionRole::Reference)
        {
            if let Some(pattern) = &region.fixed_pattern {
                let fraction = max_over_channels(pattern.channels.iter().filter_map(|c| c.pattern_fraction_of_signal));
                let ratio = max_over_channels(pattern.channels.iter().map(|c| c.ratio_to_temporal));
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {:.4} | {:.3} |",
                    series.camera, series.iso, series.series_id, fraction, ratio
                );
            }
        }
    }
    out.push_str(
        "\n### С какого ISO явление есть\n\n| камера | явление | первый ISO | проверено ISO |\n|---|---|---|---|\n",
    );
    for onset in &report.onsets {
        let first = onset
            .first_iso
            .map_or_else(|| "нигде".to_owned(), |iso| iso.to_string());
        let checked = onset
            .checked_iso
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        if !onset.checked_iso.is_empty() {
            let _ = writeln!(
                out,
                "| {} | {:?} | {first} | {checked} |",
                onset.camera, onset.phenomenon
            );
        }
    }
    out.push('\n');
}

fn write_dark(out: &mut String, report: &Report) {
    out.push_str("## Чёрный и горячие пиксели (закрытый объектив)\n\n");
    out.push_str(
        "| камера | ISO | серия (область) | тепло | медиана чёрного − статич., DN (p0 p1 p2 p3) | − динамич., DN (p0) | горячих (порог) | на Мпикс | выше +5 DN | выше +20 DN | застрявших |\n",
    );
    out.push_str("|---|---|---|---|---|---|---|---|---|---|---|\n");
    for series in report.series.iter().filter(|s| s.scene == "lens_covered") {
        for region in &series.regions {
            let Some(dark) = &region.dark else { continue };
            let shifts = dark
                .black
                .iter()
                .map(|c| format!("{:+.2}", c.median_minus_static_dn))
                .collect::<Vec<_>>()
                .join(" ");
            let dynamic = dark.black[0]
                .median_minus_dynamic_dn
                .map_or_else(|| "—".to_owned(), |v| format!("{v:+.2}"));
            let count_at = |level: f64| {
                dark.defects
                    .excess_counts
                    .iter()
                    .find(|c| (c.level_dn - level).abs() < 1e-9)
                    .map_or_else(|| "—".to_owned(), |c| c.pixels.to_string())
            };
            let _ = writeln!(
                out,
                "| {} | {} | {} ({}) | {} | {shifts} | {dynamic} | {} (≥ {:.1} DN) | {:.0} | {} | {} | {} |",
                series.camera,
                series.iso,
                series.series_id,
                region.name,
                series.thermal_status.as_deref().unwrap_or("—"),
                dark.defects.hot_pixels,
                dark.defects.hot_threshold_dn[0],
                dark.defects.hot_per_megapixel,
                count_at(5.0),
                count_at(20.0),
                dark.defects.stuck_pixels
            );
        }
    }
    out.push('\n');
}

fn write_corner(out: &mut String, report: &Report) {
    out.push_str("## Угол кадра\n\n");
    for group in report.groups.iter().filter(|g| g.corner.is_some()) {
        let Some(corner) = &group.corner else { continue };
        let _ = writeln!(out, "### Камера {}, ISO {}\n", group.camera, group.iso);
        let _ = match &corner.prediction_model {
            ReferenceModelKind::PhoneProfile => writeln!(out, "Предсказание угла — по профилю телефона.\n"),
            ReferenceModelKind::DeviceTable { path, .. } => {
                writeln!(out, "Предсказание угла — по таблице устройства `{path}`.\n")
            }
        };
        out.push_str("| поз. | S центр | S угол | O центр | O угол |\n|---|---|---|---|---|\n");
        for row in &corner.raw_vs_center {
            let _ = writeln!(
                out,
                "| p{} | {} | {} | {} | {} |",
                row.position,
                opt_sci(row.shot_center),
                opt_sci(row.shot_corner),
                opt_sci(row.read_center),
                opt_sci(row.read_corner)
            );
        }
        match &corner.corrected {
            CornerCorrectedReport::Computed {
                bins, max_deviation, ..
            } => {
                let _ = writeln!(
                    out,
                    "\nПосле коррекции виньетирования: измерено / `variance_after_gain`, наибольшее отклонение {}.\n",
                    max_deviation.map_or_else(|| "—".to_owned(), |d| format!("{:.1} %", d * 100.0))
                );
                out.push_str(
                    "| поз. | сигнал y | измерено | предсказано | отношение | пикселей |\n|---|---|---|---|---|---|\n",
                );
                for bin in bins {
                    let _ = writeln!(
                        out,
                        "| p{} | {:.4} | {} | {} | {:.3} | {} |",
                        bin.position,
                        bin.mean_signal,
                        sci(bin.measured_variance),
                        sci(bin.predicted_variance),
                        bin.measured_to_predicted,
                        bin.pixels
                    );
                }
            }
            CornerCorrectedReport::Skipped { reasons } => {
                let _ = writeln!(out, "\nПроверка коррекции пропущена: {reasons:?}\n");
            }
        }
        out.push('\n');
    }
}

fn write_noisy_pixels(out: &mut String, report: &Report) {
    out.push_str("## Неоднородность шума пикселей\n\n");
    out.push_str(
        "Доля пикселей, чья временная дисперсия выше ожидаемой (эталонная модель × поправка серии) в k раз. Вход для стадии дефектных и шумных пикселей.\n\n",
    );
    out.push_str(
        "| камера | ISO | k | проверено | шумных | доля, % | порог безопасен |\n|---|---|---|---|---|---|---|\n",
    );
    for group in &report.groups {
        if let Some(noisy) = &group.noisy_pixels {
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {:.3} | {} |",
                group.camera,
                group.iso,
                noisy.variance_ratio_threshold,
                noisy.pixels_checked,
                noisy.noisy_pixels,
                noisy.share * 100.0,
                if noisy.threshold_is_statistically_safe {
                    "да"
                } else {
                    "нет"
                }
            );
        }
    }
    out.push('\n');
}

fn write_defect_exclusions(out: &mut String, report: &Report) {
    out.push_str("## Исключённые дефектные пиксели\n\n");
    out.push_str(
        "Горячие и «застрявшие» пиксели не входят в корзины и ворота (модель шума — про нормальные пиксели). \
         Карта берётся из тёмной серии той же камеры, области и ISO; иначе — ближайший ISO; иначе карты нет.\n\n",
    );
    out.push_str("| камера | ISO | серия (область) | исключено пикселей | карта |\n|---|---|---|---|---|\n");
    for group in &report.groups {
        for exclusion in &group.defect_exclusions {
            let _ = writeln!(
                out,
                "| {} | {} | {} ({}) | {} | {:?} |",
                group.camera,
                group.iso,
                exclusion.series_id,
                exclusion.region,
                exclusion.excluded_pixels,
                exclusion.source
            );
        }
    }
    out.push('\n');
}

fn write_hot_cool(out: &mut String, report: &Report) {
    if report.hot_vs_cool.is_empty() {
        return;
    }
    out.push_str("## Холод против жары (закрытый объектив)\n\n");
    out.push_str(
        "Серии `lens_covered_hot` (горячий телефон) против `lens_covered` того же ISO. В модель шума и ворота горячие серии не идут.\n\n",
    );
    out.push_str("| камера | ISO | область | тепло: жара / холод | выше +5 DN на Мп: жара / холод | выше +20 DN на Мп: жара / холод | горячих на Мп: жара / холод | сдвиг чёрного, DN: жара / холод | σ тёмного, DN: жара / холод | хвост, доля: жара / холод | дисперсия хвоста к остальным: жара / холод |\n|---|---|---|---|---|---|---|---|---|---|---|\n");
    let opt =
        |value: Option<f64>, precision: usize| value.map_or_else(|| "—".to_owned(), |v| format!("{v:.precision$}"));
    for c in &report.hot_vs_cool {
        let _ = writeln!(
            out,
            "| {} | {} | {} ({} / {}) | {} / {} | {} / {} | {} / {} | {:.0} / {:.0} | {:+.2} / {:+.2} | {:.2} / {:.2} | {:.4} / {:.4} | {} / {} |",
            c.camera,
            c.iso,
            c.region,
            c.hot_series,
            c.cool_series,
            c.hot_thermal.as_deref().unwrap_or("—"),
            c.cool_thermal.as_deref().unwrap_or("—"),
            opt(c.hot.above_5_dn_per_megapixel, 0),
            opt(c.cool.above_5_dn_per_megapixel, 0),
            opt(c.hot.above_20_dn_per_megapixel, 0),
            opt(c.cool.above_20_dn_per_megapixel, 0),
            c.hot.hot_per_megapixel,
            c.cool.hot_per_megapixel,
            c.hot.black_shift_dn,
            c.cool.black_shift_dn,
            c.hot.dark_sigma_dn,
            c.cool.dark_sigma_dn,
            c.hot.tail_fraction,
            c.cool.tail_fraction,
            opt(c.hot.tail_to_bulk_variance, 1),
            opt(c.cool.tail_to_bulk_variance, 1),
        );
    }
    out.push('\n');
}

fn write_table_file(out: &mut String, report: &Report) {
    let Some(file) = &report.table_file else { return };
    out.push_str("## Таблица шума устройства\n\n");
    let _ = writeln!(
        out,
        "Файл: `{}`; прочитан обратно через `DeviceNoiseTable::parse` и совпал: **{}**.\n",
        file.path,
        if file.readback_verified { "да" } else { "нет" }
    );
    let list = |groups: Vec<String>| {
        if groups.is_empty() {
            "—".to_owned()
        } else {
            groups.join(", ")
        }
    };
    let _ = writeln!(
        out,
        "Вошли: {}\n",
        list(
            file.written
                .iter()
                .map(|g| format!("камера {} ISO {}", g.camera, g.iso))
                .collect()
        )
    );
    let _ = writeln!(
        out,
        "Не вошли (причина): {}\n",
        list(
            file.skipped
                .iter()
                .map(|s| format!("камера {} ISO {} ({:?})", s.group.camera, s.group.iso, s.reason))
                .collect()
        )
    );
}

fn write_findings(out: &mut String, report: &Report) {
    if report.findings.is_empty() {
        return;
    }
    out.push_str("## Находки\n\n");
    for finding in &report.findings {
        let _ = writeln!(out, "- **{}**: {}", finding.subject, finding.message);
    }
    out.push('\n');
}

/// Отчёт в markdown.
pub fn render_markdown(report: &Report) -> String {
    let mut out = String::from("# Замер шума сенсора по сериям RAW\n\n");
    write_verdict(&mut out, report);
    write_main_table(&mut out, report);
    write_series_table(&mut out, report);
    write_character(&mut out, report);
    write_dark(&mut out, report);
    write_corner(&mut out, report);
    write_noisy_pixels(&mut out, report);
    write_defect_exclusions(&mut out, report);
    write_hot_cool(&mut out, report);
    write_table_file(&mut out, report);
    write_findings(&mut out, report);
    out
}
