//! Медленная запись сэмпла в файл: «флешка, на которой одна запись зависла».
//!
//! Писатель оборачивает настоящий файл и тормозит ОДНУ запись видеосэмпла на заданное время. Он подставляется в
//! НАСТОЯЩИЙ путь записи продукта (`MovActiveEncoder::start_with_writer` -> `SeekableFdWriter` -> `QuickTimeMovMuxer`),
//! поэтому длительность записи в журнал (`muxer_write.write_ns`) меряет продуктовый код, а не тест.
//!
//! Какую запись считать сэмплом. Буфер `SeekableFdWriter` стенда меньше любого сэмпла, и каждый сэмпл доходит до
//! писателя одним вызовом `write`; заголовки файла (`ftyp`, `mdat`) короче [`MIN_SAMPLE_WRITE_BYTES`] и не считаются.
//! Финальный `moov` пишется после всех сэмплов и счёт не искажает.
//! Верность счёта проверяет сам тест: размер задержанной записи ([`StallProbe::stalled_write_bytes`]) обязан совпасть
//! с `size_bytes` пакета журнала с тем же номером.

use std::io::{self, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::Duration;

/// Запись короче этого — заголовок файла (`ftyp` 20 байт, `mdat` 16), а не сэмпл: самый короткий сэмпл клипа стенда
/// (P-кадр статичной картинки) около 40 байт. Не сошёлся счёт — тест это увидит по размеру задержанной записи.
pub const MIN_SAMPLE_WRITE_BYTES: usize = 32;

/// Ёмкость буфера `SeekableFdWriter` стенда с медленной записью: меньше любого сэмпла, иначе сэмплы копились бы в
/// буфере и доходили до писателя пачкой, а не каждый своим вызовом.
pub const SLOW_WRITER_BUFFER_BYTES: usize = 16;

/// Какую запись и насколько затормозить.
#[derive(Debug, Clone, Copy)]
pub struct SampleStall {
    /// Номер видеосэмпла файла с нуля (первый записанный кадр — 0).
    pub sample_index: usize,
    /// На сколько запись зависает.
    pub duration: Duration,
}

/// Где запись сейчас (читается тестом из другого потока).
const PHASE_WAITING_FOR_SAMPLE: u8 = 0;
const PHASE_STALLING: u8 = 1;
const PHASE_FINISHED: u8 = 2;

#[derive(Debug, Default)]
struct StallState {
    phase: AtomicU8,
    stalled_write_bytes: AtomicUsize,
}

/// Ручка наблюдения за остановкой записи: тест видит, началась ли она и закончилась ли, не трогая писатель.
#[derive(Debug, Clone, Default)]
pub struct StallProbe(Arc<StallState>);

impl StallProbe {
    /// Запись сейчас зависла.
    pub fn is_stalling(&self) -> bool {
        self.0.phase.load(Ordering::SeqCst) == PHASE_STALLING
    }

    /// Зависание уже началось (идёт или кончилось).
    pub fn has_begun(&self) -> bool {
        self.0.phase.load(Ordering::SeqCst) != PHASE_WAITING_FOR_SAMPLE
    }

    /// Зависание кончилось: запись пошла дальше.
    pub fn has_finished(&self) -> bool {
        self.0.phase.load(Ordering::SeqCst) == PHASE_FINISHED
    }

    /// Размер записи, которую затормозили; `None` — зависание ещё не началось.
    pub fn stalled_write_bytes(&self) -> Option<usize> {
        self.has_begun()
            .then(|| self.0.stalled_write_bytes.load(Ordering::SeqCst))
    }
}

/// Писатель поверх `inner`, тормозящий одну запись сэмпла. `stall = None` — прозрачный проход (контрольный прогон).
pub struct SlowSampleWriter<W> {
    inner: W,
    stall: Option<SampleStall>,
    sample_writes_seen: usize,
    probe: StallProbe,
}

impl<W> SlowSampleWriter<W> {
    /// Писатель над `inner`; ручка наблюдения общая с тестом.
    pub fn new(inner: W, stall: Option<SampleStall>, probe: StallProbe) -> Self {
        Self {
            inner,
            stall,
            sample_writes_seen: 0,
            probe,
        }
    }

    /// Запись сэмпла номер `sample_writes_seen`: тормозит её, если это та самая.
    fn note_sample_write(&mut self, write_bytes: usize) {
        let sample_index = self.sample_writes_seen;
        self.sample_writes_seen += 1;
        let Some(stall) = self.stall.filter(|stall| stall.sample_index == sample_index) else {
            return;
        };
        self.probe.0.stalled_write_bytes.store(write_bytes, Ordering::SeqCst);
        self.probe.0.phase.store(PHASE_STALLING, Ordering::SeqCst);
        std::thread::sleep(stall.duration);
        self.probe.0.phase.store(PHASE_FINISHED, Ordering::SeqCst);
    }
}

impl<W: Write> Write for SlowSampleWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() >= MIN_SAMPLE_WRITE_BYTES {
            self.note_sample_write(buf.len());
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for SlowSampleWriter<W> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}
