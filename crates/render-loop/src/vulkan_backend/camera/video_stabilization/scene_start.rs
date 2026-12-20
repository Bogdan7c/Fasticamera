//! Стабилизатор на границе RAW-сцены (E80, E99): сброс долгой памяти дрейфа и хозяин сырых отсчётов гироскопа.

use frame_journal::record::StabConfigReason;

use crate::vulkan_backend::camera::look_ahead::ReleasableLease;

use super::StabilizerCore;
use super::journal_tape::GyroSamplesJournaling;

impl<L: ReleasableLease> StabilizerCore<L> {
    /// Начало сцены: долгая память дрейфа стабилизатора начинается заново, кадры очереди `look-ahead` остаются и выходят
    /// без изменений (см. `VideoStabilizer::reset_drift_memory`). Вызывается перед подачей первого кадра сцены.
    ///
    /// Настройки повторяются в журнал (как на старте видеозаписи): журнал сцены начинается с её старта, а создание
    /// стабилизатора было раньше, и без этой записи повтор стабилизатора по сцене не знал бы его настроек.
    pub(in crate::vulkan_backend::camera) fn reset_drift_memory(&mut self) {
        self.stabilizer.reset_drift_memory();
        self.tape
            .note_config(StabConfigReason::SceneStart, self.stabilizer.config());
    }

    /// Кто хранит сырые отсчёты гироскопа: журнал или файлы RAW-сцены (E80). Идемпотентно: сессия ставит значение
    /// перед каждым кадром, поэтому пересозданный стабилизатор подхватывает состояние сцены без особых случаев.
    pub(in crate::vulkan_backend::camera) fn set_gyro_samples_journaling(&mut self, journaling: GyroSamplesJournaling) {
        self.tape.set_gyro_samples_journaling(journaling);
    }
}
