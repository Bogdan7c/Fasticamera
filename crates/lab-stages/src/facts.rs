//! Факты кадра для стадии ([`StageFrameFacts`]) и что стадия рассказывает о кадре после записи
//! ([`StageFrameOutcome`], [`StageCountMap`]).
//!
//! # Кто что считает
//! Владелец цепочки (стенд `tools/isp-lab`, позже — продукт) собирает факты кадра ДО записи и подаёт их всем
//! включённым стадиям ([`crate::StageChain::prepare_frame`]). Что считать, говорят описания стадий
//! ([`crate::StageInput`]) и их спрос на движение ([`MotionDemand`]): движение камеры считается только для стадий,
//! объявивших [`crate::StageInput::CameraMotion`] и попросивших его своей ручкой совмещения.
//!
//! # «Нет данных» различимо
//! Модель шума и движение приходят с исходом как есть (`NoiseModelOutcome`, `MotionAnswer`). Если владелец не смог
//! даже спросить источник (таблица шума не загрузилась, у серии нет профиля движения, у кадра нет ISO), это
//! отдельный исход со словами причины ([`StageNoise::SourceUnavailable`], [`MotionReply::Unavailable`]) — стадия не
//! выдумывает порог и не считает камеру неподвижной.

use std::time::Duration;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_motion::{MotionAnswer, StreamKey};
use gpu_vulkan::device_buffer::DeviceBuffer;
use noise_model::NoiseModelOutcome;

pub use denoise_model::{PlaneOrigin, RestartReason};

/// Выдержка и ISO кадра из паспорта (`None` — в результате кадра этого поля нет).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassportExposure {
    /// Выдержка (`SENSOR_EXPOSURE_TIME`).
    pub exposure_time: Option<Duration>,
    /// Чувствительность (`SENSOR_SENSITIVITY`).
    pub iso: Option<u32>,
}

/// Модель шума кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StageNoise<'a> {
    /// Источник модели спрошен; исход как есть (готова или различимая причина, почему нет).
    Resolved(NoiseModelOutcome),
    /// Источник спросить нельзя (таблица не загрузилась, у кадра нет ISO); слова причины для окна.
    SourceUnavailable(&'a str),
}

/// Какое движение камеры нужно стадии в этом кадре (по её ручке совмещения).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MotionDemand {
    /// Движение не нужно (стадия без памяти или допущение «штатив»).
    None,
    /// Модуль движения только по гироскопу.
    Gyro,
    /// Модуль движения: гироскоп, уточнённый по картинке.
    GyroAndImage,
}

/// Какие ответы о движении нужны цепочке в этом кадре (объединение спроса включённых стадий).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MotionDemands {
    /// Нужен ответ только по гироскопу.
    pub gyro: bool,
    /// Нужен ответ «гироскоп + картинка».
    pub gyro_and_image: bool,
}

impl MotionDemands {
    /// Добавить спрос одной стадии.
    pub fn include(&mut self, demand: MotionDemand) {
        match demand {
            MotionDemand::None => {}
            MotionDemand::Gyro => self.gyro = true,
            MotionDemand::GyroAndImage => self.gyro_and_image = true,
        }
    }

    /// Нужен ли хоть один ответ.
    pub fn any(self) -> bool {
        self.gyro || self.gyro_and_image
    }
}

/// Ответ о движении камеры между прошлым обработанным кадром и этим.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MotionReply<'a> {
    /// Этот ответ в кадре не считали (его никто не просил).
    NotRequested,
    /// Модуль движения ответил (в том числе «нет ответа» с его причиной).
    Answered(&'a MotionAnswer),
    /// Модуль спросить нельзя (нет профиля движения, нет прошлого кадра, неполный паспорт); слова причины.
    Unavailable(&'a str),
}

/// Ответы о движении на этот кадр.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageMotion<'a> {
    /// Только по гироскопу.
    pub gyro: MotionReply<'a>,
    /// Гироскоп, уточнённый по картинке.
    pub gyro_and_image: MotionReply<'a>,
}

impl StageMotion<'_> {
    /// Ничего не считали.
    pub const NOT_REQUESTED: StageMotion<'static> = StageMotion {
        gyro: MotionReply::NotRequested,
        gyro_and_image: MotionReply::NotRequested,
    };

    /// Ответ под спрос стадии (`MotionDemand::None` — [`MotionReply::NotRequested`]).
    pub fn for_demand(&self, demand: MotionDemand) -> MotionReply<'_> {
        match demand {
            MotionDemand::None => MotionReply::NotRequested,
            MotionDemand::Gyro => self.gyro,
            MotionDemand::GyroAndImage => self.gyro_and_image,
        }
    }
}

/// Факты кадра для стадий (см. модуль). Живут до записи кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageFrameFacts<'a> {
    /// Поток кадра: камера и эпоха (её же поколение — `MosaicStageFrame::stream`).
    pub stream: &'a StreamKey,
    /// Номер кадра камеры (тот же, что `MosaicStageFrame::sequence`).
    pub sequence: FrameSequence,
    /// Выдержка и ISO из паспорта.
    pub exposure: PassportExposure,
    /// Модель шума кадра.
    pub noise: StageNoise<'a>,
    /// Движение камеры (только запрошенные ответы).
    pub motion: StageMotion<'a>,
    /// Угол плоскости шва в буфере камеры (начало полезной области): ответы модуля движения — в пикселях буфера.
    pub plane_origin: PlaneOrigin,
}

/// Что стадия сделала с последним записанным кадром (для окна и отчётов стенда).
#[derive(Debug, Clone, PartialEq)]
pub enum StageFrameOutcome {
    /// Стадия о кадрах не рассказывает (учебные стадии).
    NotReported,
    /// Кадров ещё не было.
    NoFrameYet,
    /// Кадр сложен с памятью; `skipped_frames` — сколько кадров пропущено между памятью и кадром (DN29).
    Folded {
        /// Кадров камеры между памятью и этим кадром.
        skipped_frames: u64,
    },
    /// Память начата заново с этого кадра (выход = вход).
    Restarted(StageRestart),
    /// Кадр не записан стадией; причина словами.
    Refused {
        /// Почему.
        reason: String,
    },
    /// Запись не удалась после решения: следующий кадр начнёт память заново.
    Failed,
}

/// Почему память начата заново.
#[derive(Debug, Clone, PartialEq)]
pub enum StageRestart {
    /// Решение учёта памяти слоя с его причиной как есть (первый кадр, сброс, нет модели шума, движение не известно…).
    Memory(RestartReason),
    /// Стенд не смог подать факт кадра (см. [`StageNoise::SourceUnavailable`], [`MotionReply::Unavailable`]); слова
    /// причины. У учёта памяти такой причины нет: стадия начинает память заново явным сбросом.
    FactsGap(String),
}

/// Карта «сколько кадров сложилось» последнего записанного кадра (её читает вид стенда и, позже, пространственный
/// слой).
///
/// Раскладка — `denoise_vulkan::layout`: `f16` на отсчёт плоскости, парами в 32-битных словах (младшая половина —
/// чётный по строке отсчёт), по строкам ширины `extent.width`. Значение `n ≥ 1` — эффективное число сложенных
/// кадров, ЗНАК — метка насыщения (`−n`), `0` — памяти нет.
#[derive(Debug, Clone, Copy)]
pub struct StageCountMap<'a> {
    /// Буфер карты (только для чтения следующими compute-проходами того же командного буфера после барьера).
    pub counts: &'a DeviceBuffer,
    /// Размер плоскости.
    pub extent: vk::Extent2D,
    /// Предел накопления стадии в кадрах (верх шкалы вида).
    pub limit_frames: f32,
}
