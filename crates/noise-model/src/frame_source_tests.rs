use std::sync::Arc;

use camera_contract::frame_passport::{NoiseModelCoefficients, NoiseProfile};

use super::{FrameNoiseFacts, NoModelReason, NoiseModelOutcome, NoiseModelSource};
use crate::source::{NoiseModelProvenance, ProfilePlausibility};
use crate::table::TableFit;
use crate::table::tests::{camera, sample_table};
use crate::units::{NormalizedSignal, QuadPosition};

/// Профиль телефона с теми же числами, что у точки таблицы ISO 400 камеры 2.
fn phone_profile_equal_to_the_table_point() -> NoiseProfile {
    let table = sample_table();
    let crate::TableLookup::Found { model, .. } = table.noise_at(&camera("2"), 400) else {
        panic!("точка есть");
    };
    NoiseProfile(QuadPosition::all().map(|position| {
        let channel = model.channel(position);
        NoiseModelCoefficients {
            scale: channel.shot,
            offset: channel.read,
        }
    }))
}

#[test]
fn consumer_gets_the_same_model_from_phone_and_table_and_only_provenance_differs() {
    let profile = phone_profile_equal_to_the_table_point();
    let id = camera("2");
    let facts = FrameNoiseFacts {
        camera: &id,
        iso: 400,
        phone_profile: Some(&profile),
    };
    let from_phone = NoiseModelSource::PhoneProfile(ProfilePlausibility::default()).resolve(&facts);
    let from_table = NoiseModelSource::DeviceTable(Arc::new(sample_table())).resolve(&facts);
    let (
        NoiseModelOutcome::Ready {
            model: phone_model,
            provenance: phone_provenance,
        },
        NoiseModelOutcome::Ready {
            model: table_model,
            provenance: table_provenance,
        },
    ) = (from_phone, from_table)
    else {
        panic!("оба источника должны дать модель");
    };
    assert_eq!(phone_model, table_model);
    // Потребитель спрашивает дисперсию одинаково у обеих.
    let signal = NormalizedSignal::new(0.3).unwrap();
    let position = QuadPosition::of_sample(1, 0);
    assert_eq!(
        phone_model.raw_variance(position, signal),
        table_model.raw_variance(position, signal)
    );
    assert_eq!(phone_provenance, NoiseModelProvenance::PhoneProfile);
    assert_eq!(
        table_provenance,
        NoiseModelProvenance::DeviceTable {
            fit: TableFit::ExactPoint { iso: 400 }
        }
    );
}

#[test]
fn table_source_ignores_the_phone_profile_and_reports_its_own_failures() {
    let table = NoiseModelSource::DeviceTable(Arc::new(sample_table()));
    let unknown = camera("7");
    assert_eq!(
        table.resolve(&FrameNoiseFacts {
            camera: &unknown,
            iso: 100,
            phone_profile: None
        }),
        NoiseModelOutcome::Unavailable(NoModelReason::CameraNotInTable)
    );
    let known = camera("2");
    assert_eq!(
        table.resolve(&FrameNoiseFacts {
            camera: &known,
            iso: 6400,
            phone_profile: None
        }),
        NoiseModelOutcome::Unavailable(NoModelReason::IsoOutsideTable { min: 100, max: 1600 })
    );
    // Без профиля телефона таблица всё равно отвечает.
    assert!(matches!(
        table.resolve(&FrameNoiseFacts {
            camera: &known,
            iso: 250,
            phone_profile: None
        }),
        NoiseModelOutcome::Ready {
            provenance: NoiseModelProvenance::DeviceTable {
                fit: TableFit::Interpolated { .. }
            },
            ..
        }
    ));
}

#[test]
fn phone_source_keeps_absent_and_rejected_distinct() {
    let phone = NoiseModelSource::PhoneProfile(ProfilePlausibility::default());
    let id = camera("2");
    assert_eq!(
        phone.resolve(&FrameNoiseFacts {
            camera: &id,
            iso: 100,
            phone_profile: None
        }),
        NoiseModelOutcome::Unavailable(NoModelReason::ProfileAbsent)
    );
    let mut bad = phone_profile_equal_to_the_table_point();
    bad.0[1].scale = 0.0;
    assert!(matches!(
        phone.resolve(&FrameNoiseFacts {
            camera: &id,
            iso: 100,
            phone_profile: Some(&bad)
        }),
        NoiseModelOutcome::Unavailable(NoModelReason::ProfileRejected(_))
    ));
}
