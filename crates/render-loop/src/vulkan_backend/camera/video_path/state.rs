//! Владелец состояния видеопути (D1 §2): снят с взвода / взведён / запись, и всё, что живёт с этими фазами.
//!
//! # Инварианты
//! * Пока путь снят с взвода, нет ни одного объекта видеоцепочки, кодера и шагов: обычный видоискатель.
//! * Взведённый путь владеет кадрами камеры: их забирает шаг видео (каждый кадр — свой сабмит), тик показа
//!   кадры не опрашивает, а компонует новейший выход цепочки.
//! * Спецификация заперта, пока подключён кодер: перевзвод в записи — отказ, а не перенастройка.
//! * `View Assist` — свойство экрана, а не цепочки: живёт в контроллере в любой фазе и заново применяется при
//!   каждом взводе (и бэкендом — после пересоздания рисовальщика камеры).

use std::sync::Arc;

use camera_contract::ids::LensFacing;
use gpu_vulkan::context::GpuContext;
use isp_model::image::DisplayGamut;
use isp_model::output::OutputProfile;
use isp_vulkan::video::VideoWarpGrid;
use raw_frame_stream::{RawFrameLease, ViewfinderPacing};
use shell_contract::time_source::SharedTimeSource;
use video_stabilization::VideoOrientationHint;

use super::encoder::EncoderSession;
use super::encoder_attach::EncoderAttachSlot;
use super::encoder_feed::FeedFrame;
use super::look_ahead_discard::not_owed_to_any_file;
use super::pending_still::{PendingStill, PendingStillStep, StillIntake, intake};
use super::shown_frame_keeper::ShownFrameKeeper;
use super::step_ring::{StepRing, StepRingRetirement};
use super::switches::VideoPathSwitches;
use super::teardown::{StepQuiesce, TeardownStage};
use crate::viewfinder::{
    ActiveWarpGridSlot, AwbFrameIdentity, VideoArmSpec, VideoHorizonFacts, VideoProbeColorMode,
    VideoProbeCommandOutcome, VideoStillRequest, VideoViewAssistMode,
};
use crate::vulkan_backend::camera::gpu_done_wake::GpuDoneWake;
use crate::vulkan_backend::camera::pipelines::CameraPipelines;
use crate::vulkan_backend::camera::pipelines::video_chain::VideoChainSpec;
use crate::vulkan_backend::camera::video_color_view::output_profile_for_video_mode;
use crate::vulkan_backend::camera::video_stabilization::{
    LiveOrientationOutcome, StabilizeIngest, StabilizerDiagnosticsSnapshot, StabilizerFrameMeta, VideoStabilizerRuntime,
};
use crate::vulkan_backend::camera::video_still::{StillAbortCause, VideoStillCapturer};
use crate::vulkan_backend::camera::viewfinder_stats::ViewfinderStats;

/// Сколько последних меток выходов цепочки помнит контроллер: 256 кадров = ~4,2 с при 60 к/с, с запасом на самое
/// долгое построение цели кодера на служебном потоке (0,1-0,9 с на телефоне); иначе `gap_frames` был бы занижен.
const RECENT_OUTPUTS_CAPACITY: usize = 256;

/// Взведённый видеопуть: спецификация, цепочка, стабилизатор, шаги и (в записи) кодер.
pub(in crate::vulkan_backend::camera) struct ArmedPath {
    /// Спецификация взвода.
    pub spec: VideoArmSpec,
    /// Спецификация единой видеоцепочки (`None` — отладочный путь 06a).
    pub chain_spec: Option<VideoChainSpec>,
    /// Живая стабилизация с look-ahead.
    pub stabilizer: Option<VideoStabilizerRuntime>,
    /// Кольцо шагов видео.
    pub steps: StepRing,
    /// Политика видоискателя до взвода (возвращается при снятии).
    pub restore_pacing: ViewfinderPacing,
    /// Подключённый кодер (`None` — превью без записи).
    pub encoder: Option<EncoderSession>,
    /// Кодер дописал стоп и ждёт простоя шагов, чтобы закрыться (без блокировки потока рендера, FixB2 #14).
    pub encoder_close: Option<StepQuiesce>,
    /// Идёт снятие взвода по команде `Disarm`: двигается на пробуждениях потока, ни на чём не спит.
    pub teardown: Option<TeardownStage>,
    /// Копия последнего показанного кадра: из неё идут заполнители скрытых экраном кадров (FixB2 #13).
    pub shown_frame: ShownFrameKeeper,
}

impl ArmedPath {
    /// Слот для следующего шага видео: по кругу, но слот с неиспользованным резервом картинки кодера идёт первым
    /// (картинку, однажды полученную у swapchain, возвращать нельзя: её обязан записать шаг этого слота).
    pub fn try_next_step_slot(&self) -> Result<Option<super::step_ring::StepSlot>, gpu_vulkan::error::GpuError> {
        let reserved_lane = self.encoder.as_ref().and_then(EncoderSession::reserved_lane);
        self.steps.try_next_free_honoring_reserve(reserved_lane)
    }

    /// Пока кодер закрывается или путь снимается, новые шаги видео не отправляются: кольцу шагов нужно освободиться.
    pub fn blocks_new_steps(&self) -> bool {
        self.encoder_close.is_some() || self.teardown.is_some_and(TeardownStage::blocks_new_steps)
    }

    /// ЕДИНСТВЕННЫЙ выход кодера из взведённого пути (штатный стоп, снятие взвода, закрытие сессии с потерей кодера).
    /// Вместе с кодером уходит заморозка ориентации: она снимается, а поворот телефона, пришедший за время записи,
    /// применяется (его последнее значение). Ориентация спецификации следует за стабилизатором, чтобы повторный
    /// `Arm` с тем же «верхом» не пересобирал цепочку. Диагностика стабилизатора публикуется здесь же.
    pub fn take_encoder(&mut self, stats: &mut ViewfinderStats) -> Option<EncoderSession> {
        let encoder = self.encoder.take()?;
        if let Some(stabilizer) = self.stabilizer.as_mut() {
            stabilizer.release_orientation_after_recording();
            self.spec = self.spec.with_orientation_hint(stabilizer.orientation());
            stats.video_probe_mut().note_stabilizer(stabilizer.diagnostics());
        }
        Some(encoder)
    }

    /// Новая ориентация телефона во взведённом пути без пересборки. `None` — стабилизатора нет (ориентации нечего
    /// менять). Применённая (не отложенная) ориентация записывается и в спецификацию.
    pub fn set_live_orientation(
        &mut self,
        orientation: VideoOrientationHint,
        stats: &mut ViewfinderStats,
    ) -> Option<LiveOrientationOutcome> {
        let stabilizer = self.stabilizer.as_mut()?;
        let outcome = stabilizer.set_live_orientation(orientation);
        if outcome != LiveOrientationOutcome::DeferredWhileRecording {
            self.spec = self.spec.with_orientation_hint(orientation);
        }
        stats.video_probe_mut().note_stabilizer(stabilizer.diagnostics());
        Some(outcome)
    }

    /// Подключение кодера: «верх» стабилизатора замораживается ориентацией файла (без стабилизатора — ничего).
    pub fn freeze_orientation_for_recording(
        &mut self,
        file_orientation: VideoOrientationHint,
        stats: &mut ViewfinderStats,
    ) {
        if let Some(stabilizer) = self.stabilizer.as_mut() {
            stabilizer.freeze_orientation_for_recording(file_orientation);
            self.spec = self.spec.with_orientation_hint(file_orientation);
            stats.video_probe_mut().note_stabilizer(stabilizer.diagnostics());
        }
    }
}

/// Входы стабилизации ТЕКУЩЕГО кадра шага: сетка варпа и факты о горизонте живут вместе, потому что принадлежат одному
/// кадру и сбрасываются одновременно (кадр без стабилизатора не имеет ни того, ни другого).
#[derive(Default)]
struct CurrentFrameStabilization {
    warp_grid: Option<VideoWarpGrid>,
    horizon: Option<VideoHorizonFacts>,
}

/// Контроллер видеопути внутри `CameraSession`.
#[derive(Default)]
pub(in crate::vulkan_backend::camera) struct VideoPathController {
    armed: Option<ArmedPath>,
    view_assist: VideoViewAssistMode,
    active_warp_slot: ActiveWarpGridSlot,
    current_frame: CurrentFrameStabilization,
    still_capturer: Option<VideoStillCapturer>,
    /// Фото, ждущее полного кадра цепочки (заказ полного кадра следующему шагу; см. `pending_still`).
    pending_still: Option<PendingStill>,
    last_identity: Option<AwbFrameIdentity>,
    /// Метки сенсора последних выходов цепочки (для учёта выходов, ушедших до подключения кодера).
    recent_outputs: std::collections::VecDeque<i64>,
    /// Поток камеры ушёл (переворот): до первого кадра нового потока.
    stream_inactive: bool,
    /// Выходная картинка цепочки (до записи следующего шага) — кадр, который показал экран. `false` после кадра,
    /// который экран спрятал (чёрный, удержание): его картинку нельзя класть в файл ни как заполнитель, ни как дубль.
    previous_output_visible: bool,
    /// Переключатели A/B (конфиг потока): задаются при создании сессии показа, дальше только читаются.
    switches: VideoPathSwitches,
    /// Подключение кодера в полёте и очередь его итогов (цель строится на служебном потоке).
    encoder_attach: EncoderAttachSlot,
    /// Сколько шагов видео принято очередью GPU за жизнь сессии (монотонный счётчик; измеритель берёт разность
    /// на пробуждение, поэтому счётчик окном замера не сбрасывается).
    steps_submitted_total: u64,
    /// Тестовый шов (feature `fault-injection`): ближайшее снятие видеопути считает, что GPU не освободился, хотя
    /// он свободен. Так детерминированно проходится ветка «ожидание простоя не удалось», которую на ПК-стенде не вызвать.
    #[cfg(feature = "fault-injection")]
    gpu_busy_at_next_take_down: bool,
}

impl VideoPathController {
    /// Контроллер с заданными переключателями A/B (умолчание — продуктовое поведение).
    pub(in crate::vulkan_backend::camera) fn with_switches(switches: VideoPathSwitches) -> Self {
        Self {
            switches,
            ..Self::default()
        }
    }

    /// Взводит одноразовый шов: ближайшее снятие считает GPU занятым (см. поле `gpu_busy_at_next_take_down`).
    #[cfg(feature = "fault-injection")]
    pub(in crate::vulkan_backend) fn inject_gpu_busy_at_next_take_down(&mut self) {
        self.gpu_busy_at_next_take_down = true;
    }

    /// Срабатывает ли шов «GPU занят при снятии»; сработавший шов снимается. Без feature `fault-injection` — всегда `false`.
    pub(in crate::vulkan_backend::camera) fn take_injected_gpu_busy_at_take_down(&mut self) -> bool {
        #[cfg(feature = "fault-injection")]
        {
            std::mem::take(&mut self.gpu_busy_at_next_take_down)
        }
        #[cfg(not(feature = "fault-injection"))]
        {
            false
        }
    }

    /// Шаг принят очередью GPU (зовёт сессия камеры в момент принятого сабмита).
    pub(in crate::vulkan_backend::camera) fn note_step_submitted(&mut self) {
        self.steps_submitted_total += 1;
    }

    /// Сколько шагов принято очередью GPU с начала жизни сессии.
    pub(in crate::vulkan_backend::camera) fn steps_submitted_total(&self) -> u64 {
        self.steps_submitted_total
    }

    /// Действующие переключатели A/B.
    pub(in crate::vulkan_backend::camera) fn switches(&self) -> VideoPathSwitches {
        self.switches
    }

    /// Взведён ли путь (кадры камеры принадлежат шагам видео).
    pub(in crate::vulkan_backend::camera) fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    /// Взведённый путь.
    pub(in crate::vulkan_backend::camera) fn armed(&self) -> Option<&ArmedPath> {
        self.armed.as_ref()
    }

    /// Метка сенсора (нс) кадра, который стабилизатор выдаст на выход следующим (`None` — стабилизации нет или окно
    /// look-ahead пусто). Видеошаг спрашивает это перед записью дубля кадра фронталки.
    pub(in crate::vulkan_backend::camera) fn next_stabilized_output_timestamp_ns(&self) -> Option<i64> {
        self.armed
            .as_ref()?
            .stabilizer
            .as_ref()?
            .next_output_sensor_timestamp_ns()
    }

    /// Взведённый путь для изменения.
    pub(in crate::vulkan_backend::camera) fn armed_mut(&mut self) -> Option<&mut ArmedPath> {
        self.armed.as_mut()
    }

    /// Ставит взведённый путь (прежний должен быть снят вызывающим).
    pub(in crate::vulkan_backend::camera) fn install(&mut self, armed: ArmedPath, stats: &mut ViewfinderStats) {
        self.current_frame = CurrentFrameStabilization::default();
        self.stream_inactive = false;
        self.previous_output_visible = false;
        let snapshot = armed.stabilizer.as_ref().map_or_else(
            StabilizerDiagnosticsSnapshot::default,
            VideoStabilizerRuntime::diagnostics,
        );
        stats.video_probe_mut().note_stabilizer(snapshot);
        self.armed = Some(armed);
    }

    /// Забирает взведённый путь (снятие взвода). Подключение кодера в полёте принадлежит этому пути и отменяется с ним.
    pub(in crate::vulkan_backend::camera) fn take_armed(&mut self) -> Option<ArmedPath> {
        self.current_frame = CurrentFrameStabilization::default();
        self.stream_inactive = false;
        self.encoder_attach.cancel();
        self.armed.take()
    }

    /// Подключение кодера в полёте (читать/менять через намерения слота).
    pub(in crate::vulkan_backend::camera) fn encoder_attach_mut(&mut self) -> &mut EncoderAttachSlot {
        &mut self.encoder_attach
    }

    /// Идёт ли подключение кодера на служебном потоке.
    pub(in crate::vulkan_backend::camera) fn is_encoder_attach_in_flight(&self) -> bool {
        self.encoder_attach.is_in_flight()
    }

    /// Выходная картинка цепочки сейчас — кадр, который показал экран (из неё можно писать дубль и заполнитель).
    pub(in crate::vulkan_backend::camera) fn previous_output_visible(&self) -> bool {
        self.previous_output_visible
    }

    /// Шаг записал выход цепочки: `visible` — экран показал этот кадр (а не спрятал).
    pub(in crate::vulkan_backend::camera) fn note_output_visibility(&mut self, visible: bool) {
        self.previous_output_visible = visible;
    }

    /// Идёт ли запись (кодер подключён).
    pub(in crate::vulkan_backend::camera) fn is_recording(&self) -> bool {
        self.armed.as_ref().is_some_and(|armed| armed.encoder.is_some())
    }

    /// Кодер для изменения.
    pub(in crate::vulkan_backend::camera) fn encoder_mut(&mut self) -> Option<&mut EncoderSession> {
        self.armed.as_mut().and_then(|armed| armed.encoder.as_mut())
    }

    /// Спецификация единой видеоцепочки взвода.
    pub(in crate::vulkan_backend::camera) fn active_chain_spec(&self) -> Option<VideoChainSpec> {
        self.armed.as_ref().and_then(|armed| armed.chain_spec)
    }

    /// Профиль выхода `IspParams` / `VideoFastIsp`: цвет — из спецификации взвода (а не из кодера), поэтому
    /// превью до записи и файл совпадают; вне единой цепочки — экран.
    pub(in crate::vulkan_backend::camera) fn active_output_profile(
        &self,
        display_gamut: DisplayGamut,
    ) -> OutputProfile {
        output_profile_for_video_mode(self.chain_color_mode(), display_gamut)
    }

    /// Цветовой режим кадра, который пишет взведённая цепочка; `None` — цепочки нет.
    pub(in crate::vulkan_backend::camera) fn chain_color_mode(&self) -> Option<VideoProbeColorMode> {
        self.armed
            .as_ref()
            .filter(|armed| armed.chain_spec.is_some())
            .map(|armed| armed.spec.color_mode)
    }

    /// Режим `View Assist`, действующий в любой фазе.
    pub(in crate::vulkan_backend::camera) fn view_assist(&self) -> VideoViewAssistMode {
        self.view_assist
    }

    /// Запоминает режим `View Assist` (применение к экрану — у вызывающего).
    pub(in crate::vulkan_backend::camera) fn set_view_assist(
        &mut self,
        mode: VideoViewAssistMode,
        stats: &mut ViewfinderStats,
    ) {
        self.view_assist = mode;
        stats.video_probe_mut().note_view_assist(mode);
    }

    /// Ящик активной сетки варпа (для тап-фокуса).
    pub(in crate::vulkan_backend::camera) fn set_active_warp_slot(&mut self, slot: ActiveWarpGridSlot) {
        self.active_warp_slot = slot;
    }

    /// Ящик активной сетки варпа.
    pub(in crate::vulkan_backend::camera) fn active_warp_slot(&self) -> &ActiveWarpGridSlot {
        &self.active_warp_slot
    }

    /// Включена ли стабилизация во взведённом пути.
    pub(in crate::vulkan_backend::camera) fn is_stabilizer_active(&self) -> bool {
        self.armed.as_ref().is_some_and(|armed| armed.stabilizer.is_some())
    }

    /// Кадр в look-ahead стабилизатора; без стабилизатора — сразу готов.
    pub(in crate::vulkan_backend::camera) fn ingest_for_stabilization(
        &mut self,
        lease: RawFrameLease,
        meta: &StabilizerFrameMeta,
        stats: &mut ViewfinderStats,
    ) -> StabilizeIngest<RawFrameLease> {
        let Some(stabilizer) = self.armed.as_mut().and_then(|armed| armed.stabilizer.as_mut()) else {
            return StabilizeIngest::Ready {
                lease,
                warp_grid: None,
                horizon: None,
            };
        };
        let ingested = stabilizer.ingest_frame(lease, meta, None);
        stats.video_probe_mut().note_stabilizer(stabilizer.diagnostics());
        ingested
    }

    /// Сбрасывает look-ahead (поток ушёл): удержанные лизинги возвращаются камере, а каждый сброшенный кадр назван в
    /// журнале (`frame_discarded`, причина `stream_ended`). Потерей файла считаются только кадры, которые файлу причитались.
    pub(in crate::vulkan_backend::camera) fn abort_stabilizer_queue(&mut self, stats: &mut ViewfinderStats) {
        self.current_frame = CurrentFrameStabilization::default();
        let Some(stabilizer) = self.armed.as_mut().and_then(|armed| armed.stabilizer.as_mut()) else {
            return;
        };
        let released = stabilizer.abort_and_release();
        stats.video_probe_mut().note_stabilizer(stabilizer.diagnostics());
        // Кадры look-ahead, сброшенные уходом потока, никогда не станут выходами: это выброс, а не «ещё в пути».
        self.name_stream_ended_look_ahead(released, stats);
    }

    /// Синхронизирует кольцо гироскопа стабилизатора с кольцом шумодава.
    pub(in crate::vulkan_backend::camera) fn sync_stabilizer_gyro_ring(
        &mut self,
        ring: Option<std::sync::Arc<shell_contract::motion::MotionRing>>,
    ) {
        if let Some(stabilizer) = self.armed.as_mut().and_then(|armed| armed.stabilizer.as_mut()) {
            stabilizer.sync_gyro_ring(ring);
        }
    }

    /// Кадр, который сейчас пишется, идёт БЕЗ стабилизатора: сетка варпа (например, цифровой зум) и ни одного факта о
    /// горизонте. `None` — кадр без варпа (или сброс после записи шага).
    pub(in crate::vulkan_backend::camera) fn set_current_frame_warp(&mut self, grid: Option<VideoWarpGrid>) {
        self.current_frame = CurrentFrameStabilization {
            warp_grid: grid,
            horizon: None,
        };
    }

    /// Кадр, который сейчас пишется, обработан стабилизатором: его сетка и факты о горизонте.
    pub(in crate::vulkan_backend::camera) fn set_current_frame_stabilized(
        &mut self,
        grid: Option<VideoWarpGrid>,
        horizon: Option<VideoHorizonFacts>,
    ) {
        self.current_frame = CurrentFrameStabilization {
            warp_grid: grid,
            horizon,
        };
    }

    /// Сетка варпа кадра, который сейчас пишется.
    pub(in crate::vulkan_backend::camera) fn current_frame_warp(&self) -> Option<&VideoWarpGrid> {
        self.current_frame.warp_grid.as_ref()
    }

    /// Факты о горизонте кадра, который сейчас пишется (`None` — стабилизатор кадр не обработал).
    pub(in crate::vulkan_backend::camera) fn current_frame_horizon(&self) -> Option<VideoHorizonFacts> {
        self.current_frame.horizon
    }

    /// Поток камеры ушёл во время взвода (переворот): начинается окно заполнителя записи.
    pub(in crate::vulkan_backend::camera) fn note_stream_inactive(&mut self, now_mono_ns: i64) {
        self.stream_inactive = true;
        if let Some(encoder) = self.encoder_mut() {
            encoder.note_stream_inactive(now_mono_ns);
        }
    }

    /// Пришёл кадр потока: окно ухода потока закрыто.
    pub(in crate::vulkan_backend::camera) fn note_stream_active(&mut self) {
        self.stream_inactive = false;
    }

    /// Открыто ли окно заполнителя переворота: поток ушёл, живой кадр новой камеры ещё не записан в файл. Окно
    /// переживает приход первого кадра (за look-ahead стабилизатора кадр ещё не выход), иначе в метках файла
    /// остаётся дыра.
    pub(in crate::vulkan_backend::camera) fn is_filler_window_open(&self) -> bool {
        self.armed
            .as_ref()
            .and_then(|armed| armed.encoder.as_ref())
            .is_some_and(|encoder| encoder.feed().filler_open())
    }

    /// Поток ушёл во время паузы, паузу сняли: открывает окно заполнителя (см. `EncoderFeed::open_filler_after_pause`).
    pub(in crate::vulkan_backend::camera) fn open_filler_after_pause(&mut self, now_mono_ns: i64) {
        if let Some(encoder) = self.encoder_mut() {
            encoder.feed_mut().open_filler_after_pause(now_mono_ns);
        }
    }

    /// Ждёт ли заполнитель перехода метку первого кадра новой камеры: окно открыто, граница ещё не объявлена.
    pub(in crate::vulkan_backend::camera) fn filler_awaits_first_live_frame(&self) -> bool {
        self.armed
            .as_ref()
            .and_then(|armed| armed.encoder.as_ref())
            .is_some_and(|encoder| encoder.feed().filler_awaits_first_live_frame())
    }

    /// Пришёл первый кадр новой камеры: заполнитель дописывает слоты строго раньше его метки. `true` — граница
    /// объявлена сейчас.
    pub(in crate::vulkan_backend::camera) fn announce_first_live_frame(&mut self, frame: FeedFrame) -> bool {
        self.encoder_mut()
            .is_some_and(|encoder| encoder.feed_mut().announce_first_live_frame(frame))
    }

    /// Поток камеры сейчас отсутствует (для размытия PiP при перевороте).
    pub(in crate::vulkan_backend::camera) fn is_stream_inactive(&self) -> bool {
        self.stream_inactive
    }

    /// Идентичность последнего живого кадра видеоцепочки (метаданные видеофото).
    pub(in crate::vulkan_backend::camera) fn note_live_identity(&mut self, identity: AwbFrameIdentity) {
        self.last_identity = Some(identity);
        if self.recent_outputs.len() >= RECENT_OUTPUTS_CAPACITY {
            self.recent_outputs.pop_front();
        }
        self.recent_outputs.push_back(identity.sensor_timestamp_nanos);
    }

    /// Выходы цепочки, ушедшие до подключения кодера: самая новая метка сенсора и число выходов с меткой
    /// `>= requested_start_ns` (они в файл попасть не могли: превью без записи).
    pub(in crate::vulkan_backend::camera) fn outputs_before_attach(
        &self,
        requested_start_ns: i64,
    ) -> (Option<i64>, u64) {
        let newest = self.recent_outputs.back().copied();
        let gap = self
            .recent_outputs
            .iter()
            .filter(|&&sensor_ts| sensor_ts >= requested_start_ns)
            .count();
        (newest, u64::try_from(gap).unwrap_or(u64::MAX))
    }

    /// Неблокирующее видеофото из активной видеоцепочки. Каждый исход — ответ в канал запроса (кадр или отказ с
    /// причиной): тихо запрос не пропадает ни на одной ветке.
    pub(in crate::vulkan_backend::camera) fn capture_video_still(
        &mut self,
        context: &GpuContext,
        time: &SharedTimeSource,
        pipelines: &CameraPipelines,
        completion: &GpuDoneWake,
        request: VideoStillRequest,
    ) -> VideoProbeCommandOutcome {
        if self.still_capturer.is_none() {
            match VideoStillCapturer::new(context, Arc::clone(time)) {
                Ok(capturer) => self.still_capturer = Some(capturer),
                Err(reason) => {
                    let _ = request.responder.send(Err(reason.clone()));
                    return VideoProbeCommandOutcome::Rejected { reason };
                }
            }
        }
        let Some(capturer) = self.still_capturer.as_mut() else {
            let reason = "захватчик видеофото недоступен".to_owned();
            let _ = request.responder.send(Err(reason.clone()));
            return VideoProbeCommandOutcome::Rejected { reason };
        };
        match intake(pipelines.video_applied_preview_scale(), pipelines.video_live_pictures()) {
            StillIntake::StartNow => capturer.start_capture(pipelines, self.last_identity, completion, request),
            StillIntake::WaitForFullFrame { full_serial_at_request } => {
                if self.pending_still.is_some() {
                    let reason = "предыдущее фото во время записи ещё ждёт полного кадра цепочки".to_owned();
                    let _ = request.responder.send(Err(reason.clone()));
                    return VideoProbeCommandOutcome::Rejected { reason };
                }
                self.pending_still = Some(PendingStill::new(request, full_serial_at_request));
                VideoProbeCommandOutcome::Applied
            }
        }
    }

    /// Ждёт ли фото полного кадра: пока да, следующий шаг видео идёт с переносом и пишет полную картинку.
    pub(in crate::vulkan_backend::camera) fn photo_waits_for_full_frame(&self) -> bool {
        self.pending_still.is_some()
    }

    /// Двигает ждущее фото: запускает съёмку, когда полный кадр записан после заказа, или отвечает отказом по сроку.
    /// Зовётся на каждом пробуждении потока рендера, где есть цепочка (шаги видео, тик показа).
    pub(in crate::vulkan_backend::camera) fn advance_pending_still(
        &mut self,
        pipelines: &CameraPipelines,
        completion: &GpuDoneWake,
        now: std::time::Instant,
    ) {
        let Some(pending) = self.pending_still.take() else {
            return;
        };
        match pending.advance(
            pipelines.video_live_pictures(),
            now,
            crate::viewfinder::VIDEO_STILL_REPLY_DEADLINE,
        ) {
            PendingStillStep::KeepWaiting(pending) => self.pending_still = Some(pending),
            PendingStillStep::Refuse { request, reason } => {
                let _ = request.responder.send(Err(reason));
            }
            PendingStillStep::Start(request) => {
                let Some(capturer) = self.still_capturer.as_mut() else {
                    let _ = request.responder.send(Err("захватчик видеофото недоступен".to_owned()));
                    return;
                };
                // Исход старта (кадр или отказ) уходит в канал запроса: тут он уже не нужен.
                let _outcome = capturer.start_capture(pipelines, self.last_identity, completion, request);
            }
        }
    }

    /// Опрос незавершённой работы видеофото. Зовётся на каждом пробуждении потока рендера (шаги видео, тик показа,
    /// снятие взвода), независимо от того, пришёл ли новый кадр камеры или освободился ли слот кольца.
    pub(in crate::vulkan_backend::camera) fn poll_still(&mut self) {
        if let Some(capturer) = self.still_capturer.as_mut() {
            capturer.poll();
        }
    }

    /// Видеофото ещё читает выход цепочки на GPU: цепочку-источник уничтожать рано. Хвост HEIF на рабочем потоке
    /// цепочку не читает и снятию не мешает.
    pub(in crate::vulkan_backend::camera) fn still_reads_chain_output(&self) -> bool {
        self.still_capturer
            .as_ref()
            .is_some_and(VideoStillCapturer::reads_video_chain_output)
    }

    /// Закрывает захватчик видеофото: задание в полёте получает типизированный отказ `cause`, ресурсы отпускаются.
    pub(in crate::vulkan_backend::camera) fn shutdown_still(&mut self, gpu_idle: bool, cause: StillAbortCause) {
        // Ждущее фото не переживает цепочку: оно получает отказ, а не молчание (`Drop` ответа тоже ответил бы).
        if let Some(pending) = self.pending_still.take() {
            let _ = pending.into_request().responder.send(Err(cause.reason().to_owned()));
        }
        if let Some(capturer) = self.still_capturer.take() {
            capturer.shutdown(gpu_idle, cause);
        }
    }

    /// Ждёт завершения шагов видео (закрытие сессии). Без взвода — шагов нет.
    pub(in crate::vulkan_backend::camera) fn wait_steps_idle(&self) -> bool {
        self.armed
            .as_ref()
            .is_none_or(|armed| armed.steps.drain(super::step_ring::STEP_DRAIN_TIMEOUT))
    }

    /// Закрытие сессии: кодер, стабилизатор и видеофото отпускаются; политика видоискателя возвращается.
    /// `gpu_idle` — GPU закончил все сабмиты (иначе объекты GPU намеренно оставляются в учтённой утечке).
    pub(in crate::vulkan_backend::camera) fn shutdown(
        mut self,
        gpu_idle: bool,
        frames: &raw_frame_stream::ViewfinderFrames,
        stats: &mut ViewfinderStats,
    ) {
        self.shutdown_still(gpu_idle, StillAbortCause::SessionClosed);
        let Some(mut armed) = self.armed.take() else {
            return;
        };
        if let Some(encoder) = armed.take_encoder(stats) {
            // Закрытие сессии с подключённым кодером — не стоп: рисовальщик пересоздан (или surface ушла), файл
            // оборван. Потеря фиксируется отдельно от обычного отсоединения, чтобы приложение не приняло её за стоп.
            let last_written_sensor_ts_ns = encoder.feed().last_written_sensor_ts_ns();
            encoder.close(gpu_idle, stats);
            stats
                .video_probe_mut()
                .note_encoder_lost(crate::viewfinder::EncoderLoss {
                    cause: crate::viewfinder::EncoderLossCause::PainterRebuilt,
                    last_written_sensor_ts_ns,
                });
            stats
                .video_probe_mut()
                .note_encoder_detached(crate::viewfinder::VideoPathPhase::Disarmed);
        }
        if let Some(mut stabilizer) = armed.stabilizer.take() {
            // Кодер уже закрыт: файлу эти кадры не причитаются, но имя у каждого есть.
            let released = stabilizer.abort_and_release();
            stats.video_probe_mut().note_lookahead_discarded(
                &not_owed_to_any_file(released),
                frame_journal::record::FrameDiscardCause::PathClosed,
            );
        }
        let _switch = frames.set_pacing(armed.restore_pacing);
        stats.video_probe_mut().note_disarmed();
        // Кольцо шагов ещё может быть занято GPU: уничтожать его пул и fence можно только на простое.
        if armed.steps.retire(gpu_idle) == StepRingRetirement::LeakedBecauseGpuBusy {
            stats.video_probe_mut().note_step_ring_leaked();
        }
    }

    /// ЕДИНСТВЕННЫЙ запасной ответ о стороне камеры, когда каталога объективов нет (стенды без каталога, фиксированное
    /// кадрирование). Литерал `"1"` — наблюдение за телефоном владельца, а не знание о других телефонах: у них
    /// фронталка может быть любой, поэтому при наличии каталога пользуются им (`CameraSession::facing_of_camera`).
    pub(in crate::vulkan_backend::camera) fn fallback_facing(camera_id: &str) -> LensFacing {
        if camera_id == "1" {
            LensFacing::Front
        } else {
            LensFacing::Back
        }
    }
}
