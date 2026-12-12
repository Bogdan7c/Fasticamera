//! Нагрузка на GPU для тестов «медленного экрана»: настоящая работа GPU, которая держит очередь занятой.
//!
//! Вынесено из `vulkan_screen_present_deferral.rs` без изменения поведения: нагрузка нужна и тестам журнала «чёрного
//! ящика» (`vulkan_flight_journal.rs`), поэтому живёт в общих помощниках.

use std::time::{Duration, Instant};

use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::one_shot_queue::{OneShotSubmitter, SubmittedWork, WorkStatus};

/// «Занятый GPU»: настоящая работа GPU заданной длительности (заливка большого буфера много раз), отправленная в ту
/// же очередь без ожидания. Более поздние сабмиты (шаги видео, кадры экрана) встают в очередь за ней, как за
/// тяжёлым кадром на нагруженном телефоне. Ворота на ожидании семафора здесь не годятся: драйвер откладывает
/// такие сабмиты на уровне CPU, и экспорт release-fence шага блокировал бы поток, чего с реальной нагрузкой нет.
pub struct GpuBurner {
    submitter: OneShotSubmitter,
    buffer: DeviceBuffer,
    fill_duration: Duration,
    /// Последняя отправленная работа: по ней стенд узнаёт, идёт ли нагрузка до сих пор.
    last_work: Option<SubmittedWork>,
}

const BURNER_BUFFER_BYTES: u64 = 256 * 1024 * 1024;

impl GpuBurner {
    /// Создаёт нагрузку и замеряет, сколько GPU занимает одна заливка (калибровка под конкретный GPU).
    pub fn new(context: &gpu_vulkan::context::GpuContext) -> Self {
        let mut burner = Self {
            submitter: OneShotSubmitter::new(context, 2).expect("очередь"),
            buffer: DeviceBuffer::new(context, BURNER_BUFFER_BYTES).expect("буфер"),
            fill_duration: Duration::from_millis(1),
            last_work: None,
        };
        const CALIBRATION_FILLS: u32 = 16;
        let started = Instant::now();
        burner.submit_fills(CALIBRATION_FILLS);
        burner.finish();
        burner.fill_duration = (started.elapsed() / CALIBRATION_FILLS).max(Duration::from_micros(100));
        burner
    }

    fn submit_fills(&mut self, fills: u32) {
        let buffer = &self.buffer;
        let work = self
            .submitter
            .submit::<gpu_vulkan::error::GpuError>(Vec::new(), |command_buffer| {
                for _ in 0..fills {
                    buffer.record_clear_for_compute(command_buffer, BURNER_BUFFER_BYTES)?;
                }
                Ok(())
            })
            .expect("отправка нагрузки");
        self.last_work = Some(work);
    }

    /// Идёт ли нагрузка прямо сейчас (неблокирующий опрос fence). Нагрузка одна на очередь и не возобновляется: если
    /// ответ «идёт», то она шла на всём отрезке времени ДО этого опроса. На этом держатся все утверждения «пока GPU
    /// занят»: стенд проверяет не «прошло столько-то миллисекунд», а наблюдаемый факт, что нагрузка не кончилась.
    pub fn is_still_running(&mut self) -> bool {
        self.last_work
            .as_ref()
            .is_some_and(|work| matches!(self.submitter.poll(work), WorkStatus::Pending))
    }

    /// Ставит в очередь GPU работу примерно на `duration` и сразу возвращается.
    pub fn hold_gpu_for(&mut self, duration: Duration) {
        let fills = u32::try_from((duration.as_nanos() / self.fill_duration.as_nanos()).max(1)).expect("число");
        self.submit_fills(fills);
    }

    /// Ждёт конца нагрузки.
    pub fn finish(&mut self) {
        self.submitter
            .drain(Duration::from_secs(30))
            .expect("нагрузка закончилась");
    }
}
