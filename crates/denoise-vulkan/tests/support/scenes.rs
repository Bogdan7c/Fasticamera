//! Сцены поведения временного слоя на GPU — одни и те же последовательности (размеры, сиды, движение) для каждого
//! варианта, чтобы кандидатов можно было сравнивать числами, а не впечатлением. Каждая сцена возвращает меры; что из
//! них проверять и с какими границами — решает тест кандидата (`behaviour.rs`, `clamp_behaviour.rs`, `texture.rs`).

use denoise_model::{FrameAlignment, HistorySampler, TemporalVariant};
use denoise_vulkan::{HistoryPrecision, TemporalOutcome};
use isp_model::cfa::{BayerPattern, RgbChannel};
use noise_model::{AppliedGain, NormalizedSignal};

use super::{Bench, exposure, mean_and_variance, noise_model, noise_model_at_iso, shift, temporal_params, thresholds};

/// σ одного кадра у отсчёта `(x, y)` при истинном значении плоскости `truth` по модели `model`.
pub fn single_frame_sigma(bench: &Bench, model: &noise_model::NoiseModel, x: u32, y: u32, truth: f64) -> f64 {
    model
        .variance_after_gain(
            bench.geometry.quad_position(x, y),
            NormalizedSignal::new(truth).unwrap(),
            AppliedGain::new(f64::from(bench.gain(x, y))).unwrap(),
        )
        .value()
        .sqrt()
}

/// Сцена в стандартном виде для варианта: раскладка RGGB, выборка билинейная.
fn bench(width: u32, height: u32, precision: HistoryPrecision, variant: TemporalVariant, limit: f32) -> Option<Bench> {
    Bench::new(
        width,
        height,
        BayerPattern::RGGB,
        precision,
        variant,
        temporal_params(limit, HistorySampler::Bilinear),
    )
}

/// Остаточный шум области неподвижной сцены.
#[derive(Debug, Clone, Copy)]
pub struct ResidualNoise {
    /// `σ²_выхода · N / σ²_кадра`: 1 — ровно √N, больше — накопилось меньше.
    pub variance_times_frames: f64,
    /// Сдвиг среднего в сигмах одного кадра и граница 4 стандартных ошибок среднего.
    pub mean_shift: f64,
    pub mean_bound: f64,
}

/// Итог неподвижной сцены.
#[derive(Debug, Clone, Copy)]
pub struct StaticNoise {
    pub frames: u64,
    /// Тени у чёрного (0,1 % белого, значения плоскости местами отрицательные) и середина (25 % белого).
    pub shadows: ResidualNoise,
    pub middle: ResidualNoise,
    pub negative_inputs: usize,
    pub negative_outputs: usize,
    /// Наименьшее и среднее число кадров у отсчётов на краю кадра (2 пикселя) и среднее внутри.
    pub edge_min_count: f32,
    pub edge_mean_count: f64,
    pub interior_mean_count: f64,
}

pub const STATIC_WIDTH: u32 = 128;
pub const STATIC_HEIGHT: u32 = 96;

/// Неподвижная сцена с шумом модели, 12 кадров, предел 16 (не достигается).
pub fn static_noise(variant: TemporalVariant, precision: HistoryPrecision) -> Option<StaticNoise> {
    const FRAMES: u64 = 12;
    let mut bench = bench(STATIC_WIDTH, STATIC_HEIGHT, precision, variant, 16.0)?;
    let model = noise_model();
    // Левая треть — тени у чёрного (0,1 % белого: σ шума чтения ≈ 6× сигнала), остальное — 25 % белого.
    let linear = |x: u32, _y: u32| if x < 40 { 0.001 } else { 0.25 };
    let mut last = None;
    for frame in 0..FRAMES {
        let values = bench.noisy_frame(&model, 77 + frame, linear);
        let facts = bench.facts(thresholds(model), FrameAlignment::AssumedStatic, exposure(100));
        last = Some((values.clone(), bench.run_gpu(&values, &facts).unwrap()));
        bench.advance();
    }
    let (last_input, result) = last.unwrap();
    let region = |columns: std::ops::Range<u32>| {
        let mut normalized = Vec::new();
        for y in 0..STATIC_HEIGHT {
            for x in columns.clone() {
                let index = (y * STATIC_WIDTH + x) as usize;
                let truth = linear(x, y) * f64::from(bench.gain(x, y));
                let error = f64::from(result.output[index]) - truth;
                assert!(error.is_finite(), "({x}, {y})");
                normalized.push(error / single_frame_sigma(&bench, &model, x, y, truth));
            }
        }
        let (mean_z, variance_z) = mean_and_variance(normalized.iter().copied());
        ResidualNoise {
            variance_times_frames: variance_z * FRAMES as f64,
            mean_shift: mean_z,
            mean_bound: 4.0 * (variance_z / normalized.len() as f64).sqrt(),
        }
    };
    let (mut edge, mut interior) = (Vec::new(), Vec::new());
    for y in 0..STATIC_HEIGHT {
        for x in 0..STATIC_WIDTH {
            let count = result.memory.counts().count(x, y);
            let on_edge = x < 2 || y < 2 || x >= STATIC_WIDTH - 2 || y >= STATIC_HEIGHT - 2;
            if on_edge { &mut edge } else { &mut interior }.push(count);
        }
    }
    let mean = |counts: &[f32]| counts.iter().map(|count| f64::from(*count)).sum::<f64>() / counts.len() as f64;
    Some(StaticNoise {
        frames: FRAMES,
        shadows: region(0..40),
        middle: region(40..STATIC_WIDTH),
        negative_inputs: last_input.iter().filter(|value| **value < 0.0).count(),
        negative_outputs: result.output.iter().filter(|value| **value < 0.0).count(),
        edge_min_count: edge.iter().copied().fold(f32::INFINITY, f32::min),
        edge_mean_count: mean(&edge),
        interior_mean_count: mean(&interior),
    })
}

/// Итог сцены с движущимся предметом.
#[derive(Debug, Clone, Copy)]
pub struct MovingObject {
    /// Наибольшее отличие выхода от фона, в сигмах одного кадра, на пути предмета позади него, КРОМЕ полосы 2 пикселя
    /// у его заднего края (там окрестность своего цвета ещё задевает предмет).
    pub trail_behind: f64,
    /// То же в полосе 2 пикселя у заднего края предмета (известная слабость зажима к окрестности).
    pub trail_at_edge: f64,
    /// Наибольшее число кадров на открывшемся за последний кадр фоне вне полосы у края.
    pub uncovered_max_count: f32,
    /// Наибольшее число кадров в полосе у края.
    pub edge_max_count: f32,
    /// Наименьшее число кадров на фоне вдали от пути предмета.
    pub far_min_count: f32,
    /// Передний край: насколько выход на только что накрытых предметом отсчётах отстаёт от предмета, в сигмах одного
    /// кадра, — дальше 2 пикселей от краёв предмета (окрестность уже вся на предмете) и в полосе 2 пикселя у края.
    pub lag_inside: f64,
    pub lag_at_edge: f64,
}

/// Предмет 16×16 (0,8 против фона 0,3) едет на 4 пикселя за кадр по неподвижному фону, 8 кадров, F16.
pub fn moving_object(variant: TemporalVariant) -> Option<MovingObject> {
    const FRAMES: u64 = 8;
    const WIDTH: u32 = 96;
    let mut bench = bench(WIDTH, 64, HistoryPrecision::F16, variant, 16.0)?;
    let model = noise_model();
    let object_left = |frame: u64| 10 + 4 * frame as u32;
    let mut last = None;
    for frame in 0..FRAMES {
        let left = object_left(frame);
        let linear = move |x: u32, y: u32| {
            if (left..left + 16).contains(&x) && (24..40).contains(&y) {
                0.8
            } else {
                0.3
            }
        };
        let values = bench.noisy_frame(&model, 500 + frame, linear);
        let facts = bench.facts(thresholds(model), FrameAlignment::AssumedStatic, exposure(100));
        last = Some(bench.run_gpu(&values, &facts).unwrap());
        bench.advance();
    }
    let result = last.unwrap();
    let final_left = object_left(FRAMES - 1);
    let edge_start = final_left - 2;
    let (mut trail_behind, mut trail_at_edge) = (0.0f64, 0.0f64);
    let (mut uncovered_max_count, mut edge_max_count) = (0.0f32, 0.0f32);
    for y in 24..40u32 {
        for x in object_left(0)..final_left {
            let index = (y * WIDTH + x) as usize;
            let truth = 0.3 * f64::from(bench.gain(x, y));
            let sigma = single_frame_sigma(&bench, &model, x, y, truth);
            let trail = (f64::from(result.output[index]) - truth).abs() / sigma;
            let count = result.memory.counts().count(x, y);
            if x >= edge_start {
                trail_at_edge = trail_at_edge.max(trail);
                edge_max_count = edge_max_count.max(count);
            } else {
                trail_behind = trail_behind.max(trail);
                if x >= object_left(FRAMES - 2) {
                    uncovered_max_count = uncovered_max_count.max(count);
                }
            }
        }
    }
    // Только что накрытые: [left(F − 2) + 16, final_left + 16); полоса у переднего края — последние 2 пикселя.
    let (mut lag_inside, mut lag_at_edge) = (0.0f64, 0.0f64);
    for y in 24..40u32 {
        for x in object_left(FRAMES - 2) + 16..final_left + 16 {
            let index = (y * WIDTH + x) as usize;
            // Предмет у красного и синего (усиление баланса 2 и 1,67) выше обрезки: истина там — уровень обрезки.
            let truth = (0.8 * f64::from(bench.gain(x, y))).min(f64::from(bench.clip_level(x, y)));
            let sigma = single_frame_sigma(&bench, &model, x, y, truth);
            let lag = (f64::from(result.output[index]) - truth).abs() / sigma;
            // У края — 2 пикселя от переднего края ИЛИ от верхнего/нижнего края предмета (там окрестность тоже задевает фон).
            if x >= final_left + 14 || !(26..38).contains(&y) {
                lag_at_edge = lag_at_edge.max(lag);
            } else {
                lag_inside = lag_inside.max(lag);
            }
        }
    }
    let far_min_count = (50..64u32)
        .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
        .map(|(x, y)| result.memory.counts().count(x, y))
        .fold(f32::INFINITY, f32::min);
    Some(MovingObject {
        trail_behind,
        trail_at_edge,
        uncovered_max_count,
        edge_max_count,
        far_min_count,
        lag_inside,
        lag_at_edge,
    })
}

/// Итог смены экспозиции.
#[derive(Debug, Clone, Copy)]
pub struct ExposureChange {
    pub frames: u64,
    /// Доля отсчётов, накопивших все кадры.
    pub full_fraction: f64,
    /// Среднее выхода / среднее истины новой яркости.
    pub mean_ratio: f64,
    pub restarts: u64,
    /// Все кадры после первого сложены (а не начаты заново).
    pub all_folded: bool,
}

/// Экспозиция вдвое больше с 6-го из 10 кадров (ISO 100 → 200), F32, предел 32.
pub fn exposure_change(variant: TemporalVariant) -> Option<ExposureChange> {
    const FRAMES: u64 = 10;
    const STEP: u64 = 6;
    let mut bench = bench(64, 48, HistoryPrecision::F32, variant, 32.0)?;
    let base = |x: u32, y: u32| 0.1 + 0.05 * (f64::from(x) * 0.4).sin() * (f64::from(y) * 0.25).cos();
    let mut last = None;
    let mut all_folded = true;
    for frame in 0..FRAMES {
        let iso_scale = if frame >= STEP { 2.0 } else { 1.0 };
        let model = noise_model_at_iso(iso_scale);
        let values = bench.noisy_frame(&model, 900 + frame, |x, y| base(x, y) * iso_scale);
        let facts = bench.facts(
            thresholds(model),
            FrameAlignment::AssumedStatic,
            exposure(100 * iso_scale as u32),
        );
        last = Some(bench.run_gpu(&values, &facts).unwrap());
        all_folded &= frame == 0 || matches!(bench.denoiser.last_outcome(), TemporalOutcome::Folded { .. });
        bench.advance();
    }
    let result = last.unwrap();
    let counts = result.memory.counts().counts();
    let full = counts.iter().filter(|count| **count >= FRAMES as f32).count();
    let (mut output_sum, mut truth_sum) = (0.0, 0.0);
    for y in 0..48u32 {
        for x in 0..64u32 {
            output_sum += f64::from(result.output[(y * 64 + x) as usize]);
            truth_sum += base(x, y) * 2.0 * f64::from(bench.gain(x, y));
        }
    }
    Some(ExposureChange {
        frames: FRAMES,
        full_fraction: full as f64 / counts.len() as f64,
        mean_ratio: output_sum / truth_sum,
        restarts: bench.denoiser.accounting().total_restarts(),
        all_folded,
    })
}

/// Итог переноса у края кадра: по каждой раскладке — наименьшее число кадров в двух правых столбцах (за краем памяти)
/// и внутри (столбцы 0…55).
pub fn edge_shift(variant: TemporalVariant, pattern: BayerPattern) -> Option<(f32, f32)> {
    let mut bench = Bench::new(
        64,
        32,
        pattern,
        HistoryPrecision::F16,
        variant,
        temporal_params(16.0, HistorySampler::Bilinear),
    )?;
    let model = noise_model();
    let mut last = None;
    for frame in 0..4u64 {
        // Плоская сцена: перенос не создаёт отличий, отбрасывать нечего.
        let values = bench.noisy_frame(&model, 40 + frame, |_, _| 0.2);
        let facts = bench.facts(thresholds(model), shift(1.5, 0.0), exposure(100));
        last = Some(bench.run_gpu(&values, &facts).unwrap());
        bench.advance();
    }
    let memory = last.unwrap().memory;
    let mut beyond_max = 0.0f32;
    let mut interior_min = f32::INFINITY;
    for y in 0..32u32 {
        for x in 62..64u32 {
            beyond_max = beyond_max.max(memory.counts().count(x, y));
        }
        for x in 0..56u32 {
            interior_min = interior_min.min(memory.counts().count(x, y));
        }
    }
    Some((beyond_max, interior_min))
}

/// Итог цветного края с фактурой при дробном переносе.
#[derive(Debug, Clone, Copy)]
pub struct Texture {
    /// Наибольшая средняя ошибка красного вдали от края (смешение с зелёным дало бы ≈ 0,2).
    pub red_bias: f64,
    /// Доля амплитуды фактуры зелёного в выходе относительно истины.
    pub texture_retained: f64,
    /// Среднее число сложенных кадров у зелёного.
    pub green_frames: f64,
}

const TEXTURE_WIDTH: u32 = 128;
const TEXTURE_HEIGHT: u32 = 64;
const TEXTURE_FRAMES: u64 = 12;
/// Сдвиг камеры за кадр, пиксели плоскости (не двоичная доля: веса выборки «неудобные»).
const TEXTURE_SHIFT_X: f64 = 0.37;
/// Период фактуры зелёного, пиксели (6 узлов подсетки цвета: частота ≈ 1/3 предела подсетки).
const TEXTURE_PERIOD: f64 = 12.0;
const TEXTURE_AMPLITUDE: f64 = 0.06;

/// Линейная сцена по цвету в координате сцены `scene_x`: красный — край 0,04 → 0,40 на x = 64, зелёный — фактура
/// вокруг 0,25, синий — 0,15.
fn texture_scene(colour: RgbChannel, scene_x: f64) -> f64 {
    match colour {
        RgbChannel::Red => {
            if scene_x < 64.0 {
                0.04
            } else {
                0.40
            }
        }
        RgbChannel::Green => 0.25 + TEXTURE_AMPLITUDE * (std::f64::consts::TAU * scene_x / TEXTURE_PERIOD).sin(),
        RgbChannel::Blue => 0.15,
    }
}

/// Дробный перенос камеры (0,37 пикселя за кадр) по цветному краю с мелкой фактурой, 12 кадров, GRBG, F16.
pub fn texture(variant: TemporalVariant, sampler: HistorySampler) -> Option<Texture> {
    let mut bench = Bench::new(
        TEXTURE_WIDTH,
        TEXTURE_HEIGHT,
        BayerPattern::GRBG,
        HistoryPrecision::F16,
        variant,
        temporal_params(16.0, sampler),
    )?;
    let model = noise_model();
    let facts_meaning = bench.meaning.meaning.facts().clone();
    let mut last = None;
    for frame in 0..TEXTURE_FRAMES {
        let offset = frame as f64 * TEXTURE_SHIFT_X;
        let values = bench.noisy_frame(&model, 300 + frame, |x, y| {
            texture_scene(facts_meaning.sample_color(x, y), f64::from(x) + 0.5 + offset)
        });
        let facts = bench.facts(thresholds(model), shift(TEXTURE_SHIFT_X, 0.0), exposure(100));
        last = Some(bench.run_gpu(&values, &facts).unwrap());
        bench.advance();
    }
    let result = last.unwrap();
    let offset = (TEXTURE_FRAMES - 1) as f64 * TEXTURE_SHIFT_X;
    let (mut red_sum, mut red_count) = ([0.0f64; 2], [0usize; 2]);
    let (mut projection_sin, mut projection_cos, mut green_count, mut green_frames) = (0.0, 0.0, 0usize, 0.0);
    // Правые 16 столбцов — за краем памяти при переносе (там 1 кадр), их не меряем.
    for y in 0..TEXTURE_HEIGHT {
        for x in 0..TEXTURE_WIDTH - 16 {
            let index = (y * TEXTURE_WIDTH + x) as usize;
            let colour = facts_meaning.sample_color(x, y);
            let scene_x = f64::from(x) + 0.5 + offset;
            let gain = f64::from(bench.gain(x, y));
            let output = f64::from(result.output[index]) / gain;
            match colour {
                RgbChannel::Red if (scene_x - 64.0).abs() > 6.0 => {
                    let side = usize::from(scene_x >= 64.0);
                    red_sum[side] += output - texture_scene(colour, scene_x);
                    red_count[side] += 1;
                }
                RgbChannel::Green => {
                    let phase = std::f64::consts::TAU * scene_x / TEXTURE_PERIOD;
                    projection_sin += (output - 0.25) * phase.sin();
                    projection_cos += (output - 0.25) * phase.cos();
                    green_count += 1;
                    green_frames += f64::from(result.memory.counts().count(x, y));
                }
                _ => {}
            }
        }
    }
    let red_bias = (0..2)
        .map(|side| (red_sum[side] / red_count[side] as f64).abs())
        .fold(0.0, f64::max);
    // Амплитуда синусоиды по проекции (сдвиг фазы тоже учтён).
    let amplitude = 2.0 * (projection_sin.powi(2) + projection_cos.powi(2)).sqrt() / green_count as f64;
    Some(Texture {
        red_bias,
        texture_retained: amplitude / TEXTURE_AMPLITUDE,
        green_frames: green_frames / green_count as f64,
    })
}
