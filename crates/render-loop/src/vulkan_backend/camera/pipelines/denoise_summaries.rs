//! Сводки стадий шумодава и копия плиток совмещения для журнала (flight-recorder 04, слой «Denoise & Motion»).
//!
//! Продолжение прецедента `front_levels` (01a): журнал решает «просить ли», а ЭТОТ модуль — владелец жизни близнецов
//! внутри одного взвода: когда их строить, не отказала ли сборка, подошла ли сетка кадру, и единственный набор
//! приёмников чтения. Сами близнецы, буферы и чтение — `denoise-vulkan` (`FusedDenoiser`).
//!
//! # Инварианты
//! 1. Слой выключен — близнецы НЕ строятся, приёмники не выделяются, копия плиток не просится: число пайплайнов и
//!    команд то же, что без журнала (E13).
//! 2. Правду «близнецы построены» знает ТОЛЬКО владелец ([`DenoiseSummaryOwner::has_twins`]), а не флаг канала:
//!    шумодав пересоздаётся посреди взвода (смена размера кадра, снятие видеопамяти), и у нового близнецов нет.
//!    Каждый кадр с запросом сверяется с владельцем и достраивает недостающее; канал помнит лишь отказ сборки.
//! 3. Журнал только наблюдает (E10): сетку, которую шумодав отвергнет при записи, проверяет владелец ДО записи, и
//!    при отказе кадр идёт как `Off`; причина уходит наверх ([`SummaryFailure`]).
//! 4. Приёмники [`DenoiseSummaryReadouts`] выделяются один раз за жизнь канала (при первой удачной сборке близнецов).

use std::time::Instant;

use denoise_vulkan::{
    DenoiseSummaryCollect, DenoiseSummaryError, DenoiseSummaryReadouts, DenoiseSummaryRequest, FusedDenoiser,
};
use gpu_vulkan::shader_summary::SummaryGrid;
use isp_vulkan::viewfinder::PreviewGridPlan;

use super::front_levels::failure_of_quality_error;
use crate::vulkan_backend::camera::journal::summary_failure::SummaryFailure;

/// Просит ли журнал на этом шаге копию результатов плиток совмещения (FR33: «как есть», без сводки по зонам).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::vulkan_backend) enum TileCopyRequest {
    /// Копии нет: ни команды копирования, ни буфера, ни чтения.
    #[default]
    Off,
    /// Результат каждой плитки Лукаса–Канаде копируется для журнала.
    Copy,
}

/// Всё, что журнал просит у шумодава на шаге видео сверх картинки: сводки стадий и плитки совмещения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend) struct DenoiseJournalRequest {
    /// Сводки стадий шумодава (слой `denoise`).
    pub summaries: DenoiseSummaryRequest,
    /// Копия плиток совмещения (слой `denoise`).
    pub tiles: TileCopyRequest,
}

impl DenoiseJournalRequest {
    /// Журнал ничего не просит: прежний путь кадра.
    pub(in crate::vulkan_backend) const OFF: Self = Self {
        summaries: DenoiseSummaryRequest::Off,
        tiles: TileCopyRequest::Off,
    };
}

/// Итог сбора сводок стадий шумодава слота. Отказ чтения — отдельный случай, а не «нечего собирать».
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) enum DenoiseSummariesCollected<'readouts> {
    /// В слоте нет ожидающих сводок (кадр без сводок, шумодав пересоздан, уже собрано).
    NothingPending,
    /// Сводки прочитаны (какие стадии шли — в `collect`).
    Ready(ReadyDenoiseSummaries<'readouts>),
    /// Чтение отказало (ошибка — для текстового лога; в журнал уходит только причина).
    Failed(DenoiseSummaryReadError),
}

/// Прочитанные сводки слота: итог по стадиям и приёмники со словами.
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) struct ReadyDenoiseSummaries<'readouts> {
    pub collect: DenoiseSummaryCollect,
    pub readouts: &'readouts DenoiseSummaryReadouts,
}

/// Почему сводки шумодава слота не удалось прочитать.
#[derive(Debug, thiserror::Error)]
pub(in crate::vulkan_backend::camera) enum DenoiseSummaryReadError {
    /// Слот ждёт сводки, а приёмники не выделены (внутренняя ошибка учёта канала).
    #[error("приёмники сводок шумодава не выделены")]
    ReadoutsMissing,
    /// Отказ шумодава при чтении.
    #[error("шумодав: {0}")]
    Denoiser(#[from] isp_vulkan::quality::QualityError),
}

/// Шумодав, который умеет сводки стадий: строит близнецы и проверяет сетку той же функцией, что и запись кадра.
pub(in crate::vulkan_backend::camera) trait DenoiseSummaryOwner {
    /// Есть ли близнецы у ЭТОГО экземпляра шумодава прямо сейчас (источник правды: канал свою копию не хранит).
    fn has_twins(&self) -> bool;
    /// Строит близнецы (идемпотентно); причина отказа — словарём журнала.
    fn ensure_twins(&mut self) -> Result<(), SummaryFailure>;
    /// Заранее проверяет сетку для кадра в сетке превью `plan` (ничего не записывает, близнецы не нужны).
    fn check_grid(&self, grid: SummaryGrid, plan: &PreviewGridPlan) -> Result<(), DenoiseSummaryError>;
}

impl DenoiseSummaryOwner for FusedDenoiser {
    fn has_twins(&self) -> bool {
        self.has_denoise_summaries()
    }

    fn ensure_twins(&mut self) -> Result<(), SummaryFailure> {
        self.ensure_denoise_summaries()
            .map_err(|error| failure_of_quality_error(&error))
    }

    fn check_grid(&self, grid: SummaryGrid, plan: &PreviewGridPlan) -> Result<(), DenoiseSummaryError> {
        // Те же `active_cells`, что у записи кадра: выход сетки превью (`resolve_preview_plan`).
        Self::check_denoise_summary_grid(grid, (plan.output_cells.width, plan.output_cells.height))
    }
}

/// Сводки шумодава одного взвода: отказ сборки, приёмники и причина последнего кадра без сводок.
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct DenoiseSummaryChannel {
    /// Отказ сборки близнецов в этом взводе (`None` — не отказывала). Повторных попыток в том же взводе нет.
    build_failure: Option<SummaryFailure>,
    /// Приёмники чтения: выделяются при первой удачной сборке близнецов.
    readouts: Option<Box<DenoiseSummaryReadouts>>,
    /// Причина, по которой запрос последнего шага пришлось выполнить без сводок (забирает сессия для события).
    pending_failure: Option<SummaryFailure>,
}

impl DenoiseSummaryChannel {
    /// Новый взвод: прошлый отказ сборки забывается (близнецы у шумодава уже построены или будут достроены по правде
    /// владельца, см. инвариант 2).
    pub(in crate::vulkan_backend::camera) fn begin_arm(&mut self) {
        self.build_failure = None;
        self.pending_failure = None;
    }

    /// Причина последнего отказа, если она ещё не забрана.
    pub(in crate::vulkan_backend::camera) fn take_failure(&mut self) -> Option<SummaryFailure> {
        self.pending_failure.take()
    }

    /// Решает, что кадр делает со сводками шумодава `owner`. Вызывать ПОСЛЕ того, как шумодав получил слои и пресет
    /// кадра: выборка истории (от неё зависит покрытие близнецов) меняется вместе с пресетом.
    pub(in crate::vulkan_backend::camera) fn resolve(
        &mut self,
        request: DenoiseSummaryRequest,
        plan: Option<&PreviewGridPlan>,
        owner: &mut impl DenoiseSummaryOwner,
    ) -> DenoiseSummaryRequest {
        let DenoiseSummaryRequest::Collect(grid) = request else {
            return DenoiseSummaryRequest::Off;
        };
        // Видеошаг всегда несёт план сетки превью; без него зоны кадра проверить нечем.
        let Some(plan) = plan else {
            self.pending_failure = Some(SummaryFailure::UnsupportedConfig);
            return DenoiseSummaryRequest::Off;
        };
        if let Err(error) = owner.check_grid(grid, plan) {
            // Шаг за шагом, поэтому `debug`: раз за взвод об этом сообщает журнал (событие и предупреждение).
            tracing::debug!(target: "fasticamera::render::video_path", %error, "сетка зон сводок шумодава не годится для кадра: кадр идёт без сводок");
            self.pending_failure = Some(match error {
                DenoiseSummaryError::GridTooCoarse { .. } => SummaryFailure::GridTooCoarse,
                _ => SummaryFailure::UnsupportedConfig,
            });
            return DenoiseSummaryRequest::Off;
        }
        match self.ensure_twins(owner) {
            Ok(()) => {
                // Единственное выделение приёмников за жизнь канала: чтение кадра дальше память не берёт.
                self.readouts
                    .get_or_insert_with(|| Box::new(DenoiseSummaryReadouts::new()));
                DenoiseSummaryRequest::Collect(grid)
            }
            Err(failure) => {
                // Защита в глубину: запрос `Collect` без близнецов (какова бы ни была причина) не доходит до записи,
                // где он провалил бы сам кадр, — кадр идёт как `Off`, причина уходит в журнал.
                self.pending_failure = Some(failure);
                DenoiseSummaryRequest::Off
            }
        }
    }

    /// Гарантирует близнецы у ТЕКУЩЕГО экземпляра шумодава: есть — ничего не делает; нет (первый кадр взвода или
    /// шумодав пересоздали) — строит. Отказ сборки запоминается до конца взвода.
    fn ensure_twins(&mut self, owner: &mut impl DenoiseSummaryOwner) -> Result<(), SummaryFailure> {
        if let Some(failure) = self.build_failure {
            return Err(failure);
        }
        if owner.has_twins() {
            return Ok(());
        }
        let started = Instant::now();
        // Владелец, который «построил» и всё равно не показывает близнецов, — отказ сборки, а не успех.
        let built = owner
            .ensure_twins()
            .and_then(|()| owner.has_twins().then_some(()).ok_or(SummaryFailure::BuildFailed));
        match built {
            Ok(()) => {
                tracing::info!(
                    target: "fasticamera::render::video_path",
                    build_ms = started.elapsed().as_secs_f64() * 1000.0,
                    "видеошаг: близнецы шейдеров со сводками шумодава построены (слой журнала «Denoise & Motion»)"
                );
                Ok(())
            }
            Err(failure) => {
                tracing::warn!(
                    target: "fasticamera::render::video_path",
                    reason = failure.label(),
                    "видеошаг: близнецы шейдеров со сводками шумодава не построены, кадры идут без сводок"
                );
                self.build_failure = Some(failure);
                Err(failure)
            }
        }
    }

    /// Взвод: слой включён — близнецы строятся сейчас, а не на первом кадре записи (на Adreno сборка стоит десятки
    /// миллисекунд). Отказ ждёт первого кадра, которому сводка нужна: он и сообщит причину.
    pub(in crate::vulkan_backend::camera) fn prebuild(&mut self, owner: &mut impl DenoiseSummaryOwner) {
        if self.ensure_twins(owner).is_ok() {
            self.readouts
                .get_or_insert_with(|| Box::new(DenoiseSummaryReadouts::new()));
        }
    }

    /// Приёмники чтения (есть, только если близнецы когда-либо строились).
    pub(in crate::vulkan_backend::camera) fn readouts_mut(&mut self) -> Option<&mut DenoiseSummaryReadouts> {
        self.readouts.as_deref_mut()
    }

    /// Приёмники для чтения результата (после [`Self::readouts_mut`]).
    pub(in crate::vulkan_backend::camera) fn readouts(&self) -> Option<&DenoiseSummaryReadouts> {
        self.readouts.as_deref()
    }
}

/// Запрос журнала вместе с каналом, который его исполняет: проход шумодава получает всё нужное одним аргументом, не
/// зная устройства канала.
pub(in crate::vulkan_backend::camera) struct DenoiseJournalHook<'channel> {
    /// Что просит шаг.
    pub request: DenoiseJournalRequest,
    /// Канал взвода.
    pub channel: &'channel mut DenoiseSummaryChannel,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> SummaryGrid {
        SummaryGrid::square(4).expect("сетка 4×4")
    }

    /// Шумодав, который нельзя трогать: запрос `Off` и кадр без плана не должны доходить до владельца.
    struct UntouchableOwner;

    impl DenoiseSummaryOwner for UntouchableOwner {
        fn has_twins(&self) -> bool {
            panic!("наличие близнецов не должно проверяться")
        }

        fn ensure_twins(&mut self) -> Result<(), SummaryFailure> {
            panic!("близнецы не должны строиться")
        }

        fn check_grid(&self, _: SummaryGrid, _: &PreviewGridPlan) -> Result<(), DenoiseSummaryError> {
            panic!("проверка сетки не должна вызываться")
        }
    }

    /// Шумодав с близнецами, которые можно «потерять» (как пересозданный) и сломать сборку.
    #[derive(Default)]
    struct FakeOwner {
        twins_built: bool,
        builds: u32,
        build_result: Option<SummaryFailure>,
        /// Сборка «удалась», но близнецов у владельца всё равно нет.
        build_claims_success_without_twins: bool,
        /// Сетка слишком крупна для кадра.
        grid_too_coarse: bool,
    }

    impl DenoiseSummaryOwner for FakeOwner {
        fn has_twins(&self) -> bool {
            self.twins_built
        }

        fn ensure_twins(&mut self) -> Result<(), SummaryFailure> {
            self.builds += 1;
            match self.build_result {
                Some(failure) => Err(failure),
                None => {
                    self.twins_built = !self.build_claims_success_without_twins;
                    Ok(())
                }
            }
        }

        fn check_grid(&self, grid: SummaryGrid, _: &PreviewGridPlan) -> Result<(), DenoiseSummaryError> {
            if self.grid_too_coarse {
                Err(DenoiseSummaryError::GridTooCoarse {
                    stage: denoise_vulkan::DenoiseSummaryStage::Temporal,
                    columns: grid.columns(),
                    rows: grid.rows(),
                    width: 1,
                    height: 1,
                    zone_cells: u64::MAX,
                })
            } else {
                Ok(())
            }
        }
    }

    /// План сетки превью настоящего видеошага (4096×3072, экран 1080×1440).
    fn video_plan() -> PreviewGridPlan {
        use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
        use camera_contract::viewfinder_crop::ViewfinderCrop;
        use isp_vulkan::viewfinder::PreviewResolutionPolicy;
        let valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 3072),
        };
        PreviewGridPlan::resolve(
            valid,
            &ViewfinderCrop::FULL_SENSOR,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::ScreenSize {
                display_logical: ash::vk::Extent2D {
                    width: 1080,
                    height: 1440,
                },
            },
        )
        .expect("план сетки превью")
    }

    fn collect(channel: &mut DenoiseSummaryChannel, owner: &mut FakeOwner) -> DenoiseSummaryRequest {
        channel.resolve(DenoiseSummaryRequest::Collect(grid()), Some(&video_plan()), owner)
    }

    #[test]
    fn an_off_request_builds_nothing_checks_nothing_and_reports_nothing() {
        let mut channel = DenoiseSummaryChannel::default();
        let request = channel.resolve(DenoiseSummaryRequest::Off, None, &mut UntouchableOwner);
        assert_eq!(request, DenoiseSummaryRequest::Off);
        assert!(channel.take_failure().is_none());
        assert!(channel.readouts_mut().is_none(), "приёмники не выделены");
    }

    #[test]
    fn a_collect_request_without_a_preview_plan_runs_off_and_names_the_reason() {
        let mut channel = DenoiseSummaryChannel::default();
        let request = channel.resolve(DenoiseSummaryRequest::Collect(grid()), None, &mut UntouchableOwner);
        assert_eq!(request, DenoiseSummaryRequest::Off);
        assert_eq!(channel.take_failure(), Some(SummaryFailure::UnsupportedConfig));
    }

    #[test]
    fn a_grid_too_coarse_for_the_frame_runs_off_without_building_twins() {
        let mut channel = DenoiseSummaryChannel::default();
        let mut owner = FakeOwner {
            grid_too_coarse: true,
            ..FakeOwner::default()
        };
        assert_eq!(collect(&mut channel, &mut owner), DenoiseSummaryRequest::Off);
        assert_eq!(channel.take_failure(), Some(SummaryFailure::GridTooCoarse));
        assert_eq!(owner.builds, 0, "сетку проверяют до сборки близнецов");
        assert!(channel.readouts_mut().is_none());
    }

    #[test]
    fn a_recreated_owner_gets_its_twins_rebuilt_instead_of_failing_the_step() {
        let mut channel = DenoiseSummaryChannel::default();
        let mut denoiser = FakeOwner::default();
        assert_eq!(
            collect(&mut channel, &mut denoiser),
            DenoiseSummaryRequest::Collect(grid())
        );
        assert_eq!(
            collect(&mut channel, &mut denoiser),
            DenoiseSummaryRequest::Collect(grid())
        );
        assert_eq!(denoiser.builds, 1, "у живого владельца близнецы строятся один раз");
        assert!(channel.readouts_mut().is_some(), "приёмники выделены при первой сборке");

        // Шумодав пересоздан посреди взвода: у нового близнецов нет, а канал взвод не менял.
        let mut recreated = FakeOwner::default();
        assert_eq!(
            collect(&mut channel, &mut recreated),
            DenoiseSummaryRequest::Collect(grid()),
            "кадр на новом шумодаве снова со сводками"
        );
        assert_eq!(recreated.builds, 1, "близнецы нового владельца достроены");
        assert!(channel.take_failure().is_none(), "пересоздание не отказ сводок");
    }

    #[test]
    fn a_genuine_build_failure_is_sticky_for_the_arm_and_forgotten_by_the_next_arm() {
        let mut channel = DenoiseSummaryChannel::default();
        let mut owner = FakeOwner {
            build_result: Some(SummaryFailure::BuildFailed),
            ..FakeOwner::default()
        };
        assert_eq!(collect(&mut channel, &mut owner), DenoiseSummaryRequest::Off);
        assert_eq!(channel.take_failure(), Some(SummaryFailure::BuildFailed));
        assert_eq!(collect(&mut channel, &mut owner), DenoiseSummaryRequest::Off);
        assert_eq!(
            channel.take_failure(),
            Some(SummaryFailure::BuildFailed),
            "причина повторяется"
        );
        assert_eq!(owner.builds, 1, "повторных попыток сборки в том же взводе нет");

        channel.begin_arm();
        owner.build_result = None;
        assert_eq!(
            collect(&mut channel, &mut owner),
            DenoiseSummaryRequest::Collect(grid())
        );
        assert_eq!(owner.builds, 2, "новый взвод пробует снова");
    }

    #[test]
    fn a_collect_request_whose_twins_are_missing_after_a_build_degrades_to_off() {
        let mut channel = DenoiseSummaryChannel::default();
        let mut owner = FakeOwner {
            build_claims_success_without_twins: true,
            ..FakeOwner::default()
        };
        assert_eq!(
            collect(&mut channel, &mut owner),
            DenoiseSummaryRequest::Off,
            "без близнецов запись не просим"
        );
        assert_eq!(channel.take_failure(), Some(SummaryFailure::BuildFailed));
    }

    #[test]
    fn prebuild_builds_the_twins_and_the_readouts_once_and_a_failed_prebuild_waits_for_the_first_frame() {
        let mut channel = DenoiseSummaryChannel::default();
        let mut owner = FakeOwner::default();
        channel.prebuild(&mut owner);
        channel.prebuild(&mut owner);
        assert_eq!(owner.builds, 1, "взвод строит один раз");
        assert!(channel.readouts().is_some());

        let mut failing_channel = DenoiseSummaryChannel::default();
        let mut failing = FakeOwner {
            build_result: Some(SummaryFailure::UnsupportedConfig),
            ..FakeOwner::default()
        };
        failing_channel.prebuild(&mut failing);
        assert!(failing_channel.readouts().is_none(), "приёмники без близнецов не нужны");
        assert!(
            failing_channel.take_failure().is_none(),
            "взвод сам отказ не называет: его назовёт первый кадр, которому сводка нужна"
        );
        assert_eq!(
            collect(&mut failing_channel, &mut failing),
            DenoiseSummaryRequest::Off,
            "и называет"
        );
        assert_eq!(failing_channel.take_failure(), Some(SummaryFailure::UnsupportedConfig));
    }
}
