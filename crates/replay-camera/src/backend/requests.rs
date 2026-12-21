//! Сверка просьбы приложения с тем, что сцена содержит: исполнимое снимает пометку, неисполнимое — называет.
//!
//! Чистые функции. Запросы нашей автоэкспозиции не пометка: сцена играет записанную, а замер рендера это и так
//! учитывает; помечается только то, что просит человек.

use camera_contract::capture_result::CaptureResultMeta;
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::flash::FlashControl;
use camera_contract::frame_passport::StreamPassport;
use camera_contract::stream::ResolvedStream;
use camera_core::request_controls::{ExposurePlan, FocusPlan, RequestControls};

/// Насколько записанная дистанция фокуса может отличаться от просимой и всё ещё считаться той же, диоптрии: шаг
/// привода объектива телефона крупнее.
const SAME_FOCUS_DIOPTERS: f32 = 0.05;

/// Итог сверки одного свойства.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Check {
    /// Имя свойства: оно же ключ пометки.
    pub(super) field: &'static str,
    /// `None` — исполнено.
    pub(super) unmet: Option<String>,
}

impl Check {
    fn new(field: &'static str, unmet: Option<String>) -> Self {
        Self { field, unmet }
    }

    /// Ключ пометки.
    pub(super) fn notice_key(&self) -> String {
        format!("request.{}", self.field)
    }
}

/// Режим потока против записанного.
pub(super) fn stream_checks(requested: &ResolvedStream, recorded: &StreamPassport) -> Vec<Check> {
    let wanted_fps = requested.frame_rate.frames_per_second();
    let recorded_fps = recorded.frame_rate.frames_per_second();
    vec![
        Check::new(
            "frame_rate",
            (wanted_fps != recorded_fps)
                .then(|| format!("не исполнено: просили {wanted_fps} к/с, в сцене {recorded_fps}")),
        ),
        Check::new(
            "format",
            (requested.raw_format != recorded.raw_format).then(|| {
                format!(
                    "не исполнено: просили {}, в сцене {}",
                    requested.raw_format.name(),
                    recorded.raw_format.name()
                )
            }),
        ),
        Check::new(
            "size",
            (requested.buffer_size != recorded.buffer_size).then(|| {
                format!(
                    "не исполнено: просили {}×{}, в сцене {}×{}",
                    requested.buffer_size.width,
                    requested.buffer_size.height,
                    recorded.buffer_size.width,
                    recorded.buffer_size.height
                )
            }),
        ),
        Check::new(
            "readout",
            (requested.readout != recorded.readout).then(|| {
                format!(
                    "не исполнено: просили вырезку {:?}, в сцене {:?}",
                    requested.readout, recorded.readout
                )
            }),
        ),
    ]
}

/// Управляющая часть запроса против ближайшего записанного кадра.
pub(super) fn control_checks(controls: &RequestControls, recorded: Option<&CaptureResultMeta>) -> Vec<Check> {
    vec![
        focus_check(&controls.focus, recorded),
        Check::new(
            "torch",
            (controls.flash == FlashControl::Torch).then(|| "не исполнено: фонарик — сцена снята как снята".to_owned()),
        ),
        exposure_check(controls, recorded),
    ]
}

fn focus_check(focus: &FocusPlan, recorded: Option<&CaptureResultMeta>) -> Check {
    let unmet = match focus {
        FocusPlan::FixedLens | FocusPlan::Continuous { region: None } => None,
        FocusPlan::Continuous { region: Some(_) } | FocusPlan::SingleShot { .. } => {
            Some("не исполнено: фокус в другую точку — в сцене он как снят".to_owned())
        }
        FocusPlan::Manual { distance } => {
            let recorded = recorded.and_then(|result| result.three_a.focus_distance_diopters);
            let same = recorded.is_some_and(|recorded| (recorded - distance.diopters()).abs() <= SAME_FOCUS_DIOPTERS);
            (!same).then(|| match recorded {
                Some(recorded) => format!(
                    "не исполнено: ручной фокус {:.2} дптр, в сцене {recorded:.2}",
                    distance.diopters()
                ),
                None => format!(
                    "не исполнено: ручной фокус {:.2} дптр, в сцене дистанция не записана",
                    distance.diopters()
                ),
            })
        }
    };
    Check::new("focus", unmet)
}

/// Ручная экспозиция человека — это план сенсора с явной меткой; запросы нашей автоэкспозиции считаются от цели.
fn exposure_check(controls: &RequestControls, recorded: Option<&CaptureResultMeta>) -> Check {
    let unmet = match (controls.exposure, controls.exposure_stamp) {
        (ExposurePlan::Sensor { exposure_time, iso }, ExposureStamp::Explicit) => {
            let recorded = recorded
                .and_then(|result| Some((result.exposure_time?, result.sensitivity_iso?)))
                .map_or_else(
                    || "в сцене она не записана".to_owned(),
                    |(time, iso)| format!("в сцене {:.2} мс ISO {iso}", time.as_secs_f64() * 1_000.0),
                );
            Some(format!(
                "не исполнено: ручная экспозиция {:.2} мс ISO {}, {recorded}",
                exposure_time.duration().as_secs_f64() * 1_000.0,
                iso.value()
            ))
        }
        (ExposurePlan::Sensor { .. }, ExposureStamp::FromTarget { .. }) | (ExposurePlan::VendorAuto { .. }, _) => None,
    };
    Check::new("exposure", unmet)
}
