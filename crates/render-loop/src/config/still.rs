//! Секция `still`: как рендер выбирает кадр для снимка и проявляет его между кадрами видоискателя
//! (сессия 14, решения 139, 140, 142).
//!
//! Числа с пометкой `[estimate]` — оценки до замера на телефоне (14c), «подгонка, не Apple».

use isp_vulkan::photo::{PhotoConfig, PhotoError};
use serde::{Deserialize, Serialize};

/// Наибольший срок любого ожидания, мс (минута): больше — почти наверняка ошибка единиц.
pub const MAX_STILL_WAIT_MS: u32 = 60_000;
/// Наибольшая ёмкость очереди снимков: предел «разумной памяти» (один ждущий снимок ≈ 45 МБ, решение 140).
pub const MAX_STILL_QUEUE_CAPACITY: u32 = 64;
/// Наибольшее число полос на один показанный кадр: больше — это уже «весь снимок в один кадр».
pub const MAX_SLICES_PER_FRAME: u32 = 64;
/// Наибольшая ёмкость журналов кадров (показы, параметры): больше — расход памяти без пользы.
pub const MAX_STILL_LOG_CAPACITY: u32 = 4_096;
/// Наибольший шаг снимков без экрана, мс (секунда): реже — проявление серии растянулось бы на минуты.
pub const MAX_STEP_INTERVAL_WITHOUT_DISPLAY_MS: u32 = 1_000;

/// Наибольший шаг выборки проверки света вспышки, ячеек: больше — на кадре остаётся пара десятков точек.
pub const MAX_FLASH_LIT_SAMPLE_STRIDE_CELLS: u32 = 256;
/// Наибольшая длина разбега шумодава снимка по кольцу, кадров.
pub const MAX_STILL_DENOISE_RUNUP_FRAMES: u32 = 12;

/// Настройки шумодава снимка (`still.denoise`, сессия 10 / 10c `denoise`, DN8, DN120).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StillDenoiseConfig {
    /// Сколько предшествующих кадров кольца прогнать до выбранного кадра для одиночного фото (`StillSingle`, DN107/DN118).
    pub runup_frames: u32,
    /// Сколько предшествующих кадров прогнать при быстрой серии (`StillBurst`, DN120). По умолчанию `0`.
    pub burst_runup_frames: u32,
    /// Интервал между нажатиями затвора (мс), при котором следующий снимок считается частью быстрой серии `StillBurst`.
    pub burst_window_ms: u32,
    /// На сколько мс уводить видоискатель в bypass (`dp_split`) при активной быстрой серии `StillBurst`.
    pub burst_viewfinder_bypass_ms: u32,
    /// Сколько ждать одного шага GPU шумодава (разбег или финальный кадр), мс.
    pub denoise_step_timeout_ms: u32,
}

impl Default for StillDenoiseConfig {
    fn default() -> Self {
        Self {
            runup_frames: 4,
            burst_runup_frames: 0,
            burst_window_ms: 350,
            burst_viewfinder_bypass_ms: 1_500,
            denoise_step_timeout_ms: 5_000,
        }
    }
}

impl StillDenoiseConfig {
    /// Проверяет границы настроек шумодава снимка.
    pub fn validate(&self) -> Result<(), StillConfigError> {
        if self.runup_frames > MAX_STILL_DENOISE_RUNUP_FRAMES {
            return Err(StillConfigError::OutOfRange {
                field: "denoise.runup_frames",
                value: self.runup_frames,
                min: 0,
                max: MAX_STILL_DENOISE_RUNUP_FRAMES,
            });
        }
        if self.burst_runup_frames > MAX_STILL_DENOISE_RUNUP_FRAMES {
            return Err(StillConfigError::OutOfRange {
                field: "denoise.burst_runup_frames",
                value: self.burst_runup_frames,
                min: 0,
                max: MAX_STILL_DENOISE_RUNUP_FRAMES,
            });
        }
        if self.burst_window_ms > MAX_STILL_WAIT_MS {
            return Err(StillConfigError::OutOfRange {
                field: "denoise.burst_window_ms",
                value: self.burst_window_ms,
                min: 0,
                max: MAX_STILL_WAIT_MS,
            });
        }
        if self.burst_viewfinder_bypass_ms > MAX_STILL_WAIT_MS {
            return Err(StillConfigError::OutOfRange {
                field: "denoise.burst_viewfinder_bypass_ms",
                value: self.burst_viewfinder_bypass_ms,
                min: 0,
                max: MAX_STILL_WAIT_MS,
            });
        }
        if self.denoise_step_timeout_ms == 0 || self.denoise_step_timeout_ms > MAX_STILL_WAIT_MS {
            return Err(StillConfigError::OutOfRange {
                field: "denoise.denoise_step_timeout_ms",
                value: self.denoise_step_timeout_ms,
                min: 1,
                max: MAX_STILL_WAIT_MS,
            });
        }
        Ok(())
    }
}

/// Секция `still` конфига потока рендера.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StillDevelopConfig {
    /// Сколько снимков рендер ведёт одновременно (от нажатия до итога). Решение 140: 10. Сверх очереди рендер
    /// отвечает отказом (`NotSecured`), уже принятое не теряется.
    pub queue_capacity: u32,
    /// Сколько ждать записей показа драйвера, чтобы доказать, какой кадр был на экране в момент нажатия.
    /// Записи приходят на 1–3 кадра позже показа (60 Гц: до ~50 мс); не дождались — кадр по оценке с пометкой
    /// `PresentationTimingUnknown`. `[estimate]`: 80.
    pub presentation_wait_ms: u32,
    /// Сколько ждать от записи цель кодера после `Secured` (решение 140: снимок ждёт сохранения). Истекло —
    /// `Failed(TargetTimedOut)`, снимок отпущен. Запись отдаёт цель не сразу, а когда освободится место под кодер
    /// (`photo.service.max_open_encoders`), поэтому последний из `queue_capacity` ждущих снимков ждёт цель, пока
    /// проявятся и завершатся все впереди: ≈ (10 − 1) × 2 с = 18 с (2 с на снимок впереди: проявление ≈ 0,5 с на телефоне, до 1–2 с, плюс `finish`). `[estimate]`:
    /// 20 000 (18 с и запас); короче срока записи на проявление (`photo.service.develop_timeout_ms` 30 000):
    /// иначе запись сорвала бы снимок раньше, чем рендер перестал бы ждать цель.
    pub target_timeout_ms: u32,
    /// Сколько ждать копию RAW (один короткий compute-проход по 24 МиБ, на ПК и телефоне — единицы мс). Истекло —
    /// GPU снимков объявлен потерянным (fence завис), снимок получает `NotSecured(CaptureFailed)`, лизинг кадра
    /// камере НЕ возвращается (GPU мог ещё читать; учтённая утечка, решение 43). `[estimate]`: 2 000 (запас на
    /// порядки против нормы и против DVFS, но зависший fence не держит камеру дольше пары секунд).
    pub capture_timeout_ms: u32,
    /// Сколько ждать проявление целиком (от первой полосы до готовой картинки): полосы идут по `slices_per_frame`
    /// между кадрами видоискателя, т. е. длительность ≈ число полос × период кадра + GPU. Истекло — GPU потерян,
    /// снимок получает `Failed(Gpu)`. `[estimate]`: 30 000 (до замера на телефоне, 14c; заведомо больше любой
    /// здоровой проявки, но конечно).
    pub develop_timeout_ms: u32,
    /// Сколько полос проявления может быть в полёте у GPU одновременно. Слоты одноразовой очереди резервируются
    /// под это число + копию RAW + показ в кодер: проявление не может занять слот, нужный захвату второго затвора.
    /// `[estimate]`: 4 (при одной полосе на кадр и fence-е за 1–2 кадра в полёте обычно 1–2).
    pub max_slices_in_flight: u32,
    /// Сколько целей кодера, чей показ нельзя отследить fence-ом (устройство без `VK_EXT_swapchain_maintenance1`),
    /// держать до остановки GPU снимков. Сверх числа самая старая остаётся в учтённой утечке. `[estimate]`: 2.
    pub retired_present_capacity: u32,
    /// Сколько ждать завершения показа в поверхность кодера (GPU-копия и present). Истекло — `Failed(Gpu)`.
    /// `[estimate]`: 5 000.
    pub encoder_present_timeout_ms: u32,
    /// Как часто поток рендера будит себя и двигает снимки, пока показа нет (surface отпущена или пауза), а снимки
    /// ждут итога (решение 150). На каждом шаге — те же `slices_per_frame` полос, что на показанном кадре, поэтому
    /// темп проявления без экрана тот же, что с ним. Снимков нет — поток спит на ящике без срока. `[estimate]`: 16
    /// (≈ период кадра при 60 Гц, решение 36).
    pub step_interval_without_display_ms: u32,
    /// Сколько полос проявления отправлять на один показанный кадр видоискателя (решение 137: нарезка GPU).
    /// 1 — самое бережное к видоискателю; больше — снимок готов быстрее, но кадр видоискателя может опоздать.
    pub slices_per_frame: u32,
    /// Сколько последних записей «параметры кадра» помнить (белая точка и подтяжка `k` показанных кадров).
    /// Покрывает кольцо снимков (12 кадров) с запасом. `[estimate]`: 48.
    pub frame_params_capacity: u32,
    /// Сколько последних показов помнить (что было на экране под каждым `present_id`). Как минимум на время
    /// ожидания записей показа при 120 Гц с запасом. `[estimate]`: 256.
    pub present_log_capacity: u32,
    /// Сколько ждать, пока кадр разового запроса со вспышкой дойдёт до кольца (14d), считая от `Begin`. Должен
    /// ПРЕВОСХОДИТЬ худший срок движка камеры от нажатия до кадра (предвспышка со всеми продлениями на перемеры + пауза + результат:
    /// `FlashConfig::worst_case_sequence_ms()`, по умолчанию 1 500 мс): иначе рендер сдастся раньше, чем камера успеет. Истекло —
    /// `NotSecured(FlashFrameNeverArrived)`. `[estimate]`: 1 800 (худший срок камеры 1 500 мс плюс запас).
    pub flash_frame_wait_ms: u32,
    /// Проверка «кадр со вспышкой действительно освещён» (HAL может сообщить `FIRED` на тёмном кадре): кадр
    /// принят, если измеренная доля света вспышки не меньше этой доли от ПРЕДСКАЗАННОЙ движком камеры
    /// (`FlashFramePlan::flash_share`). Диапазон (0, 1]. `[estimate]`: 0,5.
    pub flash_lit_min_fraction_of_predicted: f32,
    /// Если предсказанная доля вспышки меньше этой (далёкая сцена: вспышка почти не добавит света), отличить
    /// «освещён» от «не освещён» по пикселям нельзя — кадр принимается, а решение считается отдельным счётчиком.
    /// Диапазон (0, 1]. `[estimate]`: 0,2.
    pub flash_lit_check_min_predicted_share: f32,
    /// Шаг выборки проверки освещённости, в ячейках 2×2 по обеим осям: проверка читает RAW на потоке рендера,
    /// поэтому берёт редкую решётку, а не весь кадр. `[estimate]`: 8 (≈ 50 тыс. ячеек на кадре 4080×3060).
    pub flash_lit_sample_stride_cells: u32,
    /// Проявление: высота полосы, рабочая группа (`isp_vulkan::photo`).
    pub photo: PhotoConfig,
    /// Разбег и сроки шумодава снимка (сессия 10 `denoise`).
    pub denoise: StillDenoiseConfig,
}

impl Default for StillDevelopConfig {
    fn default() -> Self {
        Self {
            queue_capacity: 10,
            presentation_wait_ms: 80,
            target_timeout_ms: 20_000,
            capture_timeout_ms: 2_000,
            develop_timeout_ms: 30_000,
            max_slices_in_flight: 4,
            retired_present_capacity: 2,
            encoder_present_timeout_ms: 5_000,
            step_interval_without_display_ms: 16,
            slices_per_frame: 1,
            frame_params_capacity: 48,
            present_log_capacity: 256,
            flash_frame_wait_ms: 1_800,
            flash_lit_min_fraction_of_predicted: 0.5,
            flash_lit_check_min_predicted_share: 0.2,
            flash_lit_sample_stride_cells: 8,
            photo: PhotoConfig::default(),
            denoise: StillDenoiseConfig::default(),
        }
    }
}

/// Что не так с секцией `still`.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum StillConfigError {
    /// Целое поле вне допустимого диапазона.
    #[error("still.{field} должен лежать в {min}..={max}, а не {value}")]
    OutOfRange {
        /// Имя поля.
        field: &'static str,
        /// Значение.
        value: u32,
        /// Наименьшее допустимое.
        min: u32,
        /// Наибольшее допустимое.
        max: u32,
    },
    /// Доля вне (0, 1] или не число.
    #[error("still.{field} должен быть числом в (0, 1], а не {value}")]
    FractionOutOfRange {
        /// Имя поля.
        field: &'static str,
        /// Значение.
        value: f32,
    },
    /// Настройки проявления отвергнуты.
    #[error("still.photo: {0}")]
    Photo(String),
}

impl StillDevelopConfig {
    /// Шаг снимков без экрана как длительность (поток рендера ждёт ящик не дольше этого).
    pub fn step_interval_without_display(&self) -> std::time::Duration {
        std::time::Duration::from_millis(u64::from(self.step_interval_without_display_ms))
    }

    /// Проверяет секцию до создания объектов GPU.
    pub fn validate(&self) -> Result<(), StillConfigError> {
        let ranges: [(&'static str, u32, u32, u32); 13] = [
            ("queue_capacity", self.queue_capacity, 1, MAX_STILL_QUEUE_CAPACITY),
            ("presentation_wait_ms", self.presentation_wait_ms, 1, MAX_STILL_WAIT_MS),
            ("target_timeout_ms", self.target_timeout_ms, 1, MAX_STILL_WAIT_MS),
            (
                "encoder_present_timeout_ms",
                self.encoder_present_timeout_ms,
                1,
                MAX_STILL_WAIT_MS,
            ),
            ("capture_timeout_ms", self.capture_timeout_ms, 1, MAX_STILL_WAIT_MS),
            ("develop_timeout_ms", self.develop_timeout_ms, 1, MAX_STILL_WAIT_MS),
            (
                "max_slices_in_flight",
                self.max_slices_in_flight,
                1,
                MAX_SLICES_PER_FRAME,
            ),
            (
                "retired_present_capacity",
                self.retired_present_capacity,
                1,
                MAX_STILL_QUEUE_CAPACITY,
            ),
            ("slices_per_frame", self.slices_per_frame, 1, MAX_SLICES_PER_FRAME),
            (
                "step_interval_without_display_ms",
                self.step_interval_without_display_ms,
                1,
                MAX_STEP_INTERVAL_WITHOUT_DISPLAY_MS,
            ),
            ("flash_frame_wait_ms", self.flash_frame_wait_ms, 1, MAX_STILL_WAIT_MS),
            (
                "flash_lit_sample_stride_cells",
                self.flash_lit_sample_stride_cells,
                1,
                MAX_FLASH_LIT_SAMPLE_STRIDE_CELLS,
            ),
            (
                "frame_params_capacity",
                self.frame_params_capacity,
                1,
                MAX_STILL_LOG_CAPACITY,
            ),
        ];
        for (field, value, min, max) in ranges {
            if value < min || value > max {
                return Err(StillConfigError::OutOfRange { field, value, min, max });
            }
        }
        for (field, value) in [
            (
                "flash_lit_min_fraction_of_predicted",
                self.flash_lit_min_fraction_of_predicted,
            ),
            (
                "flash_lit_check_min_predicted_share",
                self.flash_lit_check_min_predicted_share,
            ),
        ] {
            // `!(a && b)` — нечисло тоже отвергается.
            if !(value > 0.0 && value <= 1.0) {
                return Err(StillConfigError::FractionOutOfRange { field, value });
            }
        }
        if self.present_log_capacity == 0 || self.present_log_capacity > MAX_STILL_LOG_CAPACITY {
            return Err(StillConfigError::OutOfRange {
                field: "present_log_capacity",
                value: self.present_log_capacity,
                min: 1,
                max: MAX_STILL_LOG_CAPACITY,
            });
        }
        self.denoise.validate()?;
        self.photo
            .validate()
            .map_err(|error: PhotoError| StillConfigError::Photo(error.to_string()))
    }
}

#[cfg(test)]
#[path = "still_tests.rs"]
mod tests;
