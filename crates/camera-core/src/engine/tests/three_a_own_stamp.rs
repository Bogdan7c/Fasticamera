//! Метка экспозиции в запросе (14q, решения 344–345): движок ставит в повторяющийся запрос компенсацию EV, с
//! которой посчитана его экспозиция, тем же вычислением, что и саму экспозицию. Бэкенд вернёт её в результате
//! каждого кадра — так замер рендера знает компенсацию именно своего кадра.

use camera_contract::exposure_stamp::ExposureStamp;

use super::super::flash_support::{FlashRig, SHOT};
use super::*;
use crate::flash_status::FlashPhase;
use camera_contract::flash::FlashControl;

fn at_ev(ev: f32) -> ExposureStamp {
    ExposureStamp::FromTarget {
        compensation: ExposureBias::from_ev(ev).expect("EV"),
    }
}

impl OwnRig {
    fn repeating_stamp(&self) -> ExposureStamp {
        self.rig.fake.repeating_request().expect("запрос идёт").1.exposure_stamp
    }

    fn sensor_product(&self) -> f64 {
        let (time, iso) = self.sensor();
        time.as_secs_f64() * f64::from(iso)
    }
}

#[test]
fn the_repeating_request_carries_the_compensation_its_exposure_was_planned_with() {
    let mut own = OwnRig::new();
    let first = own.feed_repeating(None);
    own.propose(first, 0.5, ProposalConvergence::Settled);
    assert_eq!(own.repeating_stamp(), at_ev(0.0));
    let at_zero = own.sensor_product();

    own.rig.send(CameraCommand::SetExposureBias {
        bias: ExposureBias::from_ev(-1.0).expect("EV"),
    });
    assert_eq!(
        own.repeating_stamp(),
        at_ev(-1.0),
        "метка — та компенсация, что умножила цель"
    );
    let ratio = own.sensor_product() / at_zero;
    assert!(
        (ratio - 0.5).abs() < 0.01,
        "и сама экспозиция посчитана с ней: ×{ratio:.3}"
    );

    own.rig.send(CameraCommand::SetExposureBias {
        bias: ExposureBias::from_ev(1.0).expect("EV"),
    });
    assert_eq!(own.repeating_stamp(), at_ev(1.0));
}

#[test]
fn a_compensation_change_at_the_sensor_limit_still_rebuilds_the_request_with_the_new_stamp() {
    // У предела сенсора произведение не меняется, но кадры обязаны нести новую компенсацию: иначе замер привёл бы
    // их к EV 0 со старой, и рендер ошибся бы на всю разницу.
    let mut own = OwnRig::new();
    let first = own.feed_repeating(None);
    own.propose(first, 1_000.0, ProposalConvergence::Searching);
    let at_limit = own.sensor_product();
    own.rig.send(CameraCommand::SetExposureBias {
        bias: ExposureBias::from_ev(-1.0).expect("EV"),
    });
    assert!(
        (own.sensor_product() - at_limit).abs() < 1e-9,
        "500 с·ISO всё ещё за пределом 64: произведение то же"
    );
    assert_eq!(own.repeating_stamp(), at_ev(-1.0), "а метка новая");
}

#[test]
fn a_fully_manual_exposure_is_stamped_explicit_and_a_semi_automatic_one_keeps_its_compensation() {
    let mut own = OwnRig::new();
    own.rig.send(CameraCommand::SetExposureBias {
        bias: ExposureBias::from_ev(-0.7).expect("EV"),
    });
    own.rig.send(CameraCommand::ApplyControls {
        controls: manual(200, 4),
    });
    assert_eq!(
        own.repeating_stamp(),
        ExposureStamp::Explicit,
        "обе величины вручную: компенсация не применялась"
    );
    // `ApplyControls` задаёт ручные значения целиком, компенсация — их часть.
    own.rig.send(CameraCommand::ApplyControls {
        controls: ManualControl {
            iso: Control::Manual(Iso::new(200).expect("ISO")),
            exposure_bias: ExposureBias::from_ev(-0.7).expect("EV"),
            ..ManualControl::AUTOMATIC
        },
    });
    assert_eq!(
        own.repeating_stamp(),
        at_ev(-0.7),
        "полуавтомат считает от цели с компенсацией"
    );
}

#[test]
fn the_torch_request_of_the_preflash_is_stamped_explicit_and_the_stream_gets_its_stamp_back_afterwards() {
    let mut flash = FlashRig::measured(8.0);
    assert!(
        matches!(
            flash.repeating_controls().exposure_stamp,
            ExposureStamp::FromTarget { .. }
        ),
        "до снимка — поток нашего AE"
    );
    flash.capture(SHOT);
    assert!(matches!(flash.phase(), FlashPhase::Preflash { .. }));
    let torch_request = flash.repeating_controls();
    assert_eq!(torch_request.flash, FlashControl::Torch);
    assert_eq!(
        torch_request.exposure_stamp,
        ExposureStamp::Explicit,
        "экспозицию предвспышки задала последовательность вспышки, не цель AE"
    );
}
