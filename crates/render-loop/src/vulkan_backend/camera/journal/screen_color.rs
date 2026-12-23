//! Цвет экрана в журнале (`screen_color`, вход, sim-11): в каком пространстве считается картинка этого кадра.
//!
//! Запись основы идёт на первом обработанном кадре каждого файла журнала (повтор состояния, FR36: файл начинается с
//! предыстории и сам по себе должен называть действующее) и на кадре, где пространство сменилось. Это наблюдение:
//! память ничего не возвращает решениям конвейера.

use frame_journal::record::{BaseRecord, InputCause, ScreenColorRecord, ScreenColorSpace};
use frame_journal::{JournalFileEpoch, JournalSink};
use gpu_vulkan::swapchain::DisplayColorSpace;

use super::RenderJournal;
use crate::viewfinder::AwbFrameIdentity;

/// Что уже записано: для какого файла и какое пространство.
#[derive(Debug, Default)]
pub(super) struct ScreenColorMemory {
    written: Option<(JournalFileEpoch, ScreenColorSpace)>,
}

impl ScreenColorMemory {
    /// Нужна ли запись на этом кадре и с какой причиной; нужная сразу считается отданной. Выключенный журнал стирает
    /// память: после включения состояние называется заново.
    fn owed(&mut self, sink: &JournalSink, color: ScreenColorSpace) -> Option<InputCause> {
        if !sink.is_base_active() {
            self.written = None;
            return None;
        }
        let epoch = sink.file_epoch();
        let cause = match self.written {
            Some(written) if written == (epoch, color) => return None,
            Some((written_epoch, _)) if written_epoch == epoch => InputCause::Command,
            _ => InputCause::JournalFileStart,
        };
        self.written = Some((epoch, color));
        Some(cause)
    }
}

impl RenderJournal {
    /// Кадр `frame` считается для экрана в пространстве `color`.
    pub(in crate::vulkan_backend::camera) fn note_screen_color(
        &mut self,
        frame: AwbFrameIdentity,
        color: DisplayColorSpace,
    ) {
        let color = match color {
            DisplayColorSpace::Srgb => ScreenColorSpace::Srgb,
            DisplayColorSpace::DisplayP3 => ScreenColorSpace::DisplayP3,
        };
        if let Some(cause) = self.screen_color.owed(&self.sink, color) {
            self.sink.emit_base(|| {
                BaseRecord::ScreenColor(ScreenColorRecord {
                    seq: frame.sequence,
                    sensor_ns: frame.sensor_timestamp_nanos,
                    color_space: color,
                    cause,
                })
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use frame_journal::{JournalConfig, JournalDesired, LayerSet};

    use super::super::test_probe::JournalProbe;
    use super::*;

    #[test]
    fn the_color_is_named_once_per_file_again_on_change_and_not_while_the_journal_is_off() {
        let mut probe = JournalProbe::idle_with(
            "screen-color",
            JournalDesired::enabled(LayerSet::empty()),
            JournalConfig::default(),
        );
        let sink = probe.sink();
        let mut memory = ScreenColorMemory::default();
        let p3 = ScreenColorSpace::DisplayP3;

        assert_eq!(memory.owed(&sink, p3), Some(InputCause::JournalFileStart));
        assert_eq!(memory.owed(&sink, p3), None, "тот же файл, тот же цвет");
        assert_eq!(
            memory.owed(&sink, ScreenColorSpace::Srgb),
            Some(InputCause::Command),
            "смена"
        );
        probe.begin_recording();
        assert_eq!(
            memory.owed(&sink, ScreenColorSpace::Srgb),
            Some(InputCause::JournalFileStart),
            "новый файл называет действующее"
        );
        probe.finish_current_file();
        probe.begin_recording();
        assert_eq!(
            memory.owed(&sink, ScreenColorSpace::Srgb),
            Some(InputCause::JournalFileStart)
        );
        // Слои и включение замораживаются на время записи: выключить можно только после конца файла.
        probe.finish_current_file();
        probe.set_desired(JournalDesired::default());
        assert_eq!(memory.owed(&sink, p3), None);
        assert_eq!(memory.written, None, "выключенный журнал забывает");
    }
}
