//! Робастные оценки: медиана, MAD и дисперсия без выбросов (горячие пиксели не должны портить меры узора).

/// Медиана; `None` для пустого набора. Входной срез не меняется.
pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let middle = sorted.len() / 2;
    Some(if sorted.len() % 2 == 1 {
        sorted[middle]
    } else {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    })
}

/// Связь MAD с σ нормального распределения: `σ = 1,4826·MAD`.
const MAD_TO_SIGMA: f64 = 1.4826;

/// Дисперсия значений без выбросов (дальше `sigma_multiplier` робастных σ от медианы).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrimmedVariance {
    /// Несмещённая дисперсия оставшихся значений (0, если осталось меньше двух).
    pub variance: f64,
    /// Сколько значений осталось.
    pub kept: usize,
    /// Сколько отброшено как выбросы.
    pub excluded: usize,
}

/// Дисперсия без выбросов. Робастная σ — по MAD: горячие пиксели не раздувают её, как раздули бы обычную σ.
pub fn trimmed_variance(values: &[f64], sigma_multiplier: f64) -> TrimmedVariance {
    let Some(center) = median(values) else {
        return TrimmedVariance {
            variance: 0.0,
            kept: 0,
            excluded: 0,
        };
    };
    let deviations: Vec<f64> = values.iter().map(|value| (value - center).abs()).collect();
    let robust_sigma = median(&deviations).unwrap_or(0.0) * MAD_TO_SIGMA;
    let limit = sigma_multiplier * robust_sigma;
    let kept: Vec<f64> = if robust_sigma > 0.0 {
        values
            .iter()
            .copied()
            .filter(|value| (value - center).abs() <= limit)
            .collect()
    } else {
        // MAD = 0 (больше половины значений равны): робастной шкалы нет, выбросов не отбрасываем.
        values.to_vec()
    };
    let excluded = values.len() - kept.len();
    let variance = if kept.len() < 2 {
        0.0
    } else {
        let mean = kept.iter().sum::<f64>() / kept.len() as f64;
        kept.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / (kept.len() - 1) as f64
    };
    TrimmedVariance {
        variance,
        kept: kept.len(),
        excluded,
    }
}

#[cfg(test)]
#[path = "robust_tests.rs"]
mod tests;
