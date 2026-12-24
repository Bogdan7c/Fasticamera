//! Разбор потока ADTS от AAC-кодера `ffmpeg`: в файл идут сами access unit без заголовка ADTS, а из заголовка
//! собирается `AudioSpecificConfig` дорожки.

/// Длина заголовка ADTS без контрольной суммы и с ней.
const HEADER_BYTES: usize = 7;
const HEADER_WITH_CRC_BYTES: usize = 9;
/// Отсчётов на канал в одном access unit AAC-LC.
pub(super) const SAMPLES_PER_AAC_FRAME: u64 = 1024;

/// Один пакет AAC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AacFrame {
    /// Access unit без заголовка ADTS.
    pub payload: Vec<u8>,
    /// `AudioSpecificConfig` по заголовку этого пакета.
    pub audio_specific_config: [u8; 2],
}

/// Накапливает байты потока и отдаёт целые пакеты.
#[derive(Debug, Default)]
pub(super) struct AdtsSplitter {
    pending: Vec<u8>,
}

impl AdtsSplitter {
    pub(super) fn push(&mut self, bytes: &[u8], frames: &mut Vec<AacFrame>) -> Result<(), String> {
        self.pending.extend_from_slice(bytes);
        let mut consumed = 0;
        while self.pending.len() - consumed >= HEADER_BYTES {
            let header = &self.pending[consumed..];
            if header[0] != 0xFF || header[1] & 0xF6 != 0xF0 {
                return Err(format!("поток AAC: нет начала ADTS, байты {:02X?}", &header[..2]));
            }
            let header_bytes = if header[1] & 0x01 == 1 {
                HEADER_BYTES
            } else {
                HEADER_WITH_CRC_BYTES
            };
            let frame_bytes =
                (usize::from(header[3] & 0x03) << 11) | (usize::from(header[4]) << 3) | usize::from(header[5] >> 5);
            // Больше одного access unit в кадре ADTS `ffmpeg` не пишет; чужой поток разобрать нечем.
            if frame_bytes <= header_bytes || header[6] & 0x03 != 0 {
                return Err(format!(
                    "поток AAC: неподдерживаемый заголовок ADTS (длина {frame_bytes})"
                ));
            }
            if header.len() < frame_bytes {
                break;
            }
            let object_type = u16::from(header[2] >> 6) + 1;
            let frequency_index = u16::from((header[2] >> 2) & 0x0F);
            let channels = u16::from((header[2] & 0x01) << 2 | header[3] >> 6);
            let config = (object_type << 11) | (frequency_index << 7) | (channels << 3);
            frames.push(AacFrame {
                payload: header[header_bytes..frame_bytes].to_vec(),
                audio_specific_config: config.to_be_bytes(),
            });
            consumed += frame_bytes;
        }
        self.pending.drain(..consumed);
        Ok(())
    }

    pub(super) fn finish(&mut self) -> Result<(), String> {
        match self.pending.len() {
            0 => Ok(()),
            leftover => Err(format!("поток AAC оборвался: {leftover} байт неполного пакета")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Кадр ADTS: AAC-LC, 48 кГц, стерео, без контрольной суммы.
    fn adts(payload: &[u8]) -> Vec<u8> {
        let length = HEADER_BYTES + payload.len();
        let mut frame = vec![
            0xFF,
            0xF1,
            0x4C,
            0x80 | (length >> 11) as u8,
            (length >> 3) as u8,
            ((length & 0x07) as u8) << 5 | 0x1F,
            0xFC,
        ];
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn packets_arrive_whole_without_headers_however_the_bytes_were_cut() {
        let bytes = [adts(&[1, 2, 3]), adts(&[4; 300])].concat();
        for chunk in [1, 5, bytes.len()] {
            let mut splitter = AdtsSplitter::default();
            let mut frames = Vec::new();
            for part in bytes.chunks(chunk) {
                splitter.push(part, &mut frames).expect("поток разбирается");
            }
            splitter.finish().expect("хвоста нет");
            assert_eq!(frames.len(), 2, "кусками по {chunk}");
            assert_eq!(frames[0].payload, [1, 2, 3]);
            assert_eq!(frames[1].payload, [4; 300]);
            // AAC-LC, 48 кГц, 2 канала — тот же ASC, что строит муксер.
            assert_eq!(
                frames[0].audio_specific_config,
                video_output::build_aac_lc_audio_specific_config(48_000, 2).expect("ASC")
            );
        }
    }

    #[test]
    fn garbage_and_a_torn_last_packet_are_errors() {
        let mut splitter = AdtsSplitter::default();
        let mut frames = Vec::new();
        assert!(splitter.push(&[0x12; 16], &mut frames).is_err());

        let mut splitter = AdtsSplitter::default();
        let whole = adts(&[7; 40]);
        splitter.push(&whole[..30], &mut frames).expect("начало пакета");
        assert!(splitter.finish().is_err_and(|reason| reason.contains("30 байт")));
        assert!(frames.is_empty());
    }
}
