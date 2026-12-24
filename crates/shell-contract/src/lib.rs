//! `shell-contract` — нейтральный словарь шва между Android и Rust (решение владельца, сессия 02).
//!
//! Шов Android ↔ Rust — главная граница приложения. Всё, что выше шва (`ui-core`,
//! `camera-screen`, `camera-core`, рендер), видит только типы и трейты отсюда, а не JNI и NDK.
//! Реализация для телефона — crate `android-shell`, для тестов — fake-реализации трейтов.
//!
//! Инвариант: crate не зависит ни от Android, ни от Vulkan, ни от других crate-ов workspace
//! (`scripts/crate-boundaries.toml`, правила `neutral-no-platform` и `contract-is-leaf`).
//!
//! Раскладка:
//! * [`clock`] — две шкалы времени Android как разные типы;
//! * [`time_source`] — порт часов: откуда приложение узнаёт «сейчас»;
//! * [`answer_schedule`] — темп «как на телефоне»: когда учесть ответ видеокарты (пошаговый прогон на ПК);
//! * [`white_schedule`] — тот же темп для обмена «вопрос о белой — ответ — указание»;
//! * [`event`] и [`event_queue`] — события оболочки и ограниченная очередь с учётом потерь;
//! * [`surface`] — surface экрана и квитанция её освобождения;
//! * [`hardware_key`] — аппаратные клавиши (громкость как затвор);
//! * [`system_gesture`] — зоны обязательных системных жестов по краям экрана;
//! * [`touch`], [`orientation`], [`permission`] — касания, физическая ориентация, разрешение камеры;
//! * [`thermal`] и [`thermal_policy`] — показания тепла и единственный владелец тепловых решений;
//! * [`haptics`], [`commands`] — намерения к платформе (вибрация, разрешение, частота кадров…);
//! * [`operator_prompt`] — подсказка владельцу на экране (сигнал «сделай руками» вместо вибрации);
//! * [`text_input`] — ввод короткого текста через системную клавиатуру (имя пресета, решение 197);
//! * [`motion`] — гироскоп (кольцо последних секунд) и акселерометр для ориентации;
//! * [`sensor_ring`] — кольцо отсчётов датчика с курсорами читателей и явным отчётом о потере (сцена RAW);
//! * [`raw_sensor`] — датчики сцены: акселерометр 400 Гц, необработанные гироскоп и акселерометр, датчики
//!   производителя, описание датчика из платформы, трейт `SceneSensorSource`;
//! * [`turns`] — как поток ждёт: по-настоящему или по очереди ходов пошагового водителя (ПК);
//! * [`vsync`] — тики vsync и линии кадра платформы (пейсинг рендера);
//! * [`diagnostics`] — счётчики шва для smoke-проверок;
//! * [`sync_fence`] — владение sync_fd: fence ожидания перед GPU и fence освобождения после GPU;
//! * [`hardware_buffer`] — заимствованный `AHardwareBuffer` кадра камеры для импорта в GPU без копии;
//! * [`power`] — показания батареи (ток, заряд, температура) для замера цены стадий ISP;
//! * [`still_media`] — сервисы снимка: хранилище фото, кодер HEIF с поверхностью, JPEG, звук затвора.

pub mod answer_schedule;
pub mod audio_capture;
pub mod clock;
pub mod commands;
pub mod diagnostics;
pub mod edge_insets;
pub mod event;
pub mod event_queue;
pub mod gravity;
pub mod haptics;
pub mod hardware_buffer;
pub mod hardware_key;
pub mod material_start;
pub mod motion;
pub mod operator_prompt;
pub mod orientation;
pub mod performance_hint;
pub mod permission;
pub mod power;
pub mod raw_sensor;
#[cfg(not(target_os = "android"))]
pub mod ready_frame;
pub mod saf_storage;
pub mod safe_area;
pub mod sensor_ring;
#[cfg(all(test, not(target_os = "android")))]
mod stepped_waits_tests;
pub mod still_media;
pub mod surface;
pub mod sync_fence;
pub mod system_gesture;
pub mod text_input;
pub mod thermal;
pub mod thermal_policy;
pub mod time_source;
pub mod touch;
pub mod turns;
pub mod video_probe;
pub mod video_recorder;
pub mod vsync;
pub mod white_schedule;
