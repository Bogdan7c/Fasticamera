//! Решение о содержимом кадра: опрос видоискателя потока, параметры ISP, геометрия, импорт.
//!
//! Правило для нового кадра, который показывать нельзя (нет параметров, геометрия не влезла,
//! импорт не удался): лизинг возвращается нетронутым СРАЗУ (GPU его не касался), а кадр экрана
//! собирается так же, как без нового кадра.

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::swapchain::DisplayColorSpace;
use gpu_vulkan::sync::{WaitSemaphore, import_wait_fence};
use isp_model::exposure::ExposureGain;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{PreviewGridPlan, PreviewResolutionPolicy, ViewfinderGeometry, gamut_for_display};
use raw_frame_stream::{RawFrameLease, ViewfinderPoll};

use camera_contract::zoom::FramedCrop;
use shell_contract::clock::MonotonicNanos;

use super::super::continuity::{ExposureReadiness, PictureMeta, ProcessedFrame, Screen, StreamEvent};
use super::super::exposure::{ExposureFrameFacts, ExposureFramePlan, ExposureSlotFrame, StatisticsCoverage};
use super::super::frame_role::{ViewfinderFrameRole, frame_light, viewfinder_frame_role};
use super::super::isp_params::ParamsOutcome;
use super::super::passport::preview_params;
use super::super::statistics_schedule::{ColdStartCover, StatisticsNeeds};
use super::super::video_stabilization::convert_warp_grid;
use super::transition::TransitionFrame;
use super::{CameraSession, Content, LOG_TARGET, NewFrameError, Prepared};
use crate::video_zoom_plan::{PlanKind, SelectedPlan};
use crate::viewfinder::VideoZoomPlanDiagnostics;
use crate::viewfinder::{
    AwbFrameIdentity, FrameCropReport, ViewfinderMosaicPath, ViewfinderPainter, ViewfinderPreviewScale,
};
use crate::vulkan_backend::camera::SubmissionSerial;
use crate::vulkan_backend::camera::journal::loss::zoom_ratio_of;
use crate::vulkan_backend::camera::journal::processing::PlanOrigin;
use crate::vulkan_backend::camera::lease::FrameChange;
use crate::vulkan_backend::camera::pipelines::IspPresentation;
use crate::vulkan_backend::camera::still::FrameStillParams;

impl CameraSession {
    /// Решает, что рисовать в этом кадре.
    ///
    /// `now` — время показа кадра (шкала vsync): по нему машина непрерывности отсчитывает сроки удержания.
    pub(super) fn prepare_content(
        &mut self,
        serial: SubmissionSerial,
        color_space: DisplayColorSpace,
        display_logical: ash::vk::Extent2D,
        now: MonotonicNanos,
    ) -> Prepared {
        let painter = self.settings.painter;
        // Взведённый видеопуть владеет кадрами камеры: их забирают шаги видео, тик только компонует выход цепочки.
        if self.video_path.is_armed() && painter == ViewfinderPainter::Isp {
            return self.prepare_armed_display(now);
        }
        // Единственный опрос потока за кадр показа: при буфере видоискателя каждый опрос расходует
        // кадр очереди, лишний «съел» бы кадр следующего vsync. Пропущенный ради схода тик (решение 54)
        // сюда не доходит вовсе — его кадр покажется следующим.
        match (self.frames.poll_for_vsync(self.time.instant()), painter) {
            // Кадр серии с брекетингом (у кадров серии разные выдержки, на экране они мигали бы, а AWB по ним
            // ошибся бы) и кадр разового запроса со вспышкой (это снимок, а не видоискатель). Возвращаются камере
            // нетронутыми, считаются отдельно (не «пропуск» в «ровно один раз»).
            (ViewfinderPoll::NewFrame(lease), _) if !viewfinder_frame_role(lease.passport()).is_shown() => {
                let role = viewfinder_frame_role(lease.passport());
                self.journal_skipped_frame(lease.passport(), role);
                lease.release_unused();
                match role {
                    ViewfinderFrameRole::Bracket => self.viewfinder.counters_mut().bracket_frames_skipped += 1,
                    ViewfinderFrameRole::FlashStill => self.viewfinder.counters_mut().flash_frames_skipped += 1,
                    ViewfinderFrameRole::Shown => {}
                }
                match painter {
                    ViewfinderPainter::Isp => self.prepare_isp_without_new_frame(now, StreamEvent::Unpresentable),
                    ViewfinderPainter::DebugMosaic => self.prepare_mosaic_redraw(serial),
                }
            }
            (ViewfinderPoll::NewFrame(lease), ViewfinderPainter::Isp) => {
                // Видеопуть снят с взвода (иначе кадры забирают шаги видео): обычный кадр видоискателя без варпа.
                self.video_path.set_current_frame_warp(None);
                self.prepare_isp_new(lease, serial, color_space, display_logical, now)
            }
            (ViewfinderPoll::NewFrame(lease), ViewfinderPainter::DebugMosaic) => self.prepare_mosaic_new(lease, serial),
            (ViewfinderPoll::NoNewFrame, ViewfinderPainter::Isp) => {
                self.prepare_isp_without_new_frame(now, StreamEvent::Quiet)
            }
            (ViewfinderPoll::NoNewFrame, ViewfinderPainter::DebugMosaic) => self.prepare_mosaic_redraw(serial),
            (ViewfinderPoll::StreamInactive, _) => {
                self.forget_inactive_stream();
                // Продукт (ISP) удерживает последний показанный кадр вместо чёрного (решения 110, 113);
                // отладочная мозаика — стенд замера, непрерывности у неё нет.
                let (content, transition) = match painter {
                    ViewfinderPainter::Isp => {
                        let transition = self.plan_recompose_transition(now, StreamEvent::Inactive);
                        (content_of(&transition), Some(transition))
                    }
                    ViewfinderPainter::DebugMosaic => (Content::Black, None),
                };
                Prepared {
                    content,
                    change: FrameChange::Clear,
                    new_lease: None,
                    camera_wait: None,
                    stream_inactive: true,
                    transition,
                }
            }
        }
    }

    // ---- ISP видоискателя ----

    /// Поток камеры ушёл: подсказки, параметры и замеры прежнего потока забываются (следующий кадр — другой поток,
    /// решение 42). Общая часть тика видоискателя и шага видео.
    pub(super) fn forget_inactive_stream(&mut self) {
        // Кадра этого потока, решения которого могли бы изменить ждущие ответы, больше не будет.
        self.answers.forget_waiting();
        self.video_path.abort_stabilizer_queue(&mut self.viewfinder);
        // Опрос неактивного потока повторяется на каждом тике: журналу — только переход «был активен → неактивен».
        let stream_was_active = self.active_stream_passport.is_some();
        self.active_stream_passport = None;
        self.stream_generation = StreamGeneration(self.stream_generation.0.wrapping_add(1));
        if stream_was_active {
            self.journal_stream_went_inactive();
        }
        self.params.forget_stream();
        // Упоры забытого потока чужие: на доске снова «неизвестно».
        self.look_stops.sync(&self.params);
        self.white.forget_stream();
        if let Some(exposure) = self.exposure.as_mut() {
            exposure.forget_stream();
        }
        self.bench.note_stream_inactive();
    }

    /// Тик показа при взведённом видеопути: нового кадра в тике нет (он уже обработан шагом видео), экран —
    /// новейший выход цепочки, удержанный кадр или чёрный по решению непрерывности. Уход потока, замеченный шагом,
    /// доходит сюда событием `Inactive` (удержание начинается здесь, как у обычного видоискателя).
    fn prepare_armed_display(&mut self, now: MonotonicNanos) -> Prepared {
        let stream_inactive = self.take_pending_stream_inactive();
        let event = if stream_inactive {
            StreamEvent::Inactive
        } else {
            StreamEvent::Quiet
        };
        let mut prepared = self.prepare_isp_without_new_frame(now, event);
        prepared.stream_inactive = stream_inactive;
        if stream_inactive {
            prepared.change = FrameChange::Clear;
        }
        prepared
    }

    /// Новый кадр через ISP: параметры → геометрия → импорт и acquire-fence. Сабмит поглотит кадр.
    pub(super) fn prepare_isp_new(
        &mut self,
        lease: RawFrameLease,
        serial: SubmissionSerial,
        color_space: DisplayColorSpace,
        display_logical: ash::vk::Extent2D,
        now: MonotonicNanos,
    ) -> Prepared {
        let gamut = gamut_for_display(color_space);
        // ДО решений белой и AE: этот кадр — первый, который уже мог изменить ждущий ответ видеокарты.
        self.journal_taken_answers(lease.passport());
        // Белая решается до параметров: какая белая идёт в ISP и показывать ли кадр (статистика — расписание AE).
        let plan = self.white.plan_frame(lease.passport());
        self.journal_white_exchange(lease.passport());
        // Наш AE (если включён): остаточная подтяжка этого кадра и его потребность в статистике. Подтяжка входит
        // в параметры кадра, поэтому решается до них.
        let exposure_plan = self
            .exposure
            .as_mut()
            .map(|exposure| exposure.plan_frame(lease.passport()));
        let exposure_gain = exposure_plan.map_or(ExposureGain::UNITY, |exposure_plan| exposure_plan.gain);
        // Статистика кадра: потребители (AE) заявляют потребность, расписание решает. Решаем до параметров, как
        // и остальные планы кадра: период тикает на каждом новом кадре, даже если дальше кадр не дойдёт до ISP.
        let statistics = self.statistics.decide(
            lease.passport(),
            StatisticsNeeds {
                auto_exposure: exposure_plan.map(|exposure_plan| exposure_plan.statistics),
                cover: ColdStartCover::of_presentation(plan.presentation),
            },
        );
        // Журнал автоматики: решения AE и белой этого кадра (расписание статистики уже решено).
        self.journal_automation_frame(frame_identity(&lease), statistics, plan.white);
        let output_profile = self.video_path.active_output_profile(gamut);
        let decision =
            self.params
                .prepare_with_output_profile(lease.passport(), plan.white, exposure_gain, gamut, output_profile);
        self.viewfinder.note_params(&decision);
        self.journal_params_decision(&lease, &decision, plan.white, exposure_gain);
        // Цвет экрана — вход порта (sim-11): под него посчитаны параметры этого кадра.
        let frame = frame_identity(&lease);
        self.viewfinder.journal_mut().note_screen_color(frame, color_space);
        // Упоры считаются в кэше при смене входов; на доску уходят, только если изменились.
        self.look_stops.sync(&self.params);
        if let ParamsOutcome::Unavailable(reason) = &decision.outcome {
            tracing::debug!(target: LOG_TARGET, ?reason, "параметров ISP нет: кадр не показывается");
            self.note_video_frame_not_live(lease.passport());
            lease.release_unused();
            return self.prepare_isp_without_new_frame(now, StreamEvent::Unpresentable);
        }
        // Снимок повторит то, с чем обработан этот кадр (белая и подтяжка `k`, решение 72).
        self.still_feed.note_frame_params(
            lease.passport().sensor_timestamp,
            FrameStillParams {
                stream: std::sync::Arc::clone(&lease.passport().stream),
                white: plan.white,
                gain: exposure_gain,
            },
        );
        let stream = &lease.passport().stream;
        if self
            .active_stream_passport
            .as_ref()
            .is_none_or(|previous| !std::sync::Arc::ptr_eq(previous, stream))
        {
            self.active_stream_passport = Some(std::sync::Arc::clone(stream));
            self.stream_generation = StreamGeneration(self.stream_generation.0.wrapping_add(1));
            self.journal_new_stream_generation(lease.passport(), frame_identity(&lease));
        }
        // Кадрирование — для камеры ЭТОГО кадра (по паспорту его потока), а не «текущей»: кадр старой камеры,
        // ещё идущий через ISP во время переключения, не получает кадрирование новой (нет скачка на кадр).
        let framed = self.settings.crop.framed_for(&stream.camera);
        let screen_geometry = match ViewfinderGeometry::from_crop(
            stream.valid_area,
            &framed.crop,
            stream.sensor_orientation,
        ) {
            Ok(geometry) => geometry,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "геометрия кадра не подходит ISP: кадр возвращён нетронутым");
                self.viewfinder.counters_mut().frames_rejected_geometry += 1;
                self.note_video_frame_not_live(lease.passport());
                lease.release_unused();
                return self.prepare_isp_without_new_frame(now, StreamEvent::Unpresentable);
            }
        };
        let (isp_geometry, preview_plan) = if let Some(spec) = self.video_path.active_chain_spec() {
            let full_sensor = ViewfinderCrop::FULL_SENSOR;
            let full_geometry =
                ViewfinderGeometry::from_crop(stream.valid_area, &full_sensor, stream.sensor_orientation)
                    .unwrap_or(screen_geometry);
            // План кадра выбран при приёме (`FramePlanBook`: широкий или чёткий по зуму) и приехал с кадром через
            // `look-ahead`; кадр, не проходивший приём (заполнитель, отладочный путь), берёт широкий план цепочки.
            let selected = match self
                .frame_plans
                .take_for_emit(u64::try_from(lease.passport().sensor_timestamp.as_nanos()).unwrap_or(0))
            {
                Some(selected) => Ok((selected, PlanOrigin::IngestBook)),
                // Кадр восстановления ложится в сетку соседей; широкий план по спецификации — лишь когда соседей нет.
                None => match self
                    .frame_plans
                    .neighbour_plan(stream.valid_area, stream.sensor_orientation)
                {
                    Some(neighbour) => Ok((neighbour, PlanOrigin::Neighbour)),
                    None => spec.plan_for(stream.valid_area, stream.sensor_orientation).map(|plan| {
                        (
                            SelectedPlan {
                                plan,
                                kind: PlanKind::Wide,
                            },
                            PlanOrigin::ChainDefault,
                        )
                    }),
                },
            };
            match selected {
                Ok((selected, origin)) => {
                    let plan = selected.plan;
                    // Диагностика: какую область сенсора обрабатывает цепочка и каким планом по зуму (широкий или
                    // чёткий, шаг чтения, число переключений).
                    let switches = self.frame_plans.switches();
                    let video_probe = self.viewfinder.video_probe_mut();
                    video_probe.note_processed_area(plan.output_cells.width * 2, plan.output_cells.height * 2);
                    video_probe.note_zoom_plan(VideoZoomPlanDiagnostics {
                        kind: selected.kind,
                        downscale_step: selected.downscale_step(),
                        switches,
                    });
                    // Журнал: план, с которым собирается шаг (тот же факт, что и диагностика выше).
                    let zoom_ratio = zoom_ratio_of(stream.valid_area, screen_geometry.crop);
                    self.journal_zoom_plan(frame_identity(&lease), selected.kind, origin, plan, zoom_ratio);
                    (full_geometry, Some(plan))
                }
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "сетка видео не подходит ISP: кадр возвращён нетронутым");
                    self.viewfinder.counters_mut().frames_rejected_geometry += 1;
                    self.note_video_frame_not_live(lease.passport());
                    lease.release_unused();
                    return self.prepare_isp_without_new_frame(now, StreamEvent::Unpresentable);
                }
            }
        } else if self.settings.mosaic_path == ViewfinderMosaicPath::CleanedMosaic
            && self.settings.preview_scale == ViewfinderPreviewScale::ScreenSize
        {
            match PreviewGridPlan::resolve(
                stream.valid_area,
                &framed.crop,
                stream.sensor_orientation,
                PreviewResolutionPolicy::ScreenSize { display_logical },
            ) {
                Ok(plan) => (screen_geometry, Some(plan)),
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "сетка превью не подходит ISP: кадр возвращён нетронутым");
                    self.viewfinder.counters_mut().frames_rejected_geometry += 1;
                    self.note_video_frame_not_live(lease.passport());
                    lease.release_unused();
                    return self.prepare_isp_without_new_frame(now, StreamEvent::Unpresentable);
                }
            }
        } else {
            (screen_geometry, None)
        };
        match self.import_with_fence(&lease, serial) {
            Ok((source, wait)) => {
                self.stats.camera_frames_imported += 1;
                let identity = frame_identity(&lease);
                let light = frame_light(lease.passport());
                // Плитки статистики покрывают поле плана сетки (у видео оно шире окна зума и разное у широкого и
                // чёткого планов), а видно в кадре окно зума: замер идёт по окну, план на него не влияет.
                let coverage = StatisticsCoverage::of_frame(preview_plan.as_ref(), screen_geometry.crop);
                let exposure = self.exposure_slot_frame(exposure_plan, &lease, coverage);
                // Стенд V4 (если включён) читает тот же кадр в том же сабмите: параметры Menon из тех
                // же входов, нагрузка — по полезной области.
                let headroom =
                    self.bench
                        .prepare_frame(lease.passport(), plan.white, gamut, self.viewfinder.headroom_mut());
                let transition = self.plan_new_frame_transition(&lease, plan, &framed, &screen_geometry, now);
                Prepared {
                    transition: Some(transition),
                    content: Content::IspNew {
                        source,
                        geometry: isp_geometry,
                        preview_plan,
                        identity,
                        light,
                        plan,
                        statistics,
                        exposure,
                        headroom,
                    },
                    change: FrameChange::Consume,
                    new_lease: Some(lease),
                    camera_wait: Some(wait),
                    stream_inactive: false,
                }
            }
            Err(error) => {
                self.stats.camera_frame_failures += 1;
                tracing::warn!(target: LOG_TARGET, %error, "кадр камеры не подготовлен: возвращён нетронутым");
                self.note_video_frame_not_live(lease.passport());
                lease.release_unused();
                self.prepare_isp_without_new_frame(now, StreamEvent::Unpresentable)
            }
        }
    }

    /// Решение непрерывности для нового кадра: поток, готовность цвета (AWB) и яркости (AE), направление камеры.
    fn plan_new_frame_transition(
        &self,
        lease: &RawFrameLease,
        plan: crate::vulkan_backend::camera::white_balance::FramePlan,
        framed: &FramedCrop,
        geometry: &ViewfinderGeometry,
        now: MonotonicNanos,
    ) -> TransitionFrame {
        let passport = lease.passport();
        let facing = self.settings.crop.facing_of(&passport.stream.camera);
        // Вендорский AE (раннера нет): измерять нечего, ждать яркости незачем.
        let exposure = self.exposure.as_ref().map_or(ExposureReadiness::Ready, |runner| {
            runner.reveal_readiness(
                passport,
                self.continuity_config.reveal_exposure,
                self.continuity_config.max_exposure_error_ev,
            )
        });
        let event = StreamEvent::Processed(ProcessedFrame {
            stream: plan.stream,
            color_known: plan.presentation == IspPresentation::Show,
            exposure,
        });
        let picture = PictureMeta {
            stream: plan.stream,
            shown_ratio: framed.shown_ratio,
            mirror: framed.mirror,
            facing,
        };
        let crop = FrameCropReport {
            camera: passport.stream.camera.clone(),
            resolved: geometry.crop,
            framed: *framed,
        };
        self.plan_transition(now, event, Some(picture), Some(crop))
    }

    /// Что слот помнит о кадре для замера AE: поток и факты кадра (выдержка×ISO результата, веса яркости
    /// параметров, кадрирование). `None` — AE выключен или параметров кадра нет (недостижимо после `prepare`).
    fn exposure_slot_frame(
        &self,
        exposure_plan: Option<ExposureFramePlan>,
        lease: &RawFrameLease,
        coverage: StatisticsCoverage,
    ) -> Option<ExposureSlotFrame> {
        let (exposure_plan, params) = (exposure_plan?, self.params.current()?);
        Some(ExposureSlotFrame {
            stream: exposure_plan.stream,
            facts: ExposureFrameFacts::of_frame(lease.passport(), params, coverage),
        })
    }

    /// Нового кадра для ISP нет: перекомпоновка прежнего изображения (или чёрный, если его нет).
    /// Кадр отладочной мозаики, оставшийся на экране после смены рисовальщика, возвращается этим сабмитом.
    fn prepare_isp_without_new_frame(&mut self, now: MonotonicNanos, event: StreamEvent) -> Prepared {
        let change = if self.ledger.displayed().is_some() {
            FrameChange::Clear
        } else {
            FrameChange::Keep
        };
        // Что на экране — решает машина непрерывности: живое изображение, удержанный кадр или чёрный.
        let transition = self.plan_recompose_transition(now, event);
        Prepared {
            content: content_of(&transition),
            change,
            new_lease: None,
            camera_wait: None,
            stream_inactive: false,
            transition: Some(transition),
        }
    }

    // ---- отладочная мозаика (05) ----

    /// Новый кадр отладочной мозаики: он останется на экране до замены.
    fn prepare_mosaic_new(&mut self, lease: RawFrameLease, serial: SubmissionSerial) -> Prepared {
        let prepared = preview_params(lease.passport())
            .map_err(|error| NewFrameError(error.to_string()))
            .and_then(|params| {
                self.import_with_fence(&lease, serial)
                    .map(|(source, wait)| (source, params, wait))
            });
        match prepared {
            Ok((source, params, wait)) => {
                self.stats.camera_frames_imported += 1;
                Prepared {
                    content: Content::Mosaic { source, params },
                    change: FrameChange::Replace,
                    new_lease: Some(lease),
                    camera_wait: Some(wait),
                    stream_inactive: false,
                    transition: None,
                }
            }
            Err(error) => {
                self.stats.camera_frame_failures += 1;
                tracing::warn!(target: LOG_TARGET, %error, "кадр камеры не подготовлен: возвращён нетронутым");
                lease.release_unused();
                self.prepare_mosaic_redraw(serial)
            }
        }
    }

    /// Перерисовка показанного кадра мозаики (или чёрный, если показывать нечего).
    fn prepare_mosaic_redraw(&mut self, serial: SubmissionSerial) -> Prepared {
        let content = match self.ledger.displayed() {
            Some(lease) => match preview_params(lease.passport())
                .map_err(|error| error.to_string())
                .and_then(|params| {
                    self.importer
                        .import_frame(lease, serial)
                        .map(|source| Content::Mosaic { source, params })
                        .map_err(|error| error.to_string())
                }) {
                Ok(content) => content,
                Err(error) => {
                    self.stats.camera_frame_failures += 1;
                    tracing::warn!(target: LOG_TARGET, %error, "перерисовать показанный кадр не удалось: чёрный кадр");
                    Content::Black
                }
            },
            None => Content::Black,
        };
        Prepared {
            content,
            change: FrameChange::Keep,
            new_lease: None,
            camera_wait: None,
            stream_inactive: false,
            transition: None,
        }
    }

    // ---- общее ----

    /// Импорт буфера и семафор ожидания acquire-fence для НОВОГО кадра.
    fn import_with_fence(
        &mut self,
        lease: &RawFrameLease,
        serial: SubmissionSerial,
    ) -> Result<(MosaicSource, WaitSemaphore), NewFrameError> {
        let reimports_before = self.journal_reimports_before_import();
        let imported = self.importer.import_frame(lease, serial);
        self.journal_note_reimports_since(reimports_before);
        let source = imported.map_err(NewFrameError::from)?;
        let fence = lease
            .acquire_fence()
            .map_err(|error| NewFrameError(format!("acquire-fence кадра: {error}")))?;
        let wait = import_wait_fence(&self.context, fence)
            .map_err(|error| NewFrameError(format!("импорт acquire-fence в семафор: {}", error.reason)))?;
        Ok((source, wait))
    }
}

/// Содержимое кадра без нового кадра камеры по решению непрерывности: чёрный или перекомпоновка (живая или
/// удержанная — какая именно, решает `plan` при записи).
fn content_of(transition: &TransitionFrame) -> Content {
    match transition.plan.screen {
        Screen::Black => Content::Black,
        Screen::Live | Screen::Held => Content::Recompose,
    }
}

/// Чей кадр (для привязки статистики AWB).
pub(super) fn frame_identity(lease: &RawFrameLease) -> AwbFrameIdentity {
    let passport = lease.passport();
    AwbFrameIdentity {
        sequence: passport.sequence.0,
        sensor_timestamp_nanos: passport.sensor_timestamp.as_nanos(),
        frame_number: passport.capture.details().map(|details| details.result.frame_number.0),
    }
}

/// При выключенной стабилизации строит 2D-сетку варпа для цифрового зума или приведения меньшего
/// сенсора (напр. фронтального `2304×1728` в `4K`), оставляя `None` только при точном `1:1` центре.
pub(super) fn build_digital_zoom_warp(
    valid_area: PixelRect,
    screen_crop_rect: PixelRect,
    target_extent: ash::vk::Extent2D,
) -> Option<isp_vulkan::video::VideoWarpGrid> {
    let exact_origin_x = valid_area.left + valid_area.size.width.saturating_sub(target_extent.width) / 2;
    let exact_origin_y = valid_area.top + valid_area.size.height.saturating_sub(target_extent.height) / 2;
    let exact_1x1_centered = valid_area.size.width >= target_extent.width
        && valid_area.size.height >= target_extent.height
        && screen_crop_rect.size.width == target_extent.width
        && screen_crop_rect.size.height == target_extent.height
        && screen_crop_rect.left == exact_origin_x
        && screen_crop_rect.top == exact_origin_y;
    if exact_1x1_centered {
        return None;
    }
    let grid = video_stabilization::WarpGrid::from_crop_rect(
        video_stabilization::GridDimensions::default(),
        valid_area,
        screen_crop_rect,
        PixelSize::new(target_extent.width, target_extent.height),
        video_stabilization::RadialDistortion::None,
    );
    match convert_warp_grid(&grid) {
        Ok(converted) => Some(converted),
        Err(error) => {
            tracing::warn!(target: LOG_TARGET, %error, "сетка цифрового зума отклонена, оставляем 1:1");
            None
        }
    }
}

#[cfg(test)]
#[path = "prepare_tests.rs"]
mod tests;
