//! Настройки замера: пороги и сетки. Ничего не зашито в расчёт — каждое число тут с объяснением,
//! откуда оно и на что влияет. Настройки самого модуля движения (сетка плиток, пирамида) лежат
//! в `MotionConfig`: замер идёт ровно теми значениями, что получит продукт.

use camera_motion::MotionConfig;

/// Перебор поправки часов гироскопа, миллисекунды.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockScanRange {
    pub from_ms: f64,
    pub to_ms: f64,
    pub step_ms: f64,
}

impl ClockScanRange {
    /// Разбирает `от:до:шаг`; `None` — не по форме или не по смыслу (шаг ≤ 0, от > до, не числа).
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split(':').map(|part| part.trim().parse::<f64>().ok());
        let (from_ms, to_ms, step_ms) = (parts.next()??, parts.next()??, parts.next()??);
        if parts.next().is_some() {
            return None;
        }
        let range = Self {
            from_ms,
            to_ms,
            step_ms,
        };
        range.is_valid().then_some(range)
    }

    fn is_valid(&self) -> bool {
        [self.from_ms, self.to_ms, self.step_ms]
            .iter()
            .all(|value| value.is_finite())
            && self.step_ms > 0.0
            && self.from_ms <= self.to_ms
    }

    /// Все пробные поправки по возрастанию.
    pub fn candidates_ms(&self) -> Vec<f64> {
        let steps = ((self.to_ms - self.from_ms) / self.step_ms + 1e-9).floor() as usize;
        (0..=steps)
            .map(|step| self.from_ms + step as f64 * self.step_ms)
            .collect()
    }

    /// Наибольший сдвиг по модулю: на столько надо расширять срез гироскопа вокруг пары кадров.
    pub fn max_abs_ms(&self) -> f64 {
        self.from_ms.abs().max(self.to_ms.abs())
    }
}

impl Default for ClockScanRange {
    /// ±20 мс шагом 0,5 мс: датчик даёт 402 Гц (2,5 мс), реальный сдвиг по замеру главного агента 1–3 мс.
    fn default() -> Self {
        Self {
            from_ms: -20.0,
            to_ms: 20.0,
            step_ms: 0.5,
        }
    }
}

/// Пороги классов движения по угловой скорости (среднеквадратичной по всей серии), рад/с.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionClassThresholds {
    /// Меньше — «покой» (штатив: шум гироскопа ≈ 0,003 рад/с).
    pub still_below: f64,
    /// Меньше — «дрожь рук» (стоя, лёгкие движения; 0,25 рад/с ≈ 14°/с).
    pub hand_shake_below: f64,
    /// Меньше — «медленное движение» (шаг, медленная панорама); больше — «быстрое».
    pub slow_motion_below: f64,
}

/// Доля движущегося по пикселям.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovingSettings {
    /// Сторона блока в пикселях уровня 0 пирамиды (8×8 по брифу).
    pub block_side: usize,
    /// Блок «движется», если средний |остаток| в нём больше `σ шума × это число`. Среднее по 64
    /// пикселям шума имеет разброс σ·0,075, поэтому 2,5σ — далеко за шумом, но ниже заметного движения.
    pub block_threshold_sigmas: f64,
    /// Нижняя граница σ шума разности (единицы яркости уровня 0): без неё на пустой тёмной сцене
    /// σ≈0 и любой блок «двигался» бы.
    pub noise_floor: f64,
    /// Шаг прореживания пикселей при оценке σ по MAD: оценке хватает ~100 тысяч значений.
    pub noise_sample_stride: usize,
    /// Блок без хотя бы этой доли пикселей в кадре (после переноса) в расчёт не идёт.
    pub min_block_valid_fraction: f64,
    /// Мерцание: размах отношения строк — от квантиля `swing_low_quantile` до `1 − swing_low_quantile`.
    /// 2 % с каждой стороны отбрасывают единичные строки с пересветом или краем кадра, но не полосы света.
    pub swing_low_quantile: f64,
    /// Меньше годных строк — размах мерцания не считается: по десятку строк полосы сети (период — сотни
    /// строк) не отличить от шума отношения.
    pub min_rows_for_swing: usize,
}

/// Все настройки замера.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasureSettings {
    /// Настройки модуля движения (его умолчания; часы берутся из профиля).
    pub motion: MotionConfig,
    /// Перебор часов.
    pub clock_scan: ClockScanRange,
    /// Полос по высоте кадра для гироскопа «с перекосом затвора» (против одной).
    pub shutter_bands: u32,
    /// Отступ углов от края кадра, доля стороны.
    pub corner_inset_fraction: f64,
    /// Классы движения.
    pub class: MotionClassThresholds,
    /// Блоки движущегося.
    pub moving: MovingSettings,
    /// Серия с размахом мерцания (медиана по парам) больше этого помечается: полосы света сети
    /// могут сдвигать оценку по y. 2 % — заметно по строкам, но ещё не тонет в шуме отношения.
    pub flicker_warning_swing: f64,
    /// Серия считается «с заметным движением» для часов, если медиана сдвига центра по гироскопу
    /// не меньше этого, пиксели: меньше — сдвиг часов не виден на фоне шума оценки.
    pub min_motion_px: f64,
    /// Пара участвует в переборе часов, если сдвиг по картинке не меньше этого (меньше — остаток
    /// от часов не зависит).
    pub scan_min_pair_shift_px: f64,
    /// Во сколько раз порог фактуры плитки (`min_tile_information`) ниже на вырезках штативных серий.
    /// Вырезки 512×512 снимались на тёмной сцене: при пороге полного кадра фактуры не находится нигде
    /// (ISO 100–800), а дно оценки по ISO нужно именно там. Цена — на высоком ISO фактурой считается
    /// и шум, поэтому дно на вырезках — «дно при слабой фактуре», а не оценка по хорошей сцене.
    pub crop_texture_relaxation: f64,
    /// Границы колец по радиусу для сравнения «картинка / гироскоп» (доля половины диагонали кадра).
    /// На сетке плиток 6×4 это 4 плитки в центре (радиус ≈ 0,2), 12 в середине (0,43–0,6) и 8 у края (0,68–0,8).
    pub rings: crate::tile_rings::RingBounds,
    /// Кольцо без суммарного квадрата сдвига гироскопа больше этого (px²) отношения не получает.
    pub ring_min_gyro_energy_px2: f64,
    /// Ось буфера (отношение «картинка / гироскоп» по x и по y) без суммарного квадрата сдвига гироскопа
    /// больше этого (px²) отношения не получает: наклон через ноль имеет ошибку σ/√энергия, и при 25 px²
    /// шум картинки 0,3 px даёт ошибку отношения ≈ 0,06 — меньше разницы, которую ищем (≈ 0,1).
    pub axis_gain_min_gyro_energy_px2: f64,
    /// Меньше годных пар — вывода «разброс плиток против движения» нет: пары делятся на трети по движению,
    /// и в каждой трети нужно хотя бы две пары, чтобы медиана не была одним случайным значением.
    pub scatter_min_pairs: usize,
    /// Для подгонки осей нужно столько годных пар.
    pub min_pairs_for_fit: usize,
    /// Допуск ошибки фокуса: эффективный фокус в пределах ±5 % ожидаемого — «согласуется».
    pub focal_tolerance: f64,
    /// Допуск формы матрицы осей: относительный остаток подгонки к ожидаемой матрице.
    pub axes_misfit_tolerance: f64,
    /// Доля добавки к диагонали нормальных уравнений подгонки осей (см. `linalg::fit_linear_3`).
    pub axes_ridge_fraction: f64,
}

impl Default for MeasureSettings {
    fn default() -> Self {
        Self {
            motion: MotionConfig::default(),
            clock_scan: ClockScanRange::default(),
            shutter_bands: 8,
            corner_inset_fraction: 0.1,
            class: MotionClassThresholds {
                still_below: 0.02,
                hand_shake_below: 0.25,
                slow_motion_below: 1.0,
            },
            moving: MovingSettings {
                block_side: 8,
                block_threshold_sigmas: 2.5,
                noise_floor: 1.0,
                noise_sample_stride: 7,
                min_block_valid_fraction: 0.75,
                swing_low_quantile: 0.02,
                min_rows_for_swing: 16,
            },
            flicker_warning_swing: 0.02,
            min_motion_px: 1.0,
            scan_min_pair_shift_px: 0.5,
            crop_texture_relaxation: 0.1,
            rings: crate::tile_rings::RingBounds {
                inner: 0.35,
                outer: 0.65,
            },
            ring_min_gyro_energy_px2: 25.0,
            axis_gain_min_gyro_energy_px2: 25.0,
            scatter_min_pairs: 6,
            min_pairs_for_fit: 20,
            focal_tolerance: 0.05,
            axes_misfit_tolerance: 0.15,
            axes_ridge_fraction: 1e-4,
        }
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod settings_tests;
