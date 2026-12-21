//! Обязательная часть платформы отказала: сборка называет причину ошибкой (не паникой), и ничего больше не стартует.
//!
//! Тест без GPU: отказ случается раньше, чем сборка доходит до рендера. Клип для рекордера здесь заглушка, потому
//! что рекордер до записи не дотягивается.
//!
//! Второй случай «невалидный `thermal_policy` → `AssemblyError::ThermalPolicy` до оболочки» на ПК недостижим через
//! конфиг: `RuntimeConfig::from_json` сам проверяет пороги `ThermalPolicy::new` и отвергает их раньше, чем конфиг
//! дойдёт до сборки, а построить `RuntimeConfig` в обход разбора из внешнего теста нельзя. Поэтому здесь его нет.

use std::sync::Arc;

use fasticamera::app_assembly::AssemblyError;
use video_contract::PcmBitDepth;

use super::app::{AppSpec, launch_pc_app};
use super::calls::names;
use super::config::ConfigSpec;
use super::hevc::{HevcClip, HevcFrame};

/// Причина отказа, которую задаёт «оболочка»; сборка обязана донести её до вызывающего дословно.
const REFUSAL_REASON: &str = "оболочка ПК-теста отказала: нет окна приложения";

/// Клип-заглушка: рекордер его не читает, потому что запись не начинается.
fn unused_clip() -> Arc<HevcClip> {
    Arc::new(HevcClip {
        parameter_sets: vec![0],
        frames: vec![HevcFrame {
            annex_b: vec![0],
            is_key_frame: true,
        }],
    })
}

#[test]
fn shell_that_refuses_to_install_gives_named_error_and_nothing_else_starts() {
    let launched = launch_pc_app(
        "refused-shell",
        AppSpec {
            config: ConfigSpec::new("pc-refused"),
            shell_refusal: Some(REFUSAL_REASON.to_owned()),
            clip: unused_clip(),
            wav_bit_depth: PcmBitDepth::Bits24,
        },
    );
    // `AssembledApp` не `Debug`, поэтому `match`, а не `expect_err`.
    let failed = match launched {
        Ok(_app) => panic!("сборка собралась, хотя оболочка отказала"),
        Err(failed) => failed,
    };

    // Отказ назван ошибкой нужного вида, причина донесена дословно.
    assert!(
        matches!(failed.error, AssemblyError::ShellInstall(_)),
        "ожидали ShellInstall, получили {:?}",
        failed.error
    );
    assert_eq!(failed.error.to_string(), REFUSAL_REASON);

    // Оболочку звали ровно один раз, и после её отказа сборка не тронула ни показ, ни камеру.
    assert_eq!(
        failed.handles.calls.all(),
        vec![names::SHELL_INSTALL],
        "после отказа оболочки платформу больше никто не зовёт"
    );
    assert_eq!(
        failed.handles.operator.streams_begun(),
        0,
        "поток кадров камеры не открывался"
    );
    assert_eq!(failed.handles.operator.frames_offered(), 0);
    assert_eq!(failed.handles.display.opens_requested(), 0, "GPU-рендер не поднимался");

    // Ничего не записано: ни видеофайлов, ни журналов записи.
    let video_entries = std::fs::read_dir(&failed.video_directory)
        .expect("каталог видео читается")
        .count();
    assert_eq!(video_entries, 0, "рекордер не создавал файлов");
    assert!(
        failed.handles.output.try_result().is_none(),
        "сценарии не запускались, итогов нет"
    );
}
