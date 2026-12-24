//! Нарезка сырого потока Annex B от `ffmpeg` на access unit (один кадр) и отделение наборов параметров.
//!
//! Параметры картинки (VPS/SPS/PPS) берутся ИЗ ПОТОКА, а не из заголовка `ffmpeg`: с VAAPI они не совпадают, и ролик
//! с чужими параметрами декодируется в зелёную кашу при коде возврата «успех» (`sim-02`). Из полезной нагрузки кадра
//! наборы параметров и разделители (AUD) убираются: в `.mp4`/`.mov` параметры лежат в заголовке дорожки, а AUD не
//! нужен. Поэтому наборы, сменившиеся посреди записи, — ошибка (решает тот, кто забирает кадры).
//!
//! Граница кадра находится по началу следующего: AUD, набор параметров, предшествующий SEI или первый слайс новой
//! картинки. Поэтому нарезка работает и там, где кодер не ставит AUD (`hevc_vulkan`).

use shell_contract::video_recorder::VideoCodecKind;

/// Стартовый код, которым кадр записывается в файл.
const START_CODE: [u8; 4] = [0, 0, 0, 1];
/// Короткий стартовый код: по нему ищутся границы (длинный — он же с нулём впереди).
const SHORT_START_CODE: [u8; 3] = [0, 0, 1];

/// Один кадр потока.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AccessUnit {
    /// NAL кадра со стартовыми кодами, без наборов параметров и AUD.
    pub payload: Vec<u8>,
    /// Наборы параметров, пришедшие вместе с кадром, со стартовыми кодами; пусто — кадр пришёл без них.
    pub parameter_sets: Vec<u8>,
    /// Ключевой кадр (HEVC IRAP, H.264 IDR).
    pub is_keyframe: bool,
}

/// Роль NAL в нарезке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NalRole {
    ParameterSet,
    AccessUnitDelimiter,
    /// SEI перед кадром.
    PrefixMetadata,
    /// Слайс картинки.
    Slice {
        starts_picture: bool,
        is_keyframe: bool,
    },
    /// Всё остальное принадлежит текущему кадру.
    Other,
}

fn role_of(codec: VideoCodecKind, nal: &[u8]) -> NalRole {
    let Some(&header) = nal.first() else {
        return NalRole::Other;
    };
    match codec {
        VideoCodecKind::Hevc => match (header >> 1) & 0x3F {
            // Первый бит после двухбайтового заголовка слайса — first_slice_segment_in_pic_flag.
            kind @ 0..=31 => NalRole::Slice {
                starts_picture: nal.get(2).is_some_and(|byte| byte & 0x80 != 0),
                is_keyframe: (16..=21).contains(&kind),
            },
            32..=34 => NalRole::ParameterSet,
            35 => NalRole::AccessUnitDelimiter,
            39 => NalRole::PrefixMetadata,
            _ => NalRole::Other,
        },
        VideoCodecKind::H264 => match header & 0x1F {
            // first_mb_in_slice = 0 кодируется одним единичным битом (Exp-Golomb).
            kind @ 1..=5 => NalRole::Slice {
                starts_picture: nal.get(1).is_some_and(|byte| byte & 0x80 != 0),
                is_keyframe: kind == 5,
            },
            6 => NalRole::PrefixMetadata,
            7 | 8 => NalRole::ParameterSet,
            9 => NalRole::AccessUnitDelimiter,
            _ => NalRole::Other,
        },
    }
}

/// Накапливает байты потока и отдаёт целые NAL (без стартовых кодов).
#[derive(Debug, Default)]
struct NalSplitter {
    /// Байты с начала текущего NAL (или до первого стартового кода).
    pending: Vec<u8>,
    /// Начался ли первый NAL.
    inside_nal: bool,
    /// Докуда `pending` уже просмотрен.
    scanned: usize,
}

impl NalSplitter {
    fn push(&mut self, bytes: &[u8], mut on_nal: impl FnMut(&[u8])) {
        self.pending.extend_from_slice(bytes);
        let mut nal_start = 0;
        while let Some(found) = self.pending[self.scanned..]
            .windows(SHORT_START_CODE.len())
            .position(|window| window == SHORT_START_CODE)
        {
            let code_at = self.scanned + found;
            if self.inside_nal {
                on_nal(without_trailing_zeros(&self.pending[nal_start..code_at]));
            }
            self.inside_nal = true;
            nal_start = code_at + SHORT_START_CODE.len();
            self.scanned = nal_start;
        }
        // Хвост короче стартового кода может оказаться его началом: его просмотрят снова.
        let resume = self
            .pending
            .len()
            .saturating_sub(SHORT_START_CODE.len() - 1)
            .max(self.scanned);
        self.pending.drain(..nal_start);
        self.scanned = resume - nal_start;
    }

    fn finish(&mut self, mut on_nal: impl FnMut(&[u8])) {
        if self.inside_nal {
            on_nal(without_trailing_zeros(&self.pending));
        }
        self.pending.clear();
        self.inside_nal = false;
        self.scanned = 0;
    }
}

/// Нули в конце NAL принадлежат следующему длинному стартовому коду: сам NAL всегда кончается единичным битом.
fn without_trailing_zeros(nal: &[u8]) -> &[u8] {
    let length = nal.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1);
    &nal[..length]
}

/// Кадр, который сейчас собирается.
#[derive(Debug, Default)]
struct Assembly {
    unit: Option<AccessUnit>,
    has_slice: bool,
}

impl Assembly {
    /// Добавляет NAL; возвращает предыдущий кадр, если этот NAL начал новый.
    fn add(&mut self, codec: VideoCodecKind, nal: &[u8]) -> Option<AccessUnit> {
        if nal.is_empty() {
            return None;
        }
        let role = role_of(codec, nal);
        let starts_unit = match role {
            NalRole::ParameterSet | NalRole::AccessUnitDelimiter | NalRole::PrefixMetadata => true,
            NalRole::Slice { starts_picture, .. } => starts_picture,
            NalRole::Other => false,
        };
        let finished = if starts_unit && self.has_slice {
            self.take()
        } else {
            None
        };
        let unit = self.unit.get_or_insert_with(|| AccessUnit {
            payload: Vec::new(),
            parameter_sets: Vec::new(),
            is_keyframe: false,
        });
        let target = match role {
            NalRole::AccessUnitDelimiter => return finished,
            NalRole::ParameterSet => &mut unit.parameter_sets,
            NalRole::Slice { is_keyframe, .. } => {
                unit.is_keyframe |= is_keyframe;
                self.has_slice = true;
                &mut unit.payload
            }
            NalRole::PrefixMetadata | NalRole::Other => &mut unit.payload,
        };
        target.extend_from_slice(&START_CODE);
        target.extend_from_slice(nal);
        finished
    }

    /// Отдаёт собранный кадр, если в нём есть картинка.
    fn take(&mut self) -> Option<AccessUnit> {
        let had_slice = std::mem::take(&mut self.has_slice);
        self.unit.take().filter(|_| had_slice)
    }
}

/// Нарезает поток одного кодека на кадры.
#[derive(Debug)]
pub(super) struct AccessUnitSplitter {
    codec: VideoCodecKind,
    nals: NalSplitter,
    assembly: Assembly,
}

impl AccessUnitSplitter {
    pub(super) fn new(codec: VideoCodecKind) -> Self {
        Self {
            codec,
            nals: NalSplitter::default(),
            assembly: Assembly::default(),
        }
    }

    /// Очередной кусок потока; готовые кадры дописываются в `units`.
    pub(super) fn push(&mut self, bytes: &[u8], units: &mut Vec<AccessUnit>) {
        let Self { codec, nals, assembly } = self;
        nals.push(bytes, |nal| units.extend(assembly.add(*codec, nal)));
    }

    /// Поток кончился: последний кадр тоже готов.
    pub(super) fn finish(&mut self, units: &mut Vec<AccessUnit>) {
        let Self { codec, nals, assembly } = self;
        nals.finish(|nal| units.extend(assembly.add(*codec, nal)));
        units.extend(assembly.take());
    }
}

#[cfg(test)]
#[path = "bitstream_tests.rs"]
mod tests;
