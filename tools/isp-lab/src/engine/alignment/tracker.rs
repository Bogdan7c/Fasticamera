//! Следящий за совмещением: владеет памятью «прошлый кадр» и отвечает на «как этот кадр лёг на прошлый».
//!
//! # Что владеет памятью
//! Одна пирамида яркости — прошлого показанного кадра — и последний ответ. Модуль движения без состояния; вся память
//! вида здесь, по образцу правил памяти сторон (`Sides::prepare_for_frame`).
//!
//! # Правило памяти
//! Ответ ключуется номером кадра.
//! * Тот же кадр (пересборка на паузе: ручка, раскладка, приборы) — ответ берётся из памяти, ничего не считается.
//! * Следующий за прошлым (кадры идут подряд) — прошлая пирамида продолжается.
//! * Любой другой (перемотка, шаг назад, петля, открытие кадра с паузы) — память сбрасывается; дальше правило
//!   [`AfterSeek`]: по умолчанию прошлый кадр читается с диска заново (как стадии с памятью «разгоняются» на кадрах
//!   перед показанным), строгое правило — «прошлого нет», пока кадры не пойдут подряд.
//! * Кадр не разобрался (нет времени, мал для пирамиды) — память пуста: он не станет «прошлым» для следующего.
//!
//! # Чего здесь нет
//! Математики движения (она в `camera-motion`) и GPU (картинку по плоскостям рисует `gpu::alignment_view`).

use std::sync::Arc;
use std::time::Duration;

use camera_contract::frame_passport::RawFramePassport;
use camera_motion::image_align::LumaPyramid;
use camera_motion::{FrameStamp, ImageCheck, ImagePair, MotionAnswer};
use raw_series::reader::RecordedRegion;
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::GyroSample;

use super::planes::{AlignmentPlanes, PlanesInput};
use super::setup::SeriesMotion;
use super::side_reader::SideReader;
use crate::engine::alignment_api::{
    AfterSeek, AlignmentNumbers, AlignmentOutcome, AlignmentReport, AlignmentUnavailable, NoPreviousReason, PixelShift,
    PreviousFrame, PreviousFrameOrigin, TileCounts,
};
use crate::engine::api::GapNote;

/// Запас показаний гироскопа вокруг интервала кадров сверх поправки часов: сглаживание датчика выходит за края
/// экспозиции, а модулю нужны показания по обе стороны каждого момента. Поправка часов камеры (профиль)
/// прибавляется к запасу отдельно (см. [`read_gyro`]): моменты кадра в шкале гироскопа сдвинуты на неё.
const GYRO_MARGIN: Duration = Duration::from_millis(20);

/// Показанный кадр, как он нужен совмещению.
pub struct CurrentFrame<'a> {
    /// Номер среди записанных.
    pub index: u64,
    /// Паспорт кадра (время экспозиции).
    pub passport: &'a RawFramePassport,
    /// Байты области кадра (RAW10).
    pub region: &'a RecordedRegion,
    /// Пропуск записи перед кадром.
    pub gap_before: Option<GapNote>,
}

/// Итог для одного кадра: отчёт для окна и плоскости для картинки (нет — картинка серая).
#[derive(Debug, Clone)]
pub struct AlignmentResult {
    /// Номер результата: растёт с каждым новым расчётом (по нему GPU решает, пора ли загружать плоскости заново).
    pub generation: u64,
    /// Можно ли повторять этот ответ для того же кадра. Временный сбой (прошлый кадр не прочитался, гироскоп не
    /// прочитался) не кэшируется: следующий запрос на паузе попробует снова.
    pub reusable: bool,
    /// Отчёт для окна.
    pub report: AlignmentReport,
    /// Плоскости картинки; `None` — совмещения нет, картинка серая.
    pub planes: Option<Arc<AlignmentPlanes>>,
}

/// Прошлый кадр в памяти.
struct KeptFrame {
    index: u64,
    stamp: FrameStamp,
    pyramid: LumaPyramid,
}

/// Следящий за совмещением (см. модуль).
pub struct AlignmentTracker {
    motion: Result<SeriesMotion, AlignmentUnavailable>,
    side_reader: SideReader,
    after_seek: AfterSeek,
    previous: Option<KeptFrame>,
    latest: Option<AlignmentResult>,
    generations_issued: u64,
}

/// Прошлый кадр, выбранный для текущего.
struct ChosenPrevious {
    frame: KeptFrame,
    origin: PreviousFrameOrigin,
}

/// Чем кончился выбор прошлого кадра.
enum PreviousChoice {
    Chosen(ChosenPrevious),
    NoPrevious(NoPreviousReason),
    Failed(AlignmentUnavailable),
}

impl AlignmentTracker {
    /// Следящий за серией. `motion` — геометрия камеры серии или причина, почему её нет.
    pub fn new(
        motion: Result<SeriesMotion, AlignmentUnavailable>,
        side_reader: SideReader,
        after_seek: AfterSeek,
    ) -> Self {
        Self {
            motion,
            side_reader,
            after_seek,
            previous: None,
            latest: None,
            generations_issued: 0,
        }
    }

    /// Номер кадра, чья пирамида лежит в памяти как прошлая (для тестов правила памяти).
    #[cfg(test)]
    pub fn remembered_frame(&self) -> Option<u64> {
        self.previous.as_ref().map(|kept| kept.index)
    }

    /// Последний результат (для снимка окна).
    pub fn latest(&self) -> Option<&AlignmentResult> {
        self.latest.as_ref()
    }

    /// Совмещение показанного кадра с прошлым (см. правило памяти в модуле).
    pub fn analyze(&mut self, frame: &CurrentFrame<'_>) -> AlignmentResult {
        if let Some(latest) = &self.latest
            && latest.reusable
            && latest.report.frame_index == frame.index
        {
            return latest.clone();
        }
        let (report, planes) = self.compute(frame);
        self.generations_issued += 1;
        let reusable = !matches!(
            report.outcome,
            AlignmentOutcome::Unavailable(AlignmentUnavailable::PreviousFrameUnreadable(_))
        ) && report.gyro_problem.is_none();
        let result = AlignmentResult {
            generation: self.generations_issued,
            reusable,
            report,
            planes: planes.map(Arc::new),
        };
        self.latest = Some(result.clone());
        result
    }

    /// Есть ли что освобождать: пирамида прошлого кадра, последний ответ с плоскостями или открытый второй
    /// читатель серии.
    pub fn holds_memory(&self) -> bool {
        self.previous.is_some() || self.latest.is_some() || self.side_reader.is_open()
    }

    /// Спрос на вид пропал: бросает память (как [`Self::forget`]) и закрывает второй читатель серии.
    pub fn release_memory(&mut self) {
        self.forget();
        self.side_reader.close();
    }

    /// Открыт ли второй читатель серии (для тестов освобождения памяти).
    #[cfg(test)]
    pub fn side_reader_is_open(&self) -> bool {
        self.side_reader.is_open()
    }

    /// Бросает память прошлого кадра и последний ответ (серия не менялась, но память стадий сброшена пользователем).
    pub fn forget(&mut self) {
        self.previous = None;
        self.latest = None;
    }

    fn compute(&mut self, frame: &CurrentFrame<'_>) -> (AlignmentReport, Option<AlignmentPlanes>) {
        let report_with = |previous: Option<PreviousFrame>, gyro_problem: Option<String>, outcome| AlignmentReport {
            frame_index: frame.index,
            previous,
            gap_before: frame.gap_before.clone(),
            gyro_problem,
            outcome,
        };
        let Self {
            motion,
            side_reader,
            after_seek,
            previous: memory,
            ..
        } = self;
        let motion = match motion {
            Ok(motion) => motion,
            Err(unavailable) => {
                *memory = None;
                return (
                    report_with(None, None, AlignmentOutcome::Unavailable(unavailable.clone())),
                    None,
                );
            }
        };
        let current = match prepare_frame(motion, frame.passport, frame.region) {
            Ok(prepared) => prepared,
            Err(unavailable) => {
                *memory = None;
                return (
                    report_with(None, None, AlignmentOutcome::Unavailable(unavailable)),
                    None,
                );
            }
        };
        let previous = match choose_previous(frame, memory.take(), side_reader, motion, *after_seek) {
            PreviousChoice::Chosen(chosen) => chosen,
            PreviousChoice::NoPrevious(reason) => {
                *memory = Some(current.into_kept(frame.index));
                return (report_with(None, None, AlignmentOutcome::NoPreviousFrame(reason)), None);
            }
            PreviousChoice::Failed(unavailable) => {
                *memory = Some(current.into_kept(frame.index));
                return (
                    report_with(None, None, AlignmentOutcome::Unavailable(unavailable)),
                    None,
                );
            }
        };
        let previous_frame = PreviousFrame {
            index: previous.frame.index,
            origin: previous.origin,
        };
        let (samples, gyro_problem) = read_gyro(side_reader, motion, &previous.frame.stamp, &current.stamp);
        let measured = measure(motion, &previous.frame, &current, &samples);
        *memory = Some(current.into_kept(frame.index));
        let (outcome, planes) = match measured {
            Ok(measured) => (measured.outcome, measured.planes),
            Err(unavailable) => (AlignmentOutcome::Unavailable(unavailable), None),
        };
        (report_with(Some(previous_frame), gyro_problem, outcome), planes)
    }
}

/// Кадр, подготовленный к совмещению: время и пирамида яркости.
struct PreparedFrame {
    stamp: FrameStamp,
    pyramid: LumaPyramid,
}

impl PreparedFrame {
    fn into_kept(self, index: u64) -> KeptFrame {
        KeptFrame {
            index,
            stamp: self.stamp,
            pyramid: self.pyramid,
        }
    }
}

/// Время кадра из паспорта и пирамида яркости из его мозаики.
fn prepare_frame(
    motion: &SeriesMotion,
    passport: &RawFramePassport,
    region: &RecordedRegion,
) -> Result<PreparedFrame, AlignmentUnavailable> {
    let stamp = motion.stamp_of(passport)?;
    let pyramid = luma_pyramid(motion, passport, region)?;
    Ok(PreparedFrame { stamp, pyramid })
}

/// Пирамида яркости кадра для совмещения по картинке (её же строит подача фактов стадиям стенда,
/// `engine::stage_facts`): своей копии распаковки и проводки пирамиды у них нет.
pub(crate) fn luma_pyramid(
    motion: &SeriesMotion,
    passport: &RawFramePassport,
    region: &RecordedRegion,
) -> Result<LumaPyramid, AlignmentUnavailable> {
    // Распаковка RAW10 — общая для замеров на ПК (`noise_calibration::raw10`): своей копии формата у вида нет.
    let samples = noise_calibration::raw10::unpack_region(region)
        .map_err(|error| AlignmentUnavailable::MosaicUnreadable(error.to_string()))?;
    let view = motion
        .mosaic_view(&samples, region.rect, motion.frame_black_level(passport))
        .ok_or_else(|| {
            AlignmentUnavailable::MosaicUnreadable(format!(
                "полезная область кадра не лежит внутри области «{}»",
                region.name
            ))
        })?;
    LumaPyramid::from_mosaic(view, motion.image_config()).map_err(AlignmentUnavailable::Pyramid)
}

/// Выбирает прошлый кадр по правилу памяти (см. модуль).
fn choose_previous(
    frame: &CurrentFrame<'_>,
    remembered: Option<KeptFrame>,
    side_reader: &mut SideReader,
    motion: &SeriesMotion,
    after_seek: AfterSeek,
) -> PreviousChoice {
    let Some(previous_index) = frame.index.checked_sub(1) else {
        return PreviousChoice::NoPrevious(NoPreviousReason::FirstFrameOfSeries);
    };
    if let Some(kept) = remembered
        && kept.index == previous_index
    {
        return PreviousChoice::Chosen(ChosenPrevious {
            frame: kept,
            origin: PreviousFrameOrigin::KeptFromPlayback,
        });
    }
    match after_seek {
        AfterSeek::NoPrevious => PreviousChoice::NoPrevious(NoPreviousReason::AfterSeek),
        AfterSeek::ReadPreviousFromDisk => {
            match read_previous_from_disk(side_reader, motion, previous_index, &frame.region.name) {
                Ok(frame) => PreviousChoice::Chosen(ChosenPrevious {
                    frame,
                    origin: PreviousFrameOrigin::ReadFromDisk,
                }),
                Err(unavailable) => PreviousChoice::Failed(unavailable),
            }
        }
    }
}

fn read_previous_from_disk(
    side_reader: &mut SideReader,
    motion: &SeriesMotion,
    index: u64,
    region_name: &str,
) -> Result<KeptFrame, AlignmentUnavailable> {
    let recorded = side_reader
        .frame(index)
        .map_err(AlignmentUnavailable::PreviousFrameUnreadable)?;
    // Та же область, что у текущего кадра (по имени): в серии их может быть несколько, и «первая» — другая картинка.
    let region = recorded.region(region_name).ok_or_else(|| {
        AlignmentUnavailable::PreviousFrameUnreadable(format!("в кадре {index} нет области «{region_name}»"))
    })?;
    let prepared = prepare_frame(motion, &recorded.passport, region)?;
    Ok(prepared.into_kept(index))
}

/// Показания гироскопа вокруг интервала двух кадров. Ошибка чтения — пустой набор и текст причины: модуль сам
/// ответит «нет показаний», а окно покажет, почему.
pub(crate) fn read_gyro(
    side_reader: &mut SideReader,
    motion: &SeriesMotion,
    previous: &FrameStamp,
    current: &FrameStamp,
) -> (Vec<GyroSample>, Option<String>) {
    // Моменты кадра в шкале гироскопа сдвинуты на поправку часов в любую сторону: запас покрывает и её.
    let margin = duration_nanos(GYRO_MARGIN).saturating_add(motion.clock_offset().as_nanos().saturating_abs());
    let from = previous.timing.exposure_start().as_nanos().saturating_sub(margin);
    let current_end = current
        .timing
        .exposure_start()
        .as_nanos()
        .saturating_add(duration_nanos(current.timing.readout_skew()))
        .saturating_add(duration_nanos(current.timing.exposure()));
    let to = current_end.saturating_add(margin);
    match side_reader.gyro_between(
        BoottimeNanos::from_nanos(from),
        BoottimeNanos::from_nanos(to),
        motion.gyro_max_gap(),
    ) {
        Ok(slice) => (slice.samples, None),
        Err(problem) => (Vec::new(), Some(problem)),
    }
}

fn duration_nanos(duration: Duration) -> i64 {
    i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
}

/// Ответ модуля и плоскости картинки.
struct Measured {
    outcome: AlignmentOutcome,
    planes: Option<AlignmentPlanes>,
}

/// Спрашивает модуль движения и готовит плоскости и числа.
fn measure(
    motion: &SeriesMotion,
    previous: &KeptFrame,
    current: &PreparedFrame,
    samples: &[GyroSample],
) -> Result<Measured, AlignmentUnavailable> {
    let estimator = motion.estimator();
    let images = ImagePair {
        reference: &previous.pyramid,
        target: &current.pyramid,
    };
    let answer = estimator.between(&previous.stamp, &current.stamp, samples, Some(images));
    let MotionAnswer::Ready(found) = answer else {
        let MotionAnswer::Unavailable(reason) = answer else {
            return Err(AlignmentUnavailable::Planes("ответ модуля не разобран".to_owned()));
        };
        return Ok(Measured {
            outcome: AlignmentOutcome::NoMotion(reason),
            planes: None,
        });
    };
    let (Some(current_level), Some(previous_level)) = (current.pyramid.level(0), previous.pyramid.level(0)) else {
        return Err(AlignmentUnavailable::Planes("в пирамиде нет уровня 0".to_owned()));
    };
    let planes = AlignmentPlanes::build(PlanesInput {
        current: current_level,
        previous: previous_level,
        transform: &found.transform,
        white: motion.white(),
    })
    .map_err(|error| AlignmentUnavailable::Planes(error.to_string()))?;
    let axis = estimator.geometry().principal_point();
    let shift_at_axis = |transform: &camera_motion::TargetToReference| {
        let (dx, dy) = transform.displacement_at(axis);
        PixelShift { dx, dy }
    };
    // Гироскоп отдельно: ответ с картинкой уже не помнит, сколько дал гироскоп; разница — это работа стабилизации
    // линзы и уточнения по картинке.
    let gyro_center_shift = match estimator.between(&previous.stamp, &current.stamp, samples, None) {
        MotionAnswer::Ready(gyro_only) => Some(shift_at_axis(&gyro_only.transform)),
        MotionAnswer::Unavailable(_) => None,
    };
    // Доказательство картинки — только если она подтвердила ответ (отказ картинки виден по источнику «гироскоп»).
    let confirmed = match found.image {
        ImageCheck::Confirmed(evidence) => Some(evidence),
        ImageCheck::NotProvided | ImageCheck::Rejected(_) => None,
    };
    let numbers = AlignmentNumbers {
        provenance: found.provenance,
        expected_error_px: found.expected_error.pixels(),
        tiles: confirmed.map(|evidence| TileCounts {
            inliers: evidence.inlier_tiles,
            usable: evidence.usable_tiles,
            total: evidence.total_tiles,
        }),
        residual_px: confirmed.map(|evidence| evidence.residual.pixels()),
        image_rejected: match found.image {
            ImageCheck::Rejected(failure) => Some(failure),
            ImageCheck::NotProvided | ImageCheck::Confirmed(_) => None,
        },
        gyro_center_shift,
        final_center_shift: shift_at_axis(&found.transform),
        difference: planes.means,
    };
    Ok(Measured {
        outcome: AlignmentOutcome::Measured(Box::new(numbers)),
        planes: Some(planes),
    })
}
