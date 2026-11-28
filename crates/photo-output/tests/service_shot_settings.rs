//! Настройки, которые снимок несёт с собой (сессия 16): качество кодеров и каталог в галерее берутся из ФАКТОВ
//! кадра (то есть из плана на момент нажатия), а не из конфига службы. Проверяется через настоящий рабочий поток:
//! что попало в кодер и в запрос черновика.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

mod service_support;

use service_support::{Rig, facts_for, readback_for};
use still_contract::develop::DevelopEvent;
use still_contract::media_path::MediaRelativePath;
use still_contract::phase::StillPhase;
use still_contract::plan::{PrimaryFormat, RawOutput, StillId};
use still_contract::quality::{EncoderQuality, StillQuality};

fn quality(heif: u8, jpeg: u8) -> StillQuality {
    StillQuality {
        heif: EncoderQuality::try_from(heif).unwrap(),
        jpeg: EncoderQuality::try_from(jpeg).unwrap(),
    }
}

#[test]
fn two_heif_shots_in_flight_each_open_their_encoder_with_their_own_quality() {
    let rig = Rig::start();
    rig.admit(1);
    rig.admit(2);
    let mut first = facts_for(1, PrimaryFormat::Heif, RawOutput::Skip);
    first.outputs.quality = quality(70, 11);
    let mut second = facts_for(2, PrimaryFormat::Heif, RawOutput::Skip);
    second.outputs.quality = quality(40, 12);
    rig.secure_facts(first, None);
    rig.secure_facts(second, None);

    // Заканчиваются в обратном порядке: качество принадлежит снимку, а не очереди.
    rig.send(DevelopEvent::PrimaryRendered { id: StillId(2) });
    rig.send(DevelopEvent::PrimaryRendered { id: StillId(1) });
    assert!(matches!(rig.wait_final(2), StillPhase::Saved { .. }));
    assert!(matches!(rig.wait_final(1), StillPhase::Saved { .. }));

    let heif_qualities: Vec<u8> = rig.heif.opens().iter().map(|(settings, _)| settings.quality).collect();
    assert_eq!(heif_qualities, vec![70, 40]);
    assert!(rig.jpeg.calls().is_empty(), "JPEG качество HEIF-снимка не затрагивает");
}

#[test]
fn two_jpeg_shots_in_flight_each_compress_with_their_own_quality() {
    let rig = Rig::start();
    rig.admit(3);
    rig.admit(4);
    let mut first = facts_for(3, PrimaryFormat::Jpeg, RawOutput::Skip);
    first.outputs.quality = quality(99, 60);
    let mut second = facts_for(4, PrimaryFormat::Jpeg, RawOutput::Skip);
    second.outputs.quality = quality(98, 30);
    rig.secure_facts(first, None);
    rig.secure_facts(second, None);

    rig.send(DevelopEvent::PrimaryReadback {
        id: StillId(4),
        image: readback_for(0x44),
    });
    rig.send(DevelopEvent::PrimaryReadback {
        id: StillId(3),
        image: readback_for(0x33),
    });
    assert!(matches!(rig.wait_final(4), StillPhase::Saved { .. }));
    assert!(matches!(rig.wait_final(3), StillPhase::Saved { .. }));

    // Узнаём снимок по его пикселям: порядок вызовов сжатия значения не имеет.
    let calls = rig.jpeg.calls();
    let quality_of = |fill: u8| calls.iter().find(|call| call.rgba[0] == fill).map(|call| call.quality);
    assert_eq!(quality_of(0x33), Some(60));
    assert_eq!(quality_of(0x44), Some(30));
    assert!(rig.heif.opens().is_empty());
}

#[test]
fn media_folder_of_the_plan_reaches_the_pending_requests_of_primary_and_dng() {
    let rig = Rig::start();
    rig.admit(5);
    let mut facts = facts_for(5, PrimaryFormat::Jpeg, RawOutput::Dng);
    facts.media_folder = MediaRelativePath::new("Pictures/Fasticamera").unwrap();
    rig.secure_facts(facts, Some(service_support::raw_for()));
    rig.send(DevelopEvent::PrimaryReadback {
        id: StillId(5),
        image: readback_for(0x10),
    });
    assert!(matches!(rig.wait_final(5), StillPhase::Saved { .. }));

    let drafts = rig.store.log.drafts();
    assert_eq!(drafts.len(), 2, "основной файл и DNG");
    assert!(
        drafts
            .iter()
            .all(|draft| draft.request.relative_path == "Pictures/Fasticamera"),
        "{drafts:?}"
    );
}

#[test]
fn default_plan_values_keep_todays_behaviour_95_and_dcim_camera() {
    let rig = Rig::start();
    rig.admit(6);
    rig.secure(6, PrimaryFormat::Heif, RawOutput::Skip);
    rig.send(DevelopEvent::PrimaryRendered { id: StillId(6) });
    assert!(matches!(rig.wait_final(6), StillPhase::Saved { .. }));
    assert_eq!(rig.heif.opens()[0].0.quality, 95);
    assert_eq!(rig.store.log.drafts()[0].request.relative_path, "DCIM/Camera");
}
