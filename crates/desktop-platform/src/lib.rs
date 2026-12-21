//! `desktop-platform` — платформенная часть настольной сборки (ПК), пара к `android-shell`
//! (план flight-recorder, сессия `sim-07`, решения FR113–FR116, E152–E158).
//!
//! Crate НЕ знает оконных библиотек, GPU и камеры: окно, цикл событий и настоящие часы ему
//! даёт инструмент `tools/desktop` (E155). Здесь живут только чистые части, которые можно
//! проверить без окна и без видеокарты:
//!
//! * [`run_journal`] — журнал прогона: каждое обращение к заглушке пишется строкой JSON;
//! * [`stubs`] — честные заглушки служб Android под трейтами `shell-contract`;
//! * [`storage`] — папки настольной сборки и папка прогона;
//! * [`screen_profile`] — профиль экрана телефона (файл `device-profiles/…/screen.json`);
//! * [`window_fit`] — вписывание окна в монитор, шаги масштаба, перевод курсора в пиксели экрана телефона;
//! * [`input`] — мышь как палец и клавиши как кнопки телефона;
//! * [`text_input`] — ввод текста через окно инструмента вместо системной клавиатуры;
//! * [`vsync`] — такт экрана ПК: сигнал композитора и запасной метроном;
//! * [`clock`] — порт монотонных часов;
//! * [`event_link`] — отзываемая связь с очередью событий: остановка приложения закрывает её разом;
//! * [`agent`] — команды агента: снимок экрана и нажатия строками (транспорт — у инструмента);
//! * [`app`] — настольная сборка целиком: части платформы для `assemble_app`, запуск, управление (пакет C).
//!
//! На Android crate пустой: в APK он не входит, но стадия `clippy-android --workspace` его собирает.
#![cfg(not(target_os = "android"))]

pub mod agent;
pub mod app;
pub mod clock;
pub mod event_link;
pub mod input;
pub mod run_journal;
pub mod screen_profile;
pub mod still;
pub mod storage;
pub mod stubs;
pub mod text_input;
pub mod vsync;
pub mod window_fit;

#[cfg(test)]
pub(crate) mod test_support;
