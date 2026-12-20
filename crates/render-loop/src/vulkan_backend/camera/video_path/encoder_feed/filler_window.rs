//! Окно заполнителя перехода у кормления кодера (sim-04d, пункт 9): когда оно открывается и по каким часам живёт.
//!
//! Окно открывает уход потока камеры, закрывает первый записанный живой кадр новой камеры. Пауза записи пересекается с
//! переходом двумя способами, и оба решаются здесь:
//! * **пауза нажата после ухода потока** — окно уже открыто; время паузы не считается молчанием камеры
//!   ([`EncoderFeed::recording_clock_ns`]);
//! * **поток ушёл, когда пауза уже шла** — файл стоит, и открывать окно рано; уход запоминается, а окно открывается, когда
//!   паузу снимут ([`EncoderFeed::open_filler_after_pause`]). На телефоне эти два порядка различает миллисекунда, поэтому
//!   результат в файле обязан быть одинаковым.

use super::EncoderFeed;

impl EncoderFeed {
    /// Часы записи: часы рендера за вычетом всех снятых пауз. По ним заполнитель меряет, сколько камера молчит. Пауза —
    /// выбор человека, а не молчание камеры: по часам рендера долгая пауза посреди переворота выглядела зависшей
    /// камерой, заполнитель замолкал, и после снятия паузы в файле оставался стоп-кадр.
    pub(super) fn recording_clock_ns(&self, now_mono_ns: i64) -> i64 {
        now_mono_ns.saturating_sub(self.latest_offset().as_nanos())
    }

    /// Поток камеры ушёл во время записи (переворот `back ↔ front`, холодный объектив): начинается окно заполнителя; на
    /// паузе — только запоминается, что его надо открыть.
    pub(in crate::vulkan_backend::camera) fn note_stream_inactive(&mut self, now_mono_ns: i64) {
        // Следующего кадра этой камеры не будет: слот дубля занимает заполнитель переворота.
        self.duplicates.abandon_pending();
        if self.anchor.is_none() || self.stop_reached {
            return;
        }
        if self.is_paused() {
            self.stream_left_during_pause = true;
        } else {
            self.filler.begin(self.recording_clock_ns(now_mono_ns));
        }
    }

    /// Открывает окно, если поток ушёл во время паузы, а паузу уже сняли. Зовётся на каждом пробуждении до заполнителя и
    /// шагов; во всех остальных случаях ничего не делает.
    pub(in crate::vulkan_backend::camera) fn open_filler_after_pause(&mut self, now_mono_ns: i64) {
        if self.stream_left_during_pause && !self.is_paused() {
            self.stream_left_during_pause = false;
            self.filler.begin(self.recording_clock_ns(now_mono_ns));
        }
    }

    /// Окно заполнителя открыто, а метка первого кадра новой камеры ещё не известна.
    pub(in crate::vulkan_backend::camera) fn filler_awaits_first_live_frame(&self) -> bool {
        self.filler.is_open() && !self.filler.has_live_bound()
    }
}
