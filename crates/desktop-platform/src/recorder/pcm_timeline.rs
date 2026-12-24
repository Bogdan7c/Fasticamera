//! Выравнивание PCM по видео до кодера AAC.
//!
//! Кодер `ffmpeg` меток не знает: время звука в нём — это номер отсчёта. Чтобы номер означал время от первого кадра
//! видео, вход выравнивается здесь: всё, что раньше первого кадра, отрезается, поздний старт и разрывы заполняются
//! тишиной, наезды обрезаются.

/// Кусок PCM с меткой первого отсчёта.
#[derive(Debug)]
struct Chunk {
    pts_us: i64,
    bytes: Vec<u8>,
}

/// Байт на отсчёт 16 бит.
const BYTES_PER_SAMPLE: usize = 2;

/// Шкала звука одной записи.
#[derive(Debug)]
pub(super) struct PcmTimeline {
    sample_rate_hz: u32,
    bytes_per_frame: usize,
    tolerance_us: i64,
    /// Метка первого кадра видео; пока её нет, куски ждут.
    origin_us: Option<i64>,
    waiting: Vec<Chunk>,
    /// Сколько отсчётов на канал отдано кодеру.
    frames_out: u64,
}

impl PcmTimeline {
    pub(super) fn new(sample_rate_hz: u32, channel_count: u16, tolerance_us: i64) -> Self {
        Self {
            sample_rate_hz: sample_rate_hz.max(1),
            bytes_per_frame: BYTES_PER_SAMPLE * usize::from(channel_count.max(1)),
            tolerance_us,
            origin_us: None,
            waiting: Vec::new(),
            frames_out: 0,
        }
    }

    pub(super) fn origin_us(&self) -> Option<i64> {
        self.origin_us
    }

    pub(super) fn frames_out(&self) -> u64 {
        self.frames_out
    }

    /// Принимает кусок; возвращает байты для кодера (может быть пусто).
    pub(super) fn push(&mut self, pcm: &[u8], pts_us: i64) -> Vec<u8> {
        match self.origin_us {
            Some(origin) => self.align(origin, pcm, pts_us),
            None => {
                self.waiting.push(Chunk {
                    pts_us,
                    bytes: pcm.to_vec(),
                });
                Vec::new()
            }
        }
    }

    /// Пришёл первый кадр видео: ожидавшие куски выравниваются по нему.
    pub(super) fn start_at(&mut self, origin_us: i64) -> Vec<u8> {
        if self.origin_us.is_some() {
            return Vec::new();
        }
        self.origin_us = Some(origin_us);
        std::mem::take(&mut self.waiting)
            .into_iter()
            .flat_map(|chunk| self.align(origin_us, &chunk.bytes, chunk.pts_us))
            .collect()
    }

    fn align(&mut self, origin_us: i64, pcm: &[u8], pts_us: i64) -> Vec<u8> {
        let whole = pcm.len() - pcm.len() % self.bytes_per_frame;
        let pcm = &pcm[..whole];
        let chunk_frames = (whole / self.bytes_per_frame) as i64;
        // Куда по метке должен встать первый отсчёт куска и куда он встал бы без поправки.
        let wanted = self.frames_in(pts_us.saturating_sub(origin_us));
        let shift = wanted - i64::try_from(self.frames_out).unwrap_or(i64::MAX);
        // Первый кусок выравнивается точно, дальше — только расхождения больше допуска (дрожание меток не слышно).
        let tolerance = if self.frames_out == 0 {
            0
        } else {
            self.frames_in(self.tolerance_us)
        };
        // Кусок целиком раньше первого кадра.
        if self.frames_out == 0 && wanted + chunk_frames <= 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        if shift > tolerance {
            out.resize(shift as usize * self.bytes_per_frame, 0);
            out.extend_from_slice(pcm);
        } else if shift < -tolerance {
            let skipped = (-shift).min(chunk_frames) as usize * self.bytes_per_frame;
            out.extend_from_slice(&pcm[skipped..]);
        } else {
            out.extend_from_slice(pcm);
        }
        self.frames_out += (out.len() / self.bytes_per_frame) as u64;
        out
    }

    /// Длительность в отсчётах, с округлением к ближайшему.
    fn frames_in(&self, duration_us: i64) -> i64 {
        let scaled = i128::from(duration_us) * i128::from(self.sample_rate_hz);
        let rounded = (scaled + 500_000).div_euclid(1_000_000);
        i64::try_from(rounded).unwrap_or(if rounded < 0 { i64::MIN } else { i64::MAX })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Моно 1 кГц: отсчёт = миллисекунда, значение отсчёта = его номер по источнику.
    fn chunk(first: i16, count: i16) -> Vec<u8> {
        (first..first + count).flat_map(i16::to_le_bytes).collect()
    }

    fn values(bytes: &[u8]) -> Vec<i16> {
        bytes
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect()
    }

    #[test]
    fn sound_before_the_first_frame_is_cut_to_the_sample() {
        let mut timeline = PcmTimeline::new(1_000, 1, 3_000);
        assert!(timeline.push(&chunk(1, 4), 90_000).is_empty());
        assert!(timeline.push(&chunk(5, 4), 98_000).is_empty());
        // Первый кадр на 100 мс: первый кусок целиком раньше, от второго остаются два отсчёта.
        let out = timeline.start_at(100_000);
        assert_eq!(values(&out), [7, 8]);
        assert_eq!(timeline.frames_out(), 2);
    }

    #[test]
    fn a_late_start_and_a_gap_become_silence_and_an_overlap_is_cut() {
        let mut timeline = PcmTimeline::new(1_000, 1, 3_000);
        assert!(timeline.start_at(0).is_empty());
        assert_eq!(values(&timeline.push(&chunk(1, 2), 3_000)), [0, 0, 0, 1, 2]);
        // Дрожание в пределах допуска не трогается.
        assert_eq!(values(&timeline.push(&chunk(3, 2), 7_000)), [3, 4]);
        // Разрыв 10 мс (метка 17 мс при 7 поданных отсчётах).
        assert_eq!(
            values(&timeline.push(&chunk(5, 1), 17_000)),
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5]
        );
        // Наезд на 5 отсчётов: из куска остаётся хвост.
        assert_eq!(values(&timeline.push(&chunk(6, 7), 13_000)), [11, 12]);
        assert_eq!(timeline.frames_out(), 20);
    }
}
