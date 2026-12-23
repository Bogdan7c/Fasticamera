//! Тесты потока кадров. Все идут через публичный API (`RawFrameStream` и его ручки) с
//! поддельным производителем, который записывает, что и с какими fence-ами ему вернули.

mod camera_losses;
mod concurrency;
mod cpu_read;
mod distribution;
mod epochs;
mod every_frame;
mod full_result;
mod jitter_buffer;
mod jitter_buffer_property;
mod journal;
mod journal_discards;
mod journal_layers;
mod lock_timing;
mod lossless_intake;
mod pairing;
#[cfg(not(target_os = "android"))]
mod phone_overflow;
mod pool_and_flow;
mod reader_pool;
mod release;
mod ring_pick;
mod standby;
mod standby_jitter;
mod support;
#[cfg(not(target_os = "android"))]
mod turns;
mod video_pool_demand;
mod viewfinder_room;
