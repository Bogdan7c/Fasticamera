//! Дробный перенос камеры по цветному краю с мелкой фактурой за 12 кадров: цвета не смешиваются ни одной выборкой,
//! а фактура не размывается от кадра к кадру сильнее названной границы (сравнение способов выборки).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "падение — способ сообщить о провале теста"
)]

mod support;

use denoise_model::{HistorySampler, NoiseCheckParams, TemporalVariant};
use support::scenes;

fn measure(sampler: HistorySampler) -> Option<scenes::Texture> {
    scenes::texture(TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()), sampler)
}

#[test]
fn fractional_shift_keeps_colours_apart_and_bounds_texture_blur_per_sampler() {
    // (выборка, наименьшая сохранённая доля фактуры). Замер на ПК (Radeon 780M, 12 кадров, период 12 пикселей,
    // амплитуда 0,06 при σ ≈ 0,017): ближайший 0,78, билинейная 0,67, Catmull–Rom 0,94. Границы — замер с запасом
    // ≈ 0,05–0,08. Билинейная мылит заметно: размытие за кадр меньше шума, проверка по модели шума его принимает и
    // копит (находка для стенда: на фактуре — Catmull–Rom).
    let mut retained = Vec::new();
    for (sampler, least_retained) in [
        (HistorySampler::Nearest, 0.7),
        (HistorySampler::Bilinear, 0.6),
        (HistorySampler::CatmullRom, 0.9),
    ] {
        let Some(measured) = measure(sampler) else {
            return;
        };
        eprintln!(
            "{sampler:?}: красный сдвинут на {:.5}, фактура {:.3}, кадров у зелёного {:.2}",
            measured.red_bias, measured.texture_retained, measured.green_frames
        );
        // Смешение с зелёным (0,25 против 0,04/0,40) дало бы сдвиг ≈ 0,1–0,2; шум среднего — ≈ 10⁻⁴.
        assert!(
            measured.red_bias < 2e-3,
            "{sampler:?}: цвета смешались, сдвиг красного {}",
            measured.red_bias
        );
        assert!(
            (least_retained..1.05).contains(&measured.texture_retained),
            "{sampler:?}: фактура {} (граница {least_retained})",
            measured.texture_retained
        );
        // Слой действительно складывал (иначе тест о размытии ничего не проверяет).
        assert!(measured.green_frames > 3.0, "{sampler:?}: {}", measured.green_frames);
        retained.push(measured.texture_retained);
    }
    // Порядок способов выборки по сохранению фактуры: Catmull–Rom лучше билинейной.
    if let [_, bilinear, catmull_rom] = retained[..] {
        assert!(catmull_rom > bilinear + 0.15, "{retained:?}");
    }
}
