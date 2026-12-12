//! Шкала времени видеосэмплов контейнера: пересчёт меток кодера в микросекунды файла со строгим ростом.
//!
//! # Зачем отдельный тип
//! Контейнер (`stts`) хранит длительности в микросекундах, а метки кодера приходят уже усечёнными до
//! микросекунд. Два кадра, у которых метки в наносекундах различались меньше чем на 1 мкс, после усечения
//! получают ОДНУ метку. Раньше рабочий поток муксера молча «подвигал» такой кадр на `+1 мкс`: файл формально
//! оставался монотонным, но два сэмпла стояли вплотную, и декодер с сеткой по частоте файла (`ffmpeg` с
//! выходной шкалой `1/fps`) видел одинаковую метку: `non monotonically increasing dts ... 70 >= 70`.
//! Настоящая причина лежит выше по цепочке (кормление кодера не должно ставить кадры ближе периода, см.
//! `render-loop::encoder_feed`); здесь остаётся страховка, которая больше НЕ молчит: каждый вынужденный сдвиг
//! считается ([`VideoSampleClock::forced_steps`]) и попадает в итоговую статистику записи.

/// Шаг, на который сдвигается метка, не выросшая относительно предыдущего сэмпла, мкс.
const FORCED_STEP_US: i64 = 1;

/// Шкала видеосэмплов одного файла: метки относительно первого пакета, всегда строго растущие.
#[derive(Debug, Clone, Default)]
pub struct VideoSampleClock {
    /// Метка первого видеопакета кодера (`CLOCK_BOOTTIME`, мкс): ноль файла.
    origin_us: Option<i64>,
    /// Последняя выданная метка файла, мкс.
    last_file_pts_us: Option<i64>,
    /// Сколько раз пришлось сдвинуть метку, чтобы сохранить строгий рост.
    forced_steps: u64,
}

impl VideoSampleClock {
    /// Пустая шкала: ноль файла задаст первый пакет.
    pub fn new() -> Self {
        Self::default()
    }

    /// Метка первого видеопакета (ноль файла), `None` — пакетов ещё не было.
    pub fn origin_us(&self) -> Option<i64> {
        self.origin_us
    }

    /// Принимает метку пакета кодера и возвращает метку файла: относительно первого пакета и строго больше прежней.
    pub fn file_pts_us(&mut self, encoder_pts_us: i64) -> i64 {
        let origin_us = *self.origin_us.get_or_insert(encoder_pts_us);
        let mut file_pts_us = (encoder_pts_us - origin_us).max(0);
        if let Some(previous) = self.last_file_pts_us
            && file_pts_us <= previous
        {
            file_pts_us = previous + FORCED_STEP_US;
            self.forced_steps += 1;
        }
        self.last_file_pts_us = Some(file_pts_us);
        file_pts_us
    }

    /// Сколько меток пришлось сдвинуть (`0` — кодер выдавал строго растущие метки).
    pub fn forced_steps(&self) -> u64 {
        self.forced_steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_packet_becomes_file_zero() {
        let mut clock = VideoSampleClock::new();
        assert_eq!(clock.file_pts_us(5_000_000), 0);
        assert_eq!(clock.origin_us(), Some(5_000_000));
        assert_eq!(clock.file_pts_us(5_016_667), 16_667);
        assert_eq!(clock.forced_steps(), 0);
    }

    #[test]
    fn equal_encoder_timestamps_are_stepped_and_counted_not_hidden() {
        let mut clock = VideoSampleClock::new();
        assert_eq!(clock.file_pts_us(1_000), 0);
        assert_eq!(clock.file_pts_us(17_667), 16_667);
        // Дубль и живой кадр получили одну метку кодера: второй сдвигается на шаг и ЭТО видно в счётчике.
        assert_eq!(clock.file_pts_us(17_667), 16_668);
        assert_eq!(clock.forced_steps(), 1);
    }

    #[test]
    fn sample_times_strictly_increase_for_any_encoder_order() {
        // Метки кодера с повторами и откатами назад (в том числе раньше первого пакета).
        let encoder_pts = [
            9_000, 25_667, 25_667, 25_668, 42_334, 20_000, 0, 59_000, 59_000, 75_667, 75_667, 75_667,
        ];
        let mut clock = VideoSampleClock::new();
        let file_pts: Vec<i64> = encoder_pts.iter().map(|&pts| clock.file_pts_us(pts)).collect();
        assert!(
            file_pts.windows(2).all(|pair| pair[1] > pair[0]),
            "метки сэмплов файла обязаны строго расти: {file_pts:?}"
        );
        assert!(file_pts[0] == 0 && file_pts.iter().all(|&pts| pts >= 0));
        assert!(clock.forced_steps() > 0);
    }

    /// Метки кодера из ПОЛНОГО пути копий: дубль и живой кадр, у которых метки в нс различались меньше мкс, после
    /// усечения совпали. Муксер строг (`pts <= prev` — ошибка), поэтому принять все сэмплы он может, только если
    /// шкала отдаёт строго растущие метки; без шкалы тот же ряд муксером отвергается.
    #[test]
    fn muxer_accepts_every_sample_and_rejects_the_same_series_without_the_clock() {
        use std::io::Cursor;

        use video_contract::{ContainerFormat, SegmentPolicy, VideoCodec, VideoColorProfile};

        use crate::mov_muxer::{MovMuxerConfig, MovVideoTrackConfig, QuickTimeMovMuxer};

        let new_muxer = || {
            QuickTimeMovMuxer::create(
                Cursor::new(Vec::new()),
                MovMuxerConfig {
                    container: ContainerFormat::Mp4,
                    video: MovVideoTrackConfig {
                        codec: VideoCodec::Hevc,
                        width: 128,
                        height: 96,
                        fps: 60,
                        orientation_hint_degrees: 0,
                        color: VideoColorProfile::Sdr8Rec709,
                        hdr_peak_nits: 1000,
                    },
                    audio: None,
                    segment_policy: SegmentPolicy::SingleFile,
                },
            )
            .expect("муксер создаётся")
        };
        let payload = [0, 0, 0, 1, 0x26, 0x01, 0xAA];
        // Метки в нс: первый кадр, его дубль (+16,666666 мс), живой кадр на 300 нс позже дубля и дальше ровный ход.
        let encoder_pts_ns = [
            5_000_000_000_i64,
            5_016_666_666,
            5_016_666_966,
            5_050_000_000,
            5_066_666_666,
        ];
        let encoder_pts_us: Vec<i64> = encoder_pts_ns.iter().map(|pts_ns| pts_ns / 1_000).collect();
        assert_eq!(
            encoder_pts_us[1], encoder_pts_us[2],
            "исходный ряд содержит совпавшие метки в мкс"
        );

        let mut clock = VideoSampleClock::new();
        let mut muxer = new_muxer();
        let mut file_times = Vec::new();
        for (index, pts_us) in encoder_pts_us.iter().enumerate() {
            let file_pts_us = clock.file_pts_us(*pts_us);
            muxer
                .write_video_frame(file_pts_us, index == 0, &payload)
                .expect("метка со шкалы принимается строгим муксером");
            file_times.push(file_pts_us);
        }
        assert!(file_times.windows(2).all(|pair| pair[1] > pair[0]), "{file_times:?}");
        assert_eq!(muxer.video_frames_written(), encoder_pts_us.len() as u64);
        assert_eq!(
            clock.forced_steps(),
            1,
            "единственный совпавший сэмпл сдвинут и посчитан"
        );

        let mut raw_muxer = new_muxer();
        let rejected = encoder_pts_us.iter().enumerate().try_for_each(|(index, pts_us)| {
            raw_muxer
                .write_video_frame(pts_us - encoder_pts_us[0], index == 0, &payload)
                .map(|_written_sample| ())
        });
        assert!(rejected.is_err(), "без шкалы совпавшие метки муксер отвергает");
    }
}
