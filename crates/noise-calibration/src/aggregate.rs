//! Объединение серий по группам «камера × ISO» и сборка отчёта: подгонка `S·x + O`, повторяемость по
//! половинам кадров, ворота DN13, угол, ISO появления узора и полос, находки.
//!
//! Серии одной камеры и ISO с разными выдержками (разными уровнями сигнала) складываются корзина к корзине:
//! суммы в корзинах аддитивны ([`crate::binning::BinSums::absorb`]), поэтому порядок серий не влияет.

use std::collections::{BTreeMap, BTreeSet};

use noise_model::{NoModelReason, NoiseModelOutcome, QuadPosition};

use crate::analysis::{HalvesBins, SeriesAnalysis};
use crate::binning::{BinSet, BinSums, level_bounds};
use crate::corner::{CornerCorrectedBins, CornerSkipReason};
use crate::fit::{FitOutcome, FitPoint, LinearNoiseFit, fit_noise_line};
use crate::fixed_pattern::PatternKind;
use crate::gate::{GateInputs, ProfileUnavailability, bin_in_working_range, gate_position, verdict_of};
use crate::index::SceneKind;
use crate::levels::ChannelLevels;
use crate::loader::RegionRole;
use crate::report::*;
use crate::series_facts::ChannelCoefficients;
use crate::settings::AnalysisSettings;

/// Всё, что копится по группе.
struct GroupAccumulator<'a> {
    series: Vec<&'a SeriesAnalysis>,
    reference: HalvesBins,
    corner: HalvesBins,
    corner_corrected: Vec<&'a CornerCorrectedBins>,
    /// Корзины по сигналу опорных областей — диагностика.
    diagnostic: BinSet,
    /// Сколько точек уже пронумеровано (номер точки серии × области в группе).
    next_point_ordinal: u32,
    /// Шумные пиксели опорных областей: (проверено, шумных, порог, безопасность порога).
    noisy: Option<NoisyTotals>,
}

/// Сумма по областям доли шумных пикселей.
#[derive(Debug, Clone, Copy)]
struct NoisyTotals {
    checked: usize,
    noisy: usize,
    threshold: f64,
    safe: bool,
}

/// Собирает отчёт из результатов анализа серий.
pub fn build_report(
    analyses: &[SeriesAnalysis],
    settings: &AnalysisSettings,
    reference_model: ReferenceModelKind,
) -> Report {
    let mut accumulators: BTreeMap<(String, u32), GroupAccumulator<'_>> = BTreeMap::new();
    // Серии на горячем телефоне не входят в группы (модель шума и ворота — по холодным сериям); они
    // участвуют только в сравнении «холод против жары».
    for analysis in analyses
        .iter()
        .filter(|a| SceneKind::from_scene_name(&a.report.scene) != SceneKind::ClosedLensHot)
    {
        let key = (analysis.report.camera.clone(), analysis.report.iso);
        let group = accumulators.entry(key).or_insert_with(|| GroupAccumulator {
            series: Vec::new(),
            reference: HalvesBins::default(),
            corner: HalvesBins::default(),
            corner_corrected: Vec::new(),
            diagnostic: BinSet::default(),
            next_point_ordinal: 0,
            noisy: None,
        });
        group.series.push(analysis);
        for pool in &analysis.pooling {
            let ordinal = group.next_point_ordinal;
            group.next_point_ordinal += 1;
            match pool.role {
                RegionRole::Reference => {
                    group.reference.absorb_numbering_points(&pool.bins, ordinal);
                    group.diagnostic.absorb(&pool.diagnostic_bins);
                    if let Some(noisy) = &pool.noisy {
                        let totals = group.noisy.get_or_insert(NoisyTotals {
                            checked: 0,
                            noisy: 0,
                            threshold: noisy.variance_ratio_threshold,
                            safe: true,
                        });
                        totals.checked += noisy.pixels_checked;
                        totals.noisy += noisy.noisy_pixels;
                        totals.safe &= noisy.threshold_is_statistically_safe;
                    }
                }
                RegionRole::Corner => {
                    group.corner.absorb_numbering_points(&pool.bins, ordinal);
                    if let Some(corrected) = &pool.corner_corrected {
                        group.corner_corrected.push(corrected);
                    }
                }
            }
        }
    }
    let mut findings = Vec::new();
    let mut groups: Vec<GroupReport> = accumulators
        .iter()
        .map(|((camera, iso), group)| group_report(camera, *iso, group, settings, &reference_model, &mut findings))
        .collect();
    for group in &groups {
        if let Some(noisy) = group.noisy_pixels.filter(|noisy| noisy.noisy_pixels > 0) {
            findings.push(Finding {
                subject: format!("камера {}, ISO {}", group.camera, group.iso),
                message: format!(
                    "неоднородность шума пикселей: {:.3} % пикселей ({} из {}) с дисперсией выше ожидаемой в {}+ раз (вход для стадии шумных пикселей)",
                    noisy.share * 100.0,
                    noisy.noisy_pixels,
                    noisy.pixels_checked,
                    noisy.variance_ratio_threshold
                ),
            });
        }
    }
    groups.extend(missing_iso_groups(&groups));
    groups.sort_by(|a, b| (&a.camera, a.iso).cmp(&(&b.camera, b.iso)));
    let gate_verdict = verdict_of(
        groups
            .iter()
            .flat_map(|group| group.gate.iter().map(|gate| &gate.outcome)),
    );
    let series: Vec<SeriesReport> = analyses.iter().map(|analysis| analysis.report.clone()).collect();
    for report in &series {
        series_findings(report, &mut findings);
    }
    Report {
        settings: settings.clone(),
        onsets: onsets(&series),
        hot_vs_cool: crate::hot_cool::compare_hot_and_cool(&series),
        reference_model,
        table_file: None,
        series,
        groups,
        gate_verdict,
        findings,
    }
}

/// Отчёт одной группы.
fn group_report(
    camera: &str,
    iso: u32,
    group: &GroupAccumulator<'_>,
    settings: &AnalysisSettings,
    reference_model: &ReferenceModelKind,
    findings: &mut Vec<Finding>,
) -> GroupReport {
    let subject = format!("камера {camera}, ISO {iso}");
    let levels = group.series[0].report.levels;
    let phone = group_phone_profile(&group.series, &subject, findings);
    let unavailability = group_unavailability(&group.series);
    let fits: Vec<ChannelFitReport> = QuadPosition::all()
        .into_iter()
        .map(|position| channel_fit(position, &group.reference, &levels, phone.as_ref(), settings))
        .collect();
    let gate: Vec<ChannelGateReport> = QuadPosition::all()
        .into_iter()
        .map(|position| ChannelGateReport {
            position: position.index() as u8,
            outcome: gate_position(
                &GateInputs {
                    bins: &group.reference.all,
                    position,
                    quantization_variance: levels.quantization_variance_normalized(position),
                    unavailability: unavailability.clone(),
                },
                settings,
            ),
        })
        .collect();
    let verdict = verdict_of(gate.iter().map(|channel| &channel.outcome));
    let corner = corner_report(group, settings, reference_model);
    if let Some(CornerReport {
        corrected: CornerCorrectedReport::Computed { dropped_pixels, .. },
        ..
    }) = &corner
        && dropped_pixels.total() > 0
    {
        findings.push(Finding {
            subject: subject.clone(),
            message: format!(
                "в проверку угла не вошли пиксели: {} из {} (стадия не дала усиления {}, усиление нечисловое {}, сигнал нечисловой {})",
                dropped_pixels.total(),
                dropped_pixels.considered,
                dropped_pixels.stage_skipped,
                dropped_pixels.invalid_gain,
                dropped_pixels.invalid_signal
            ),
        });
    }
    if let Some(CornerReport {
        corrected: CornerCorrectedReport::Computed { skipped_reasons, .. },
        ..
    }) = &corner
        && !skipped_reasons.is_empty()
    {
        findings.push(Finding {
            subject,
            message: format!("угол после коррекции посчитан не по всем сериям группы; пропуски: {skipped_reasons:?}"),
        });
    }
    let eligibility = table_eligibility(&fits, &group.reference.all, settings);
    GroupReport {
        camera: camera.to_owned(),
        iso,
        series_ids: group.series.iter().map(|a| a.report.series_id.clone()).collect(),
        fits,
        bins: bin_rows(&group.reference.all, settings),
        diagnostic_bins: bin_rows(&group.diagnostic, settings),
        noisy_pixels: group.noisy.map(|totals| NoisyPixelGroupSummary {
            variance_ratio_threshold: totals.threshold,
            threshold_is_statistically_safe: totals.safe,
            pixels_checked: totals.checked,
            noisy_pixels: totals.noisy,
            share: if totals.checked > 0 {
                totals.noisy as f64 / totals.checked as f64
            } else {
                0.0
            },
        }),
        gate,
        verdict,
        corner,
        table_eligibility: eligibility,
        defect_exclusions: group
            .series
            .iter()
            .flat_map(|analysis| {
                analysis
                    .report
                    .regions
                    .iter()
                    .filter(|region| region.role == RegionRole::Reference)
                    .map(|region| DefectExclusion {
                        series_id: analysis.report.series_id.clone(),
                        region: region.name.clone(),
                        excluded_pixels: region.excluded_defect_pixels,
                        source: region.defect_map.clone(),
                    })
            })
            .collect(),
    }
}

/// Годится ли группа для таблицы: подгонка по всем позициям, населённая тёмная точка и яркие корзины.
fn table_eligibility(fits: &[ChannelFitReport], bins: &BinSet, settings: &AnalysisSettings) -> TableEligibility {
    let excluded = |reason| TableEligibility::Excluded { reason };
    let mut numbers = Vec::new();
    for fit in fits {
        match &fit.measured {
            FitReport::Fitted(n) => numbers.push(n),
            _ => return excluded(TableExclusion::FitMissing),
        }
    }
    if numbers.len() != QuadPosition::COUNT {
        return excluded(TableExclusion::FitMissing);
    }
    let bright_needed = settings.min_bins_for_fit.saturating_sub(1).max(1);
    for position in QuadPosition::all() {
        let populated = |dark: bool| {
            bins.of_position(position)
                .filter(|(key, sums)| {
                    (key.level == crate::binning::BinLevel::Dark) == dark
                        && sums.pixels >= settings.min_pixels_per_bin
                        && sums.mean_signal() <= settings.saturation_fraction
                })
                .count()
        };
        if populated(true) == 0 {
            return excluded(TableExclusion::NoDarkPoint);
        }
        if populated(false) < bright_needed {
            return excluded(TableExclusion::NoBrightBins);
        }
    }
    if numbers.iter().any(|n| !(n.shot > 0.0 && n.read >= 0.0)) {
        return excluded(TableExclusion::NonPhysicalFit);
    }
    TableEligibility::Eligible
}

/// Профиль телефона группы: первый готовый; расхождение профилей — находка.
fn group_phone_profile(
    series: &[&SeriesAnalysis],
    subject: &str,
    findings: &mut Vec<Finding>,
) -> Option<[ChannelCoefficients; 4]> {
    let mut first: Option<(&str, noise_model::NoiseModel)> = None;
    for analysis in series {
        if let NoiseModelOutcome::Ready { model, .. } = analysis.model {
            match first {
                None => first = Some((&analysis.report.series_id, model)),
                Some((first_id, first_model)) if first_model != model => findings.push(Finding {
                    subject: subject.to_owned(),
                    message: format!(
                        "эталонная модель различается между сериями группы: {first_id} и {} (ворота сравнивают каждую серию со своим профилем)",
                        analysis.report.series_id
                    ),
                }),
                Some(_) => {}
            }
        }
    }
    first.map(|(_, model)| {
        QuadPosition::all().map(|position| {
            let channel = model.channel(position);
            ChannelCoefficients {
                shot: channel.shot,
                read: channel.read,
            }
        })
    })
}

/// Что сказать воротам, если эталонной модели у корзин нет: отказ и «вне таблицы» важнее простого отсутствия.
fn group_unavailability(series: &[&SeriesAnalysis]) -> Option<ProfileUnavailability> {
    let reasons: Vec<NoModelReason> = series
        .iter()
        .filter_map(|analysis| match analysis.model {
            NoiseModelOutcome::Unavailable(reason) => Some(reason),
            NoiseModelOutcome::Ready { .. } => None,
        })
        .collect();
    let described = reasons.iter().find_map(|reason| match reason {
        NoModelReason::ProfileRejected(rejection) => Some(ProfileUnavailability::Rejected(format!(
            "позиция {}, поле {:?}: {}",
            rejection.position.index(),
            rejection.field,
            rejection_reason_text(rejection)
        ))),
        NoModelReason::CameraNotInTable => Some(ProfileUnavailability::Other("камеры нет в таблице".to_owned())),
        NoModelReason::IsoOutsideTable { min, max } => {
            Some(ProfileUnavailability::Other(format!("ISO вне таблицы ({min}…{max})")))
        }
        NoModelReason::ProfileAbsent => None,
    });
    Some(described.unwrap_or(ProfileUnavailability::Absent))
}

/// Точка подгонки из корзины, если она населена и не пересвечена.
fn fit_points(bins: &BinSet, position: QuadPosition, settings: &AnalysisSettings) -> Vec<FitPoint> {
    bins.of_position(position)
        .filter(|(_, sums)| {
            sums.pixels >= settings.min_pixels_per_bin && sums.mean_signal() <= settings.saturation_fraction
        })
        .map(|(_, sums)| FitPoint {
            signal: sums.mean_signal(),
            variance: sums.mean_variance(),
            degrees_of_freedom: sums.degrees_of_freedom,
        })
        .collect()
}

fn fit_of(bins: &BinSet, position: QuadPosition, settings: &AnalysisSettings) -> FitOutcome {
    fit_noise_line(&fit_points(bins, position, settings), settings.min_bins_for_fit)
}

fn fitted(outcome: FitOutcome) -> Option<LinearNoiseFit> {
    match outcome {
        FitOutcome::Fitted(fit) => Some(fit),
        FitOutcome::NotEnoughBins { .. } | FitOutcome::SignalRangeTooNarrow => None,
    }
}

/// Отношение `числитель / знаменатель`, если оно определено: нулевой или нечисловой знаменатель — `None`
/// (в JSON не попадают inf и NaN; читатель видит «—», а не мусор).
pub(crate) fn finite_ratio(numerator: f64, denominator: f64) -> Option<f64> {
    (denominator > 0.0 && denominator.is_finite() && numerator.is_finite()).then(|| numerator / denominator)
}

/// Подгонка позиции: все кадры, половины, квантование, профиль рядом.
fn channel_fit(
    position: QuadPosition,
    bins: &HalvesBins,
    levels: &ChannelLevels,
    phone: Option<&[ChannelCoefficients; 4]>,
    settings: &AnalysisSettings,
) -> ChannelFitReport {
    let phone_channel = phone.map(|coefficients| coefficients[position.index()]);
    let outcome = fit_of(&bins.all, position, settings);
    let measured = match outcome {
        FitOutcome::Fitted(fit) => {
            let first = fitted(fit_of(&bins.first_half, position, settings));
            let second = fitted(fit_of(&bins.second_half, position, settings));
            let quantization = levels.quantization_variance_normalized(position);
            FitReport::Fitted(FitNumbers {
                shot: fit.shot,
                read: fit.read,
                shot_standard_error: fit.shot_standard_error,
                read_standard_error: fit.read_standard_error,
                bins_used: fit.bins_used,
                shot_first_half: first.map(|f| f.shot),
                shot_second_half: second.map(|f| f.shot),
                read_first_half: first.map(|f| f.read),
                read_second_half: second.map(|f| f.read),
                shot_half_difference: first.zip(second).map(|(a, b)| (a.shot - b.shot).abs()),
                read_half_difference: first.zip(second).map(|(a, b)| (a.read - b.read).abs()),
                quantization_share_of_read: finite_ratio(quantization, fit.read).unwrap_or(0.0),
                read_without_quantization: fit.read - quantization,
            })
        }
        FitOutcome::NotEnoughBins { available, required } => FitReport::NotEnoughBins { available, required },
        FitOutcome::SignalRangeTooNarrow => FitReport::SignalRangeTooNarrow,
    };
    let (shot, read) = match &measured {
        FitReport::Fitted(numbers) => (Some(numbers.shot), Some(numbers.read)),
        _ => (None, None),
    };
    ChannelFitReport {
        position: position.index() as u8,
        measured,
        phone: phone_channel,
        shot_ratio_to_phone: shot
            .zip(phone_channel)
            .and_then(|(measured, phone)| finite_ratio(measured, phone.shot)),
        read_ratio_to_phone: read
            .zip(phone_channel)
            .and_then(|(measured, phone)| finite_ratio(measured, phone.read)),
    }
}

/// Таблица корзин для графика.
fn bin_rows(bins: &BinSet, settings: &AnalysisSettings) -> Vec<BinRow> {
    bins.iter()
        .map(|(key, sums)| {
            let (lower, upper) = level_bounds(key.level, settings);
            // У точки серии границ сигнала нет: «верх» — её средний сигнал.
            let upper = if upper.is_nan() { sums.mean_signal() } else { upper };
            BinRow {
                position: key.position,
                level: key.level,
                signal_lower: lower.is_finite().then_some(lower),
                signal_upper: upper,
                mean_signal: sums.mean_signal(),
                measured_variance: sums.mean_variance(),
                profile_variance: (sums.profile_pixels > 0)
                    .then(|| sums.profile_predicted_sum / sums.profile_pixels as f64),
                measured_to_profile: (sums.profile_predicted_sum > 0.0)
                    .then(|| sums.profile_measured_sum / sums.profile_predicted_sum),
                pixels: sums.pixels,
                used_in_fit: sums.pixels >= settings.min_pixels_per_bin
                    && sums.mean_signal() <= settings.saturation_fraction,
                in_working_range: bin_in_working_range(key, sums, settings),
            }
        })
        .collect()
}

/// Угол: сырой против центра и усиленный против `variance_after_gain`.
fn corner_report(
    group: &GroupAccumulator<'_>,
    settings: &AnalysisSettings,
    reference_model: &ReferenceModelKind,
) -> Option<CornerReport> {
    if group.corner.all.is_empty() {
        return None;
    }
    let raw_vs_center = QuadPosition::all()
        .into_iter()
        .map(|position| {
            let center = fitted(fit_of(&group.reference.all, position, settings));
            let corner = fitted(fit_of(&group.corner.all, position, settings));
            CornerRawComparison {
                position: position.index() as u8,
                shot_center: center.map(|f| f.shot),
                shot_corner: corner.map(|f| f.shot),
                read_center: center.map(|f| f.read),
                read_corner: corner.map(|f| f.read),
            }
        })
        .collect();
    Some(CornerReport {
        prediction_model: reference_model.clone(),
        raw_vs_center,
        corrected: corrected_corner(&group.corner_corrected, settings),
    })
}

pub(crate) fn corrected_corner(sets: &[&CornerCorrectedBins], settings: &AnalysisSettings) -> CornerCorrectedReport {
    let mut pooled = BinSet::default();
    let mut reasons: Vec<CornerSkipReason> = Vec::new();
    let mut total_dropped = crate::corner::DroppedCornerPixels::default();
    for (ordinal, set) in sets.iter().enumerate() {
        match set {
            CornerCorrectedBins::Computed(bins, dropped) => {
                pooled.absorb_numbering_points(bins, ordinal as u32);
                total_dropped.add(dropped);
            }
            CornerCorrectedBins::Skipped(reason) => {
                if !reasons.contains(reason) {
                    reasons.push(reason.clone());
                }
            }
        }
    }
    if pooled.is_empty() {
        return CornerCorrectedReport::Skipped { reasons };
    }
    let bins: Vec<CornerCorrectedBin> = pooled
        .iter()
        .filter(|(_, sums)| sums.profile_pixels >= settings.min_pixels_per_bin && sums.profile_predicted_sum > 0.0)
        .map(|(key, sums): (_, &BinSums)| CornerCorrectedBin {
            position: key.position,
            mean_signal: sums.mean_signal(),
            measured_variance: sums.profile_measured_sum / sums.profile_pixels as f64,
            predicted_variance: sums.profile_predicted_sum / sums.profile_pixels as f64,
            measured_to_predicted: sums.profile_measured_sum / sums.profile_predicted_sum,
            pixels: sums.profile_pixels,
        })
        .collect();
    let max_deviation = bins
        .iter()
        .map(|bin| (bin.measured_to_predicted - 1.0).abs())
        .reduce(f64::max);
    CornerCorrectedReport::Computed {
        bins,
        max_deviation,
        dropped_pixels: total_dropped,
        skipped_reasons: reasons,
    }
}

/// Группы «камера × ISO без серий» для ISO, которые есть у других камер: исход `NoSeriesForIso`.
fn missing_iso_groups(groups: &[GroupReport]) -> Vec<GroupReport> {
    let cameras: BTreeSet<&str> = groups.iter().map(|g| g.camera.as_str()).collect();
    let isos: BTreeSet<u32> = groups.iter().map(|g| g.iso).collect();
    let present: BTreeSet<(&str, u32)> = groups.iter().map(|g| (g.camera.as_str(), g.iso)).collect();
    let mut missing = Vec::new();
    for camera in &cameras {
        for iso in &isos {
            if present.contains(&(*camera, *iso)) {
                continue;
            }
            let gate: Vec<ChannelGateReport> = (0..QuadPosition::COUNT as u8)
                .map(|position| ChannelGateReport {
                    position,
                    outcome: GateOutcome::NoData {
                        reason: NoDataReason::NoSeriesForIso,
                    },
                })
                .collect();
            missing.push(GroupReport {
                camera: (*camera).to_owned(),
                iso: *iso,
                series_ids: Vec::new(),
                fits: Vec::new(),
                bins: Vec::new(),
                diagnostic_bins: Vec::new(),
                noisy_pixels: None,
                verdict: GateVerdict::Incomplete,
                gate,
                corner: None,
                defect_exclusions: Vec::new(),
                table_eligibility: TableEligibility::Excluded {
                    reason: TableExclusion::NoSeries,
                },
            });
        }
    }
    missing
}

/// Находки по серии: ISO и профиль в кадрах против индекса.
fn series_findings(report: &SeriesReport, findings: &mut Vec<Finding>) {
    if report.iso_in_frames != [report.iso] && !report.iso_in_frames.is_empty() {
        findings.push(Finding {
            subject: report.series_id.clone(),
            message: format!(
                "ISO в кадрах {:?} не совпадает с индексом ({})",
                report.iso_in_frames, report.iso
            ),
        });
    }
    if report.profile.distinct_profiles > 1 {
        findings.push(Finding {
            subject: report.series_id.clone(),
            message: format!(
                "профиль шума меняется внутри серии: {} разных профилей",
                report.profile.distinct_profiles
            ),
        });
    }
    if report.profile.frames_without_profile > 0 && report.profile.frames_without_profile < report.frames as usize {
        findings.push(Finding {
            subject: report.series_id.clone(),
            message: format!(
                "у {} кадров из {} нет профиля шума",
                report.profile.frames_without_profile, report.frames
            ),
        });
    }
    for region in &report.regions {
        if let Some(tail) = region
            .dark
            .as_ref()
            .map(|dark| dark.tail)
            .filter(|tail| tail.tail_pixels > 0)
        {
            findings.push(Finding {
                subject: format!("{} ({})", report.series_id, region.name),
                message: format!(
                    "тёмный хвост (в модель шума не входит): {:.2} % пикселей выше чёрного на {}σ_темн, их средняя дисперсия {:.2} DN² (в {} раз выше остальных)",
                    tail.tail_fraction * 100.0,
                    tail.sigma_multiplier,
                    tail.tail_mean_variance_dn2.unwrap_or(0.0),
                    tail.tail_to_bulk_variance.map_or_else(|| "—".to_owned(), |ratio| format!("{ratio:.1}")),
                ),
            });
        }
    }
    if report.light_flicker {
        findings.push(Finding {
            subject: report.series_id.clone(),
            message: "light_flicker: в подгонку пошли дисперсии с поправкой на мерцание (сырые — в variance_effect)"
                .to_owned(),
        });
    }
}

/// ISO появления явлений по камерам: опорные области закрытого объектива и ровного поля.
fn onsets(series: &[SeriesReport]) -> Vec<OnsetReport> {
    let cameras: BTreeSet<&str> = series.iter().map(|s| s.camera.as_str()).collect();
    let mut reports = Vec::new();
    for camera in cameras {
        for phenomenon in [
            Phenomenon::Dsnu,
            Phenomenon::Prnu,
            Phenomenon::TemporalRowBands,
            Phenomenon::FixedRowBands,
            Phenomenon::TemporalColumnBands,
            Phenomenon::FixedColumnBands,
            Phenomenon::CorrelatedNeighbours,
        ] {
            let observations: BTreeMap<u32, bool> = series
                .iter()
                .filter(|s| s.camera == camera)
                .flat_map(|s| {
                    s.regions
                        .iter()
                        .filter(|r| r.role == RegionRole::Reference)
                        .filter_map(move |r| observe(phenomenon, s, r).map(|present| (s.iso, present)))
                })
                .fold(BTreeMap::new(), |mut acc, (iso, present)| {
                    *acc.entry(iso).or_insert(false) |= present;
                    acc
                });
            reports.push(OnsetReport {
                camera: camera.to_owned(),
                phenomenon,
                first_iso: observations.iter().find(|(_, present)| **present).map(|(iso, _)| *iso),
                checked_iso: observations.keys().copied().collect(),
            });
        }
    }
    reports
}

/// Есть ли явление в области; `None` — явление в этой серии не определено (не та сцена).
fn observe(phenomenon: Phenomenon, series: &SeriesReport, region: &RegionReport) -> Option<bool> {
    let closed_lens = series.scene == "lens_covered";
    // Узор, о котором данных не хватило, — не наблюдение: ни «есть», ни «нет».
    let pattern = region
        .fixed_pattern
        .as_ref()
        .filter(|p| p.availability == crate::fixed_pattern::PatternAvailability::Measured);
    match phenomenon {
        Phenomenon::Dsnu => closed_lens.then(|| pattern.is_some_and(|p| p.pattern_present)),
        Phenomenon::Prnu => pattern
            .filter(|p| p.kind == PatternKind::Prnu)
            .map(|p| p.pattern_present),
        // Полосы и связь соседей по закрытому объективу: на ровном поле их портит свет.
        Phenomenon::TemporalRowBands => closed_lens.then_some(region.bands.temporal_row_bands_present),
        Phenomenon::FixedRowBands => closed_lens.then_some(region.bands.fixed_row_bands_present),
        Phenomenon::TemporalColumnBands => closed_lens.then_some(region.bands.temporal_column_bands_present),
        Phenomenon::FixedColumnBands => closed_lens.then_some(region.bands.fixed_column_bands_present),
        Phenomenon::CorrelatedNeighbours => closed_lens.then_some(region.correlations.correlated_neighbours),
    }
}

#[cfg(test)]
#[path = "aggregate_tests.rs"]
mod tests;
