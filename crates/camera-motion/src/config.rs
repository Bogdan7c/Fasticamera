//! Настройки модуля движения. Умолчания — стартовые, подобраны замером сессии denoise 04
//! (`user/denoise/results/04.md`); продукт читает их из своей секции конфига (сессии 08–09).

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::units::PixelDistance;

/// Все настройки модуля.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MotionConfig {
    pub gyro: GyroConfig,
    pub image: ImageAlignConfig,
    pub limits: MotionLimits,
}

/// Гироскоп: допуск дыр и полосы перекоса затвора. Поправка часов — свойство камеры и живёт в
/// [`crate::geometry::CameraGeometry`] (её даёт профиль устройства), а не в общих настройках.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GyroConfig {
    /// Наибольший промежуток между соседними показаниями, который ещё не дыра. Датчик даёт 402 Гц
    /// (шаг ≈ 2,5 мс); 10 мс = три потерянных подряд — тот же порог, что у `raw-series::GyroPolicy`.
    pub max_gap: Duration,
    /// На сколько полос по высоте кадра считать поворот, чтобы учесть перекос затвора.
    /// 1 — один поворот на кадр (по средней строке); допустимо 1…`MAX_ROLLING_SHUTTER_BANDS`.
    pub rolling_shutter_bands: u32,
}

/// Совмещение по картинке (эталон на CPU; порт на GPU — сессия 05).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageAlignConfig {
    /// Уровень пирамиды, на котором заканчивается уточнение: 0 — половинное разрешение мозаики
    /// (квадрат 2×2 → пиксель), каждый следующий — ещё в 2 раза меньше.
    pub finest_level: u32,
    /// Сколько уровней пирамиды всего (самый грубый — `levels − 1`). Определяет, какой сдвиг
    /// находится без подсказки: примерно ±(2^levels) пикселей буфера.
    pub levels: u32,
    /// Сетка плиток на кадре: столбцов × строк.
    pub tile_columns: u32,
    pub tile_rows: u32,
    /// Итераций уточнения сдвига плитки на одном уровне (останов раньше — по `convergence_px`).
    pub max_iterations_per_level: u32,
    /// Шаг уточнения меньше этого (в пикселях уровня) — плитка сошлась.
    pub convergence_px: f64,
    /// Плитка с остатком больше этого (в пикселях буфера) после общей подгонки — выброс
    /// (движущийся предмет или ошибка совмещения), в ответ не идёт.
    pub outlier_threshold_px: f64,
    /// Наименьшая доля годных плиток, при которой картинке можно верить.
    pub min_inlier_share: f64,
    /// Наименьшая «информация» плитки `N·λmin/σ²` (N — пикселей, λmin — меньшее собственное число
    /// матрицы структуры, σ² — шум), при которой её сдвиг вообще мерится. 1000 ≈ ошибка сдвига
    /// 1/√1000 ≈ 0,03 пикселя уровня; ровная шумная плитка этот порог не проходит.
    pub min_tile_information: f64,
    /// Наименьшее число согласных плиток, при котором поправка вообще принимается (аффинная модель,
    /// 6 параметров). Ровно 3 точки подгоняются точно (остаток 0 — «ошибки нет» было бы ложью), поэтому
    /// по умолчанию 6: на остаток остаётся 2·(6−3) = 6 степеней свободы. Меньше 4 — ошибка настроек
    /// (`ImageAlignConfigError::TooFewAffineInliers`): степеней свободы не осталось бы.
    pub min_affine_inliers: u32,
    /// Наименьшее число согласных плиток для полной модели поправки — гомографии (8 параметров: аффинные
    /// и два перспективных; нужна, потому что ошибка поворота подсказки гироскопа даёт перспективные
    /// члены). Если согласных меньше, но не меньше `min_affine_inliers`, подгонка честно откатывается
    /// на аффинную. На 8 параметров при 8 плитках остаётся 2·8−8 = 8 степеней свободы. Меньше 5 — ошибка
    /// настроек (`ImageAlignConfigError::TooFewPerspectiveInliers`).
    pub min_perspective_inliers: u32,
    /// Во сколько раз гомография (8 параметров) должна значимо уменьшить остаток по сравнению с аффинной
    /// (6), чтобы быть принятой: F-отношение `((RSS₆ − RSS₈)/2) / (RSS₈/(2n − 8))`. 10 — выше порога
    /// 1 % даже при немногих плитках: F₁%(2, 2n−8) = 8,65 при 8 плитках, 7,56 при 9, 6,93 при 10
    /// и 5,85 при 14. Суммы квадратов невзвешенные при взвешенной подгонке, поэтому это ориентир, а не
    /// точный критерий: ложных гомографий на шумных кадрах не будет, а ошибка поворота подсказки в
    /// несколько миллирадиан даёт F в сотни.
    pub perspective_significance_ratio: f64,
    /// Нижняя граница заявляемого остатка согласных плиток, пиксели буфера. Даже у идеальных плиток
    /// есть неучтённая ошибка (билинейное чтение, квантование, неточность модели): чистые тесты дают
    /// 0,01–0,02 px на плитку, реальный шумовой пол оценки сдвига плитки — несколько сотых. 0,05 px
    /// — осторожный пол: заявлять ошибку меньше него не надо.
    pub residual_noise_floor_px: f64,
    /// Во сколько раз заявляемая ошибка переноса (`ImageFit::expected_error_at`) больше ошибки по
    /// ковариации МНК. Ковариация считает плитки независимыми, а у сенсора их ошибки связаны (шум строк,
    /// общая неточность модели): на штативных сериях основной (`20261129-211731_cam2`, `-211749_cam2`,
    /// замер сессии denoise 04 после правки) среднеквадратичный |сдвиг| у центра — 0,22 px при
    /// ковариационной ошибке 0,13–0,14 px, то есть в 1,6 раза больше; с множителем заявляется 0,21–0,23 px.
    /// Часть расхождения может быть настоящим дрожанием штатива или линзы, поэтому 1,6 — осторожная
    /// верхняя оценка, а не точная поправка.
    pub expected_error_gain: f64,
    /// Разрешать ли запасную 2-параметрическую модель переноса (tx, ty), когда текстурные
    /// плитки лежат в одной полосе или их 3–5 (мало для 6-DOF аффинной модели).
    #[serde(default = "default_allow_translation_fallback")]
    pub allow_translation_fallback: bool,
    /// Наименьшее число согласных плиток для запасного 2-DOF переноса (не меньше 3).
    #[serde(default = "default_min_translation_inliers")]
    pub min_translation_inliers: u32,
}

const fn default_allow_translation_fallback() -> bool {
    true
}

const fn default_min_translation_inliers() -> u32 {
    3
}

/// Пределы ответа.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MotionLimits {
    /// Сдвиг середины кадра больше этого (в пикселях буфера) — «движение слишком велико»:
    /// совмещать бесполезно, кадр размыт движением.
    pub max_center_shift_px: f64,
    /// Наибольший допустимый смаз оптической оси за выдержку целевого кадра (в пикселях буфера),
    /// бэклог 14: отсекает смазанные кадры по скорости движения за выдержку, а не по одному сдвигу
    /// между кадрами (длинная серия при короткой выдержке остаётся резкой).
    #[serde(default = "default_max_exposure_blur_px")]
    pub max_exposure_blur_px: f64,
    /// Предел смаза за выдержку при работающей оптической стабилизации (OIS), пиксели буфера:
    /// на 1/20–1/12 с гладкая панорама по гироскопу выглядит как 25–40 px, хотя линза удерживает
    /// резкость и картинка совмещается. Отсекает только явный рывок >80 px.
    #[serde(default = "default_ois_max_exposure_blur_px")]
    pub ois_max_exposure_blur_px: f64,
    /// Ожидаемая ошибка ответа только по гироскопу у оптической оси, когда стабилизации нет (ширик, фронт).
    pub gyro_only_without_stabilization: GyroOnlyError,
    /// Ожидаемая ошибка ответа только по гироскопу при работающей стабилизации без данных линзы
    /// (основная): гироскоп видит руку, а линза уже погасила её дрожание.
    pub gyro_only_with_stabilization: GyroOnlyError,
}

const fn default_max_exposure_blur_px() -> f64 {
    20.0
}

const fn default_ois_max_exposure_blur_px() -> f64 {
    80.0
}

/// Ожидаемая ошибка ответа только по гироскопу: `пол + доля · |предсказанный сдвиг у оси|`.
///
/// Ошибка не постоянна (замер 04): она растёт вместе с движением. Без стабилизации её дают сдвиг
/// часов, параллакс от смещения руки на панораме и дисторсия; со стабилизацией без данных линзы
/// линза гасит почти всё дрожание руки, поэтому ошибка — почти весь предсказанный сдвиг.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GyroOnlyError {
    /// Ошибка при нулевом предсказанном сдвиге, пиксели буфера.
    pub floor_px: f64,
    /// Доля предсказанного сдвига, которая добавляется к ошибке (1 — «верить нельзя вовсе»).
    pub share_of_predicted_shift: f64,
}

impl GyroOnlyError {
    /// Ошибка для предсказанного сдвига оптической оси.
    pub fn for_predicted_shift(&self, predicted_shift: PixelDistance) -> PixelDistance {
        PixelDistance(self.floor_px + self.share_of_predicted_shift * predicted_shift.pixels())
    }
}

impl Default for MotionConfig {
    fn default() -> Self {
        Self {
            gyro: GyroConfig {
                max_gap: Duration::from_millis(10),
                rolling_shutter_bands: 1,
            },
            image: ImageAlignConfig {
                finest_level: 1,
                levels: 6,
                tile_columns: 6,
                tile_rows: 4,
                max_iterations_per_level: 12,
                convergence_px: 0.01,
                outlier_threshold_px: 1.5,
                min_inlier_share: 0.5,
                min_tile_information: 1000.0,
                min_affine_inliers: 6,
                min_perspective_inliers: 8,
                perspective_significance_ratio: 10.0,
                residual_noise_floor_px: 0.05,
                expected_error_gain: 1.6,
                allow_translation_fallback: default_allow_translation_fallback(),
                min_translation_inliers: default_min_translation_inliers(),
            },
            limits: MotionLimits {
                max_center_shift_px: 256.0,
                max_exposure_blur_px: default_max_exposure_blur_px(),
                ois_max_exposure_blur_px: default_ois_max_exposure_blur_px(),
                // Без стабилизации: ширик на дрожи — остаток к картинке p90 0,5–1,3 px, на панорамах
                // картинка расходится с гироскопом на 12–18 % сдвига (замер 04).
                gyro_only_without_stabilization: GyroOnlyError {
                    floor_px: 0.5,
                    share_of_predicted_shift: 0.2,
                },
                // Со стабилизацией: основная на дрожи — линза гасит ≈ 97 % (медиана по сериям),
                // ошибка ≈ весь предсказанный сдвиг (замер 04).
                gyro_only_with_stabilization: GyroOnlyError {
                    floor_px: 0.5,
                    share_of_predicted_shift: 1.0,
                },
            },
        }
    }
}
