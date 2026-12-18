//! Проверка кадров: каждая строка индекса, байты каждого кадра, дыры и краткие сведения о сегментах.

use std::path::Path;

use camera_contract::sensor_cadence;

use super::report::{Findings, SceneProblem, SceneVerifyWarning, StreamReport};
use crate::events::FrameIndex;
use crate::scene::error::SceneReadError;
use crate::scene::files::{ScenePlace, frame_index_name, segment_header_name};
use crate::scene::frame::FrameBytes;
use crate::scene::frame_line::SceneFrameLine;
use crate::scene::line_file::LineFile;
use crate::scene::raw_result::{RawResultBlob, ResultsFile};
use crate::scene::segment::{FrameSpan, SceneStream, SegmentFacts, SegmentHeader, SegmentOpening};
use crate::scene::tables::{FrameLineChecker, open_frames_file, read_segment_header};

/// Проход по кадрам одного потока через все сегменты.
pub(super) struct StreamWalk {
    stream: SceneStream,
    frames: u64,
    span: Option<FrameSpan>,
    camera_lost_frames: u64,
    first_damaged_frame: Option<FrameIndex>,
    /// Номер кадра камеры у предыдущего кадра; `None` — сравнивать не с чем (граница или испорченная строка).
    previous_sequence: Option<u64>,
    unmarked_gaps: u64,
    first_unmarked_gap: Option<FrameIndex>,
    scratch: Vec<u8>,
}

impl StreamWalk {
    pub(super) fn new(stream: SceneStream) -> Self {
        Self {
            stream,
            frames: 0,
            span: None,
            camera_lost_frames: 0,
            first_damaged_frame: None,
            previous_sequence: None,
            unmarked_gaps: 0,
            first_unmarked_gap: None,
            scratch: Vec::new(),
        }
    }

    pub(super) fn check_segment(
        &mut self,
        directory: &Path,
        facts: &SegmentFacts,
        findings: &mut Findings,
    ) -> Result<(), SceneReadError> {
        self.frames += facts.frames;
        self.camera_lost_frames += facts.camera_lost_frames;
        self.check_unrecorded_frames_follow_previous(facts, findings);
        if facts.opening != SegmentOpening::FileSizeLimit {
            self.previous_sequence = None;
        }
        let header = match read_segment_header(directory, facts.segment) {
            Ok(header) => header,
            Err(error) => {
                // Без заголовка не прочитать ни один кадр сегмента: первый из них и есть первый испорченный.
                if facts.frames > 0 {
                    self.first_damaged_frame.get_or_insert(facts.first_frame);
                }
                self.previous_sequence = None;
                return findings.note(error);
            }
        };
        let lines = self.check_frames(directory, &header, facts, findings)?;
        self.check_timestamps(&lines);
        check_segment_facts(facts, &header, &lines, findings);
        Ok(())
    }

    /// Выброшенные при смене потока кадры названы своими номерами: они позже последнего записанного кадра
    /// прошлого сегмента (номера камеры растут и через смену потока). Иначе пропуск назван неверно.
    fn check_unrecorded_frames_follow_previous(&self, facts: &SegmentFacts, findings: &mut Findings) {
        let SegmentOpening::StreamChanged {
            frames_not_recorded_before: Some(unrecorded),
            ..
        } = &facts.opening
        else {
            return;
        };
        let Some(previous) = self.previous_sequence else {
            return;
        };
        if unrecorded.first_sequence.0 <= previous {
            findings.problems.push(SceneProblem::Disagreement {
                place: ScenePlace::whole(segment_header_name(facts.segment)),
                detail: format!(
                    "выброшенные при смене потока кадры начинаются с номера {}, а последний записанный кадр прошлого сегмента — {previous}",
                    unrecorded.first_sequence.0
                ),
            });
        }
    }

    /// Проверяет строки индекса и байты каждого кадра. Испорченная строка кадр не останавливает: следующие
    /// строки самостоятельны.
    fn check_frames(
        &mut self,
        directory: &Path,
        header: &SegmentHeader,
        facts: &SegmentFacts,
        findings: &mut Findings,
    ) -> Result<Vec<SceneFrameLine>, SceneReadError> {
        let opened = LineFile::open(directory, &frame_index_name(header.segment))
            .and_then(|index| Ok((index, open_frames_file(directory, header)?)));
        let results_file = ResultsFile::open(directory, header.segment)?;
        let (index, frames_file) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                if facts.frames > 0 {
                    self.first_damaged_frame.get_or_insert(facts.first_frame);
                }
                findings.note(error)?;
                return Ok(Vec::new());
            }
        };
        let mut checker = FrameLineChecker::new(header);
        let mut lines = Vec::new();
        // Капли лежат в файле подряд в порядке кадров: следующая начинается там, где кончилась прошлая.
        let mut next_raw_result_offset = 0u64;
        for raw in index.lines() {
            let raw = raw?;
            let frame = FrameIndex(checker.next_index());
            if frame.0 >= facts.end_frame() {
                // У оборванной сцены за последним целым кадром может лежать мусор; у закрытой лишние строки
                // выдаст сумма индекса.
                break;
            }
            let line = match checker.accept(&raw) {
                Ok(line) => line,
                Err(error) => {
                    checker.skip_damaged();
                    self.previous_sequence = None;
                    self.first_damaged_frame.get_or_insert(frame);
                    findings.problems.push(SceneProblem::FrameIndexDamaged {
                        stream: self.stream,
                        frame,
                        place: raw.place,
                        detail: error.to_string(),
                    });
                    continue;
                }
            };
            self.check_frame_bytes(&FrameBytes::new(&frames_file, self.stream, &line), frame, findings)?;
            if let Some(reference) = line.raw_result {
                if reference.offset != next_raw_result_offset {
                    findings.problems.push(SceneProblem::Disagreement {
                        place: raw.place.clone(),
                        detail: format!(
                            "ответ камеры на кадр лежит со смещения {}, а предыдущий кончился на {next_raw_result_offset}",
                            reference.offset
                        ),
                    });
                }
                next_raw_result_offset = reference.offset.saturating_add(reference.length);
                let blob = RawResultBlob::new(&results_file, reference, self.stream, frame);
                self.check_raw_result(&blob, frame, findings)?;
            }
            self.check_sequence(&line, findings);
            lines.push(line);
        }
        if checker.next_index() < facts.end_frame() {
            let frame = FrameIndex(checker.next_index());
            self.first_damaged_frame.get_or_insert(frame);
            findings.problems.push(SceneProblem::FrameIndexDamaged {
                stream: self.stream,
                frame,
                place: ScenePlace::whole(frame_index_name(header.segment)),
                detail: format!("индекс обрезан: нет строк для {} кадров", facts.end_frame() - frame.0),
            });
        }
        Ok(lines)
    }

    fn check_frame_bytes(
        &mut self,
        bytes: &FrameBytes,
        frame: FrameIndex,
        findings: &mut Findings,
    ) -> Result<(), SceneReadError> {
        self.scratch
            .resize(usize::try_from(bytes.length()).unwrap_or(usize::MAX), 0);
        match bytes.read_into(&mut self.scratch) {
            Ok(()) => Ok(()),
            Err(error @ (SceneReadError::FrameDamaged { .. } | SceneReadError::FrameTruncated { .. })) => {
                self.first_damaged_frame.get_or_insert(frame);
                findings.problems.push(SceneProblem::FrameDamaged {
                    stream: self.stream,
                    frame,
                    place: bytes.place(),
                    detail: error.to_string(),
                });
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Читает каплю ответа камеры: цела ли она и лежит ли в файле.
    fn check_raw_result(
        &mut self,
        blob: &RawResultBlob,
        frame: FrameIndex,
        findings: &mut Findings,
    ) -> Result<(), SceneReadError> {
        match blob.read() {
            Ok(_) => Ok(()),
            Err(error @ (SceneReadError::RawResultDamaged { .. } | SceneReadError::RawResultOutsideFile { .. })) => {
                findings.problems.push(SceneProblem::RawResultDamaged {
                    stream: self.stream,
                    frame,
                    place: blob.place(),
                    detail: error.to_string(),
                });
                Ok(())
            }
            // Пропавший файл ответов называется один раз, отказ накопителя — ошибка проверки.
            Err(error) => findings.note(error),
        }
    }

    /// Внутри непрерывного потока номер кадра камеры растёт на единицу: пропуск — кадр дошёл до телефона, но
    /// не до записи, и сцена об этом молчит.
    fn check_sequence(&mut self, line: &SceneFrameLine, findings: &mut Findings) {
        let sequence = line.sequence.0;
        let missing = self
            .previous_sequence
            .map_or(0, |previous| sequence.saturating_sub(previous + 1));
        if missing > 0 {
            findings.problems.push(SceneProblem::UnnamedFrameLoss {
                stream: self.stream,
                before: line.index,
                frames: missing,
            });
        }
        self.previous_sequence = Some(sequence);
        self.span = Some(FrameSpan::extend(self.span, line.sequence, line.sensor_timestamp));
    }

    /// Ищет дыры по меткам сенсора, о которых индекс не говорит. Опора — медиана интервалов сегмента: правило
    /// то же, что у потока кадров на телефоне.
    fn check_timestamps(&mut self, lines: &[SceneFrameLine]) {
        let intervals: Vec<u64> = lines
            .windows(2)
            .map(|pair| {
                let (earlier, later) = (pair[0].sensor_timestamp.as_nanos(), pair[1].sensor_timestamp.as_nanos());
                u64::try_from(later.saturating_sub(earlier)).unwrap_or(0)
            })
            .collect();
        let mut sorted = intervals.clone();
        sorted.sort_unstable();
        let Some(&median) = sorted.get(sorted.len() / 2) else {
            return;
        };
        for (line, interval) in lines.iter().skip(1).zip(intervals) {
            let is_gap = sensor_cadence::frames_missing_in_interval(interval, median) > 0;
            if is_gap && line.camera_loss_before.lost_frames() == 0 {
                self.unmarked_gaps += 1;
                self.first_unmarked_gap.get_or_insert(line.index);
            }
        }
    }

    pub(super) fn finish(self, segments: u64, findings: &mut Findings) -> StreamReport {
        if self.camera_lost_frames > 0 {
            findings.warnings.push(SceneVerifyWarning::CameraLostFrames {
                stream: self.stream,
                frames: self.camera_lost_frames,
            });
        }
        if let Some(first_before) = self.first_unmarked_gap {
            findings.warnings.push(SceneVerifyWarning::UnmarkedTimestampGaps {
                stream: self.stream,
                gaps: self.unmarked_gaps,
                first_before,
            });
        }
        StreamReport {
            stream: self.stream,
            frames: self.frames,
            segments,
            span: self.span,
            camera_lost_frames: self.camera_lost_frames,
            first_damaged_frame: self.first_damaged_frame,
        }
    }
}

/// Строка манифеста о сегменте обязана сходиться с его файлами.
fn check_segment_facts(
    facts: &SegmentFacts,
    header: &SegmentHeader,
    lines: &[SceneFrameLine],
    findings: &mut Findings,
) {
    let mut disagree = |detail: String| {
        findings.problems.push(SceneProblem::Disagreement {
            place: ScenePlace::whole(segment_header_name(facts.segment)),
            detail,
        });
    };
    if header.run != facts.run || header.opening != facts.opening || header.first_frame != facts.first_frame {
        disagree("заголовок сегмента расходится с манифестом сцены".to_owned());
    }
    if let SegmentOpening::StreamChanged {
        frames_not_recorded_before: Some(unrecorded),
        ..
    } = &header.opening
    {
        if let Err(error) = unrecorded.check() {
            disagree(format!("выброшенные при смене потока кадры названы неверно: {error}"));
        }
        // Первый записанный кадр нового потока идёт после выброшенных.
        if let Some(first) = lines.first().filter(|first| first.sequence <= unrecorded.last_sequence) {
            disagree(format!(
                "выброшенные при смене потока кадры доходят до номера {}, а первый записанный кадр — {}",
                unrecorded.last_sequence.0, first.sequence.0
            ));
        }
    }
    if lines.len() as u64 != facts.frames {
        // Пропавшие и испорченные строки уже названы поштучно; сверять по остатку нечего.
        return;
    }
    let span = lines.iter().fold(None, |span, line| {
        Some(FrameSpan::extend(span, line.sequence, line.sensor_timestamp))
    });
    if span != facts.span {
        disagree("первый или последний кадр не тот, что в манифесте".to_owned());
    }
    if facts.frames_file_bytes != facts.frames * header.frame_record_bytes {
        disagree(format!(
            "файл кадров по манифесту {} Б, а {} кадров занимают {} Б",
            facts.frames_file_bytes,
            facts.frames,
            facts.frames * header.frame_record_bytes
        ));
    }
}
