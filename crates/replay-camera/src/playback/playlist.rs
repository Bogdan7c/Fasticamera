//! Список кадров одного потока сцены по порядку: то, по чему ходит позиция воспроизведения.
//!
//! Чистые данные: где кадр лежит в материале, чьей он камеры, когда снят и что потеряно перед ним. Байтов и путей
//! здесь нет.

use camera_contract::ids::CameraId;
use scene_inputs::SceneStream;

use crate::material::{MaterialGap, MaterialItem, SceneMaterial};
use crate::phone_tempo::PhoneQueue;

/// Кадр списка.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shot {
    /// Отрезок съёмки в материале (один паспорт).
    pub run: usize,
    /// Место кадра внутри отрезка.
    pub item: usize,
    /// Метка сенсора телефона, нс.
    pub scene_ns: i64,
    /// Номер кадра камеры из записанного ответа; `None` — ответа у кадра нет.
    pub recorded_frame_number: Option<i64>,
    /// Дыры перед этим кадром.
    pub gaps_before: Vec<MaterialGap>,
    /// Что телефон сделал с кадром в своей очереди (применяется только в темпе «как на телефоне»).
    pub phone_queue: PhoneQueue,
}

/// Кадры потока и камера каждого отрезка.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Playlist {
    pub shots: Vec<Shot>,
    /// Камера отрезка по его номеру.
    pub run_cameras: Vec<CameraId>,
    /// Метка первого кадра после разгона; `None` — граница неизвестна.
    pub first_useful_ns: Option<i64>,
}

impl Playlist {
    /// Все кадры потока `stream` сцены: по ним видно, когда сцена меняла камеру.
    pub fn of_stream(material: &SceneMaterial, stream: SceneStream) -> Self {
        Self::build(material, stream, None)
    }

    /// Только кадры камеры `camera` в потоке `stream` (вторая камера).
    pub fn of_camera(material: &SceneMaterial, stream: SceneStream, camera: &CameraId) -> Self {
        Self::build(material, stream, Some(camera))
    }

    /// Дыры переносятся на следующий кадр; дыры после последнего кадра отбрасываются: сцена на них кончается, и
    /// подавать после них нечего. Номера отрезков — как в материале, даже если часть отрезков пропущена.
    fn build(material: &SceneMaterial, stream: SceneStream, only: Option<&CameraId>) -> Self {
        let mut playlist = Self {
            first_useful_ns: material.first_useful_frame_ns(),
            ..Self::default()
        };
        // Потери очереди телефон записывает только у основной камеры.
        let overflowed = match stream {
            SceneStream::Main => material.phone_tempo().map(|tempo| &tempo.overflowed),
            SceneStream::Secondary => None,
        };
        let mut gaps = Vec::new();
        for (run, scene_run) in material.runs(stream).iter().enumerate() {
            playlist.run_cameras.push(scene_run.camera.clone());
            if only.is_some_and(|camera| camera != &scene_run.camera) {
                continue;
            }
            for (item, content) in scene_run.items.iter().enumerate() {
                match content {
                    MaterialItem::Gap(gap) => gaps.push(gap.clone()),
                    MaterialItem::Frame(frame) => playlist.shots.push(Shot {
                        run,
                        item,
                        scene_ns: frame.scene_ns,
                        recorded_frame_number: frame.capture.map(|capture| capture.frame_number.0),
                        gaps_before: std::mem::take(&mut gaps),
                        phone_queue: match overflowed {
                            Some(marks) if marks.contains(&frame.scene_ns) => PhoneQueue::Overflowed,
                            Some(_) | None => PhoneQueue::Kept,
                        },
                    }),
                }
            }
        }
        playlist
    }

    /// Камера кадра `index`; `None` — такого кадра нет.
    pub fn camera_of(&self, index: usize) -> Option<&CameraId> {
        self.shots.get(index).and_then(|shot| self.run_cameras.get(shot.run))
    }

    /// Первый кадр камеры `camera` не раньше `from`; `None` — дальше она не снимала.
    pub fn next_of_camera(&self, camera: &CameraId, from: usize) -> Option<usize> {
        (from..self.shots.len()).find(|&index| self.camera_of(index) == Some(camera))
    }

    /// Первый кадр не раньше метки `scene_ns`.
    pub fn first_at_or_after(&self, scene_ns: i64) -> usize {
        self.shots.partition_point(|shot| shot.scene_ns < scene_ns)
    }
}
