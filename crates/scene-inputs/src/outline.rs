//! [`SceneOutline`] — сцена «с обложки»: что в ней снято, без чтения кадров и без разбора журнала.
//!
//! Нужна списку сцен: у настоящей сцены журнал весит мегабайты, а кадры гигабайты, и ради строки в списке
//! их читать незачем. Паспорт берётся из индекса первого кадра каждого отрезка съёмки, байты кадров не трогаются.

use std::path::Path;
use std::sync::Arc;

use camera_contract::frame_passport::StreamPassport;
use raw_series::scene::{SceneReadError, SceneReader, SceneStream, SegmentOpening};

use crate::brief::SceneBrief;
use raw_series::RecordingEnvironment;

/// Отрезок съёмки: подряд идущие кадры одного непрерывного потока камеры.
#[derive(Debug, Clone)]
pub struct SceneOutlineRun {
    pub stream: SceneStream,
    pub passport: Arc<StreamPassport>,
    /// Сколько кадров в отрезке.
    pub frames: u64,
    /// Сколько времени между первым и последним кадром отрезка по меткам сенсора.
    pub duration_nanos: u64,
}

/// Короткое описание сцены.
#[derive(Debug, Clone)]
pub struct SceneOutline {
    pub brief: SceneBrief,
    pub environment: RecordingEnvironment,
    /// Отрезки по потокам: сначала основной.
    pub runs: Vec<SceneOutlineRun>,
    pub has_audio: bool,
}

impl SceneOutline {
    /// Читает каталог сцены; повреждённую отвергает с причиной.
    pub fn read(directory: &Path) -> Result<Self, SceneReadError> {
        let mut reader = SceneReader::open(directory)?;
        let brief = SceneBrief::of_scene(reader.facts(), reader.completion(), reader.streams());
        let environment = reader.facts().environment.clone();
        let has_audio = reader.audio().is_some();
        let mut runs = Vec::new();
        for stream in reader.streams() {
            // Факты сегментов копируются: чтение паспорта ниже берёт читатель изменяемо.
            let segments: Vec<_> = reader.segments(stream)?.into_iter().cloned().collect();
            // (номер первого кадра, кадры, метки первого и последнего) на каждый отрезок.
            let mut open: Vec<(raw_series::FrameIndex, u64, i64, i64)> = Vec::new();
            for segment in segments {
                let Some(span) = segment.span else { continue };
                let (first, last) = (span.first_timestamp.as_nanos(), span.last_timestamp.as_nanos());
                // Деление файла по размеру и пауза поток не меняют — они продолжают прежний отрезок.
                let continues = !matches!(
                    segment.opening,
                    SegmentOpening::StreamOpened | SegmentOpening::StreamChanged { .. }
                );
                match open.last_mut().filter(|_| continues) {
                    Some(run) => {
                        run.1 += segment.frames;
                        run.3 = last;
                    }
                    None => open.push((segment.first_frame, segment.frames, first, last)),
                }
            }
            for (first_frame, frames, first, last) in open {
                let passport = reader.frame(stream, first_frame)?.passport.stream;
                runs.push(SceneOutlineRun {
                    stream,
                    passport,
                    frames,
                    duration_nanos: u64::try_from(last.saturating_sub(first)).unwrap_or(0),
                });
            }
        }
        Ok(Self {
            brief,
            environment,
            runs,
            has_audio,
        })
    }
}

#[cfg(test)]
mod tests {
    use raw_series::scene::SceneId;
    use raw_series::scene::synthetic::{SyntheticScenePlan, write_synthetic_scene};

    use super::*;

    /// Разрез по размеру и пауза отрезок не рвут, смена камеры — рвёт; кадры отрезков в сумме дают кадры потока.
    #[test]
    fn runs_break_on_camera_switch_only_and_cover_every_frame() {
        let root = std::env::temp_dir().join(format!("scene-outline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let id = SceneId::new("outline").expect("имя сцены");
        let truth = write_synthetic_scene(&root, &SyntheticScenePlan::everything(id)).expect("сцена пишется");
        let outline = SceneOutline::read(&root).expect("сцена читается");

        let main: Vec<_> = outline
            .runs
            .iter()
            .filter(|run| run.stream == SceneStream::Main)
            .collect();
        let cameras: Vec<_> = main.iter().map(|run| run.passport.camera.as_str()).collect();
        assert_eq!(cameras, ["2", "3"]);
        let frames: u64 = main.iter().map(|run| run.frames).sum();
        assert_eq!(frames, truth.frames_of(SceneStream::Main).len() as u64);
        assert!(outline.has_audio);
        assert!(main.iter().all(|run| run.duration_nanos > 0));
        std::fs::remove_dir_all(&root).expect("уборка");
    }
}
