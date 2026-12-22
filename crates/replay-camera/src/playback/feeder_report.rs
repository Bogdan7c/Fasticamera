//! Что поток подачи сообщает: строки журнала прогона, состояние для панели и пометки.

use camera_source::{NoticeKind, PlaybackState, WarmUpState};
use raw_frame_stream::StreamEpoch;
use scene_inputs::SceneStream;
use shell_contract::time_source::TimeSource;

use super::director::{Position, Take};
use super::feeder::Feeder;
use super::playlist::Shot;
use super::transport::lock_director;
use crate::journal::{FrameOutcome, GapCause, LegRecord, Record, StreamRole, StreamStartCause};
use crate::material::{MaterialFrame, MaterialGap};
use crate::timeline::{Leg, LegKind};

/// Пометка стоп-кадра: пока она стоит, по временным алгоритмам картинку судить нельзя.
const STILL_NOTICE: &str = "playback.still";

/// Что стало с одной подачей кадра.
pub(super) struct FrameReport {
    pub(super) number: Option<i64>,
    pub(super) pc_ns: i64,
    pub(super) outcome: FrameOutcome,
    pub(super) lag_ms: f64,
    /// Который это повтор стоп-кадра; `None` — кадр подан впервые.
    pub(super) repeat: Option<u64>,
    pub(super) error: Option<String>,
}

impl Feeder {
    /// Начат поток. Запись в журнал ждёт отрезка времени первого кадра; тёплый поток времени не имеет.
    pub(super) fn report_stream_began(&mut self, epoch: StreamEpoch, cause: StreamStartCause) {
        self.unreported_start = Some((epoch, cause));
        if self.role == StreamRole::Standby {
            self.write_stream_began(None);
        }
    }

    /// Кадр идёт по отрезку `leg`: называет его — вместе с началом потока или отдельно.
    pub(super) fn note_leg(&mut self, leg: &Leg) {
        // Стоп-кадр посреди потока отрезком не называется: повторы помечены в самих строках кадров.
        if self.unreported_start.is_none() && matches!(leg.kind, LegKind::Still { .. }) {
            return;
        }
        let pc_ns = leg.to_pc(leg.scene_start_ns);
        let known = Some((leg.id, pc_ns));
        let record = LegRecord {
            id: leg.id.number(),
            scene_ns: leg.scene_start_ns,
            pc_ns,
        };
        if self.unreported_start.is_some() {
            self.write_stream_began(Some(record));
        } else if self.reported_leg != known {
            self.stage.journal().record(&Record::LegBegan {
                role: self.role,
                epoch: self.epoch().0,
                leg: record,
            });
        }
        self.reported_leg = known;
    }

    fn write_stream_began(&mut self, leg: Option<LegRecord>) {
        let Some((epoch, cause)) = self.unreported_start.take() else {
            return;
        };
        let lap = lock_director(&self.source.director).lap();
        self.stage.journal().record(&Record::StreamBegan {
            role: self.role,
            camera: self.camera.to_string(),
            scene: self.source.scene().0.to_string(),
            epoch: epoch.0,
            leg,
            cause,
            lap,
        });
    }

    pub(super) fn report_stream_ended(&mut self, epoch: StreamEpoch) {
        // Поток без единого кадра тоже начинался: его начало записывается без времени.
        self.write_stream_began(None);
        self.stage.journal().record(&Record::StreamEnded {
            role: self.role,
            epoch: epoch.0,
        });
    }

    /// Пометка «сцена снимает другой камерой, чем открыта»: ставится и снимается по отрезку идущего потока.
    pub(super) fn check_scene_camera(&self) {
        if self.role != StreamRole::Primary {
            return;
        }
        let Some(recorded) = self.source.run(self.live.run).map(|run| &run.camera) else {
            return;
        };
        if *recorded == self.source_camera {
            self.stage.notices.clear("scene.camera");
            return;
        }
        self.stage.notices.raise(
            "scene.camera",
            NoticeKind::Mismatch,
            format!(
                "сцена перешла на камеру {recorded}, приложение держит камеру {}: кадры идут как от неё",
                self.camera
            ),
        );
    }

    /// Называет дыры перед кадром — один раз на кадр витка.
    pub(super) fn report_gaps(&mut self, position: Position, shot: &Shot) {
        if self.reported_gaps == Some((position.generation, position.index)) {
            return;
        }
        self.reported_gaps = Some((position.generation, position.index));
        let lap = lock_director(&self.source.director).lap();
        for gap in &shot.gaps_before {
            let cause = match gap {
                MaterialGap::CameraLost { frames } => GapCause::CameraLost { frames: *frames },
                MaterialGap::RecorderLost { frames, reasons } => {
                    self.stage.notices.raise(
                        "recorder_lost",
                        NoticeKind::NotComparable,
                        format!(
                            "перед кадром {} рекордер телефона не записал {frames} кадров: до конца витка сравнивать \
                             нельзя",
                            position.index
                        ),
                    );
                    GapCause::RecorderLost {
                        frames: *frames,
                        reasons: reasons.clone(),
                    }
                }
                MaterialGap::Paused {
                    paused_at_ns,
                    resumed_at_ns,
                } => {
                    self.stage.notices.raise(
                        "recorder_lost",
                        NoticeKind::NotComparable,
                        format!(
                            "перед кадром {} запись сцены стояла на паузе: до конца витка сравнивать нельзя",
                            position.index
                        ),
                    );
                    GapCause::Paused {
                        paused_at_ns: *paused_at_ns,
                        resumed_at_ns: *resumed_at_ns,
                    }
                }
            };
            self.stage.journal().record(&Record::Gap {
                role: self.role,
                scene: self.source.scene().0.to_string(),
                before_index: u64::try_from(position.index).unwrap_or(u64::MAX),
                lap,
                cause,
            });
        }
    }

    /// Строка журнала о кадре.
    pub(super) fn report_frame(&self, frame: &MaterialFrame, report: FrameReport) {
        let FrameReport {
            number,
            pc_ns,
            outcome,
            lag_ms,
            repeat,
            error,
        } = report;
        let lap = lock_director(&self.source.director).lap();
        self.stage.journal().record(&Record::Frame {
            role: self.role,
            scene: self.source.scene().0.to_string(),
            scene_stream: match self.source.stream {
                SceneStream::Main => "main",
                SceneStream::Secondary => "secondary",
            },
            epoch: self.epoch().0,
            index: frame.index.0,
            lap,
            recorded_sequence: frame.recorded_sequence.0,
            recorded_frame_number: frame.capture.map(|capture| capture.frame_number.0),
            recorded_ticket: frame
                .capture
                .and_then(|capture| capture.three_a.request_ticket)
                .map(|ticket| ticket.get()),
            frame_number: number,
            scene_ns: frame.scene_ns,
            pc_ns,
            outcome,
            lag_ms,
            repeat,
            error,
        });
    }

    /// Состояние для панели после поданного кадра основной камеры.
    pub(super) fn report_status(&mut self, position: Position, lag_ms: f64) {
        // Под водителем настоящее время ничего не говорит: темп считается по его часам.
        let measured_at = if self.is_stepped() {
            self.stage.time.instant()
        } else {
            std::time::Instant::now()
        };
        let delivered_fps = self.pace.note(measured_at);
        let recorded_fps = self
            .source
            .run(position.run)
            .map_or(0.0, |run| f64::from(run.recorded_fps()));
        let (lap, total, warm_up, paused, holding, repeats) = {
            let director = lock_director(&self.source.director);
            (
                director.lap(),
                director.playlist().shots.len(),
                director.warm_up(self.live.began_at, position.index),
                director.is_paused(),
                director.is_holding(),
                director.repeats(),
            )
        };
        self.report_warm_up(warm_up);
        self.report_still(paused || position.take == Take::Repeat);
        let leaked = self.stage.reaper.leaked();
        if leaked > 0 {
            self.stage.notices.raise(
                "frame.leak",
                NoticeKind::Pace,
                format!("буферов кадра не вернулось по fence: {leaked}, они больше не используются"),
            );
        }
        self.stage.transport.update(|status| {
            // Проверка под замком состояния: остановка, случившаяся пока кадр подавался, не перетирается.
            if !self.control.orders().requesting {
                return;
            }
            status.state = if holding {
                PlaybackState::HoldingLastFrame
            } else if paused {
                PlaybackState::StillFrame
            } else {
                PlaybackState::Playing
            };
            status.still_repeats = repeats;
            status.lap = lap;
            status.frame = u64::try_from(position.index).unwrap_or(u64::MAX);
            status.frames_total = u64::try_from(total).unwrap_or(u64::MAX);
            status.recorded_fps = recorded_fps;
            status.delivered_fps = delivered_fps;
            status.lag_ms = lag_ms;
            status.warm_up = warm_up;
        });
    }

    pub(super) fn report_holding(&self) {
        self.stage.transport.update(|status| {
            if !self.control.orders().requesting {
                return;
            }
            status.state = PlaybackState::HoldingLastFrame;
            status.delivered_fps = 0.0;
        });
    }

    fn report_still(&self, standing: bool) {
        if !standing {
            self.stage.notices.clear(STILL_NOTICE);
            return;
        }
        self.stage.notices.raise(
            STILL_NOTICE,
            NoticeKind::NotComparable,
            "стоп-кадр: кадр повторяется, датчики неподвижны; шум одинаковый, временной шумодав по нему не настраивать",
        );
    }

    fn report_warm_up(&self, warm_up: WarmUpState) {
        let text = match warm_up {
            WarmUpState::WarmingUp => "идёт разгон: память алгоритмов набирается, сравнивать с телефоном рано",
            WarmUpState::StartedMidway => {
                "поток начат с середины сцены: память алгоритмов набиралась на других кадрах, чем у телефона"
            }
            WarmUpState::Unknown => "граница разгона в сцене не записана: сравнимость с телефоном неизвестна",
            WarmUpState::Passed => {
                self.stage.notices.clear("warm_up");
                return;
            }
        };
        self.stage.notices.raise("warm_up", NoticeKind::NotComparable, text);
    }
}
