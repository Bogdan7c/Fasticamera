//! Видеопуть D1 (пакет P1): взведённое превью видео и кодер, которого кормят кадры камеры.
//!
//! * [`state`] — владелец фаз «снят / взведён / запись» и всего, что с ними живёт.
//! * [`step_ring`] — кольцо шагов: каждый кадр камеры взведённого пути — свой сабмит без swapchain.
//! * [`encoder_feed`] — чистые правила меток кодера (старт/стоп по меткам сенсора, пауза, дубль фронтальной,
//!   монотонность, `Busy`).
//! * [`image_reservation`] — картинки кодера, полученные до шага: шаг не тратится на кадр, который кодер не примет.
//! * [`front_duplicate`] — отложенный дубль кадра фронтальной камеры (слот решается по метке следующего кадра).
//! * [`encoder_attach`] — подключение приёмника кодера на служебном потоке: поток рендера не стоит на swapchain 4K.
//! * [`encoder`] — подключённый кодер: acquire, компоновка копий, `queue_present`.
//! * [`deferred_present`] — очередь показов кодера, ждущих завершения своих шагов на GPU (показ не блокирует поток).
//! * [`step_budget`] — предел шагов за одно пробуждение потока (цикл шагов не держит поток дольше оборота кольца).
//! * [`switches`] — переключатели A/B видеопути (ожидание картинки кодера, момент показа, предел шагов).
//! * [`shown_frame_keeper`] — копия последнего показанного кадра: из неё идут заполнители, пока экран прячет кадры.
//! * [`scene`] — намерения стабилизатору на границе RAW-сцены (сброс долгой памяти, хозяин сырых отсчётов гироскопа).
//! * [`look_ahead_discard`] — кадры окна «взгляда вперёд», сброшенные без шага: кому причитались и как их называет журнал.
//! * [`transition_filler`] — размытый заполнитель паузы кадров при перевороте камеры в записи.
//!
//! Склейка с сессией показа — `session/video_path.rs` (команды) и `session/video_steps.rs` (шаги).

pub(in crate::vulkan_backend::camera) mod deferred_present;
pub(in crate::vulkan_backend::camera) mod encoder;
pub(in crate::vulkan_backend) mod encoder_attach;
pub(in crate::vulkan_backend::camera) mod encoder_feed;
pub(in crate::vulkan_backend::camera) mod front_duplicate;
pub(in crate::vulkan_backend::camera) mod image_reservation;
pub(in crate::vulkan_backend::camera) mod look_ahead_discard;
pub(in crate::vulkan_backend) mod memory;
pub(in crate::vulkan_backend::camera) mod pending_still;
pub(in crate::vulkan_backend::camera) mod preview_scale;
pub(in crate::vulkan_backend::camera) mod route;
pub(in crate::vulkan_backend::camera) mod sample_gap;
pub(in crate::vulkan_backend::camera) mod scene;
pub(in crate::vulkan_backend::camera) mod shown_frame_keeper;
pub(in crate::vulkan_backend::camera) mod state;
pub(in crate::vulkan_backend::camera) mod step_budget;
pub(in crate::vulkan_backend) mod step_ring;
pub(in crate::vulkan_backend) mod switches;
pub(in crate::vulkan_backend::camera) mod teardown;
pub(in crate::vulkan_backend::camera) mod transition_filler;
