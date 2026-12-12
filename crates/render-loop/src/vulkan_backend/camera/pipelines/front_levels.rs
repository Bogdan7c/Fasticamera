//! Сводка шейдера «уровней» (flight-recorder 01a, стадия `front_levels`, решение владельца FR22): чёрный, виньетирование,
//! баланс белого. Сводку отдают ОБА прохода, которые эту работу делают: передний проход видоискателя (шумодав
//! выключен) и первый проход слитого шумодава (шумодав включён). Для журнала это одна стадия.
//!
//! # Кто чем владеет
//! * механизм и близнецы шейдеров — `isp-vulkan` (передний проход) и `denoise-vulkan` (шумодав);
//! * ЭТОТ модуль — владелец жизни близнецов внутри одного взвода ([`FrontLevelsChannel`]): когда их строить, не
//!   отказала ли сборка, подошла ли сетка кадру, какой проход записал сводку слота, и единственный приёмник чтения;
//! * решение «нужна ли сводка» принимает журнал (`journal::front_levels`): здесь оно приходит как
//!   [`FrontLevelsRequest`], а в проход уходит уже проверенным [`FrontSummary`].
//!
//! # Инварианты
//! 1. Слой выключен — близнецы НЕ строятся, буферы сводки не создаются, приёмник не выделяется: число пайплайнов то же.
//! 2. Правду «близнецы построены» знает ТОЛЬКО владелец прохода ([`LevelsOwner::has_levels`]), а не флаг канала: шумодав
//!    пересоздаётся посреди взвода (смена размера кадра, снятие видеопамяти), и у нового близнецов нет. Поэтому каждый
//!    кадр с запросом сверяется с владельцем и достраивает недостающее (идемпотентно, у живого владельца это
//!    проверка одного поля). Канал помнит лишь отказ сборки (`BuildFailed` и т. п.): его до конца взвода не повторяем.
//! 3. Журнал только наблюдает: сетку, которую проход отвергнет, проверяет владелец прохода ДО записи, и при отказе кадр
//!    идёт как `Off` — шаг видео и картинка не страдают, причина уходит наверх ([`SummaryFailure`]).
//! 4. Приёмник [`SummaryReadout`] один на оба прохода (в слоте пишет сводку один из них) и выделяется один раз.

use std::time::Instant;

use gpu_vulkan::shader_summary::{SummaryGrid, SummaryReadout};
use isp_vulkan::viewfinder::PreviewGridPlan;
use isp_vulkan::viewfinder::front_pass::summary::{FrontLevelsSummaryError, FrontLevelsSummaryInfo, FrontSummary};

use crate::vulkan_backend::camera::journal::summary_failure::SummaryFailure;

/// Что шаг просит у сводки уровней. Нет варианта стенда замера «сводка в шейдере выключена заголовком»: в продукте он
/// невозможен по типу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend) enum FrontLevelsRequest {
    /// Сводки нет: прежние пайплайны, ничего не пишется и не читается.
    Off,
    /// Сводка с сеткой зон `grid` (видеокарта урежет её до числа рабочих групп).
    Collect(SummaryGrid),
}

/// Какой проход записал сводку слота.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FrontLevelsRoute {
    /// Передний проход видоискателя (шумодав выключен).
    FrontPass,
    /// Первый проход слитого шумодава (шумодав включён).
    DenoisePack,
}

/// Прочитанная сводка уровней слота: описание и ссылка на приёмник со словами.
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) struct ReadyLevels<'readout> {
    pub info: FrontLevelsSummaryInfo,
    pub readout: &'readout SummaryReadout,
}

/// Итог сбора сводки уровней слота. Отказ чтения — отдельный случай, а не «нечего собирать».
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) enum FrontLevelsCollected<'readout> {
    /// В слоте нет ожидающей сводки (кадр без сводки, не отправлен, уже собрана).
    NothingPending,
    /// Сводка прочитана.
    Ready(ReadyLevels<'readout>),
    /// Чтение отказало (ошибка — для текстового лога; в журнал уходит только причина). Ошибка типизирована, а не
    /// строка: отказ повторяется на каждом кадре, и текст не должен собираться заранее.
    Failed(FrontLevelsReadError),
}

/// Почему сводку уровней слота не удалось прочитать.
#[derive(Debug, thiserror::Error)]
pub(in crate::vulkan_backend::camera) enum FrontLevelsReadError {
    /// Слот ждёт сводку, а приёмник не выделен (внутренняя ошибка учёта канала).
    #[error("приёмник сводки уровней не выделен")]
    ReadoutMissing,
    /// Отказ переднего прохода.
    #[error("передний проход: {0}")]
    FrontPass(#[from] isp_vulkan::viewfinder::ViewfinderError),
    /// Отказ первого прохода шумодава.
    #[error("первый проход шумодава: {0}")]
    DenoisePack(#[from] isp_vulkan::quality::QualityError),
}

/// Проход, который умеет сводку уровней: строит близнецы и проверяет сетку той же функцией, что и запись кадра.
pub(in crate::vulkan_backend::camera) trait LevelsOwner {
    /// Есть ли близнецы у ЭТОГО экземпляра прохода прямо сейчас (источник правды: канал свою копию не хранит).
    fn has_levels(&self) -> bool;
    /// Строит близнецы (идемпотентно); причина отказа — словарём журнала.
    fn ensure_levels(&mut self) -> Result<(), SummaryFailure>;
    /// Заранее проверяет сетку для кадра в сетке превью `plan` (ничего не записывает, близнецы не нужны).
    fn check_levels_grid(&self, grid: SummaryGrid, plan: &PreviewGridPlan) -> Result<(), FrontLevelsSummaryError>;
}

impl LevelsOwner for isp_vulkan::viewfinder::ViewfinderFrontPass {
    fn has_levels(&self) -> bool {
        self.has_levels_summary()
    }

    fn ensure_levels(&mut self) -> Result<(), SummaryFailure> {
        self.ensure_levels_summary()
            .map_err(|error| failure_of_viewfinder_error(&error))
    }

    fn check_levels_grid(&self, grid: SummaryGrid, plan: &PreviewGridPlan) -> Result<(), FrontLevelsSummaryError> {
        self.check_levels_summary_grid(grid, plan)
    }
}

impl LevelsOwner for denoise_vulkan::FusedDenoiser {
    fn has_levels(&self) -> bool {
        self.has_raw_levels_summary()
    }

    fn ensure_levels(&mut self) -> Result<(), SummaryFailure> {
        self.ensure_raw_levels_summary()
            .map_err(|error| failure_of_quality_error(&error))
    }

    fn check_levels_grid(&self, grid: SummaryGrid, plan: &PreviewGridPlan) -> Result<(), FrontLevelsSummaryError> {
        Self::check_raw_levels_summary_grid(grid, plan)
    }
}

/// Сводка уровней одного взвода: состояние близнецов обоих проходов, приёмник и учёт «какой проход писал слот».
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct FrontLevelsChannel {
    /// Отказ сборки близнецов переднего прохода в этом взводе (`None` — не отказывала).
    front_build_failure: Option<SummaryFailure>,
    /// То же для первого прохода шумодава.
    denoise_build_failure: Option<SummaryFailure>,
    /// Один приёмник на оба прохода: выделяется при первой успешной сборке близнецов.
    readout: Option<Box<SummaryReadout>>,
    /// Какой проход записал сводку слота ресурсов (`None` — кадр без сводки).
    route_in_slot: Vec<Option<FrontLevelsRoute>>,
    /// Причина, по которой запрос последнего шага пришлось выполнить без сводки (забирает сессия для события).
    pending_failure: Option<SummaryFailure>,
}

impl FrontLevelsChannel {
    /// Новый взвод: прошлые отказы сборки забываются (близнецы у владельцев проходов уже построены или будут
    /// достроены по правде владельца, см. инвариант 2).
    pub(in crate::vulkan_backend::camera) fn begin_arm(&mut self) {
        self.front_build_failure = None;
        self.denoise_build_failure = None;
        self.pending_failure = None;
        self.route_in_slot.fill(None);
    }

    /// Причина последнего отказа, если она ещё не забрана.
    pub(in crate::vulkan_backend::camera) fn take_failure(&mut self) -> Option<SummaryFailure> {
        self.pending_failure.take()
    }

    /// Решает, что кадр делает со сводкой в проходе `route`: сетку проверяет владелец прохода ТОЙ ЖЕ функцией, что
    /// отвергла бы запрос при записи, близнецы строятся один раз за взвод.
    pub(in crate::vulkan_backend::camera) fn resolve(
        &mut self,
        route: FrontLevelsRoute,
        request: FrontLevelsRequest,
        plan: Option<&PreviewGridPlan>,
        owner: &mut impl LevelsOwner,
    ) -> FrontSummary {
        let FrontLevelsRequest::Collect(grid) = request else {
            return FrontSummary::Off;
        };
        // Видеошаг всегда несёт план сетки превью; без него зоны кадра проверить нечем.
        let Some(plan) = plan else {
            self.pending_failure = Some(SummaryFailure::UnsupportedConfig);
            return FrontSummary::Off;
        };
        if let Err(error) = owner.check_levels_grid(grid, plan) {
            // Шаг за шагом, поэтому `debug`: раз за взвод об этом сообщает журнал (событие и предупреждение).
            tracing::debug!(target: "fasticamera::render::video_path", %error, ?route, "сетка зон сводки уровней не годится для кадра: кадр идёт без сводки");
            self.pending_failure = Some(match error {
                FrontLevelsSummaryError::GridTooCoarse { .. } => SummaryFailure::GridTooCoarse,
                _ => SummaryFailure::UnsupportedConfig,
            });
            return FrontSummary::Off;
        }
        match self.ensure_twins(route, owner) {
            Ok(()) => {
                // Единственное выделение приёмника за жизнь канала: чтение кадра дальше память не берёт.
                self.readout.get_or_insert_with(|| Box::new(SummaryReadout::new()));
                FrontSummary::Collect(grid)
            }
            Err(failure) => {
                // Защита в глубину: запрос `Collect` без близнецов (какова бы ни была причина) не доходит до записи,
                // где он провалил бы сам кадр, — кадр идёт как `Off`, причина уходит в журнал.
                self.pending_failure = Some(failure);
                FrontSummary::Off
            }
        }
    }

    /// Гарантирует близнецы прохода `route` у ТЕКУЩЕГО экземпляра владельца: есть — ничего не делает; нет (первый кадр
    /// взвода или владельца пересоздали) — строит. Отказ сборки запоминается до конца взвода (повторных попыток нет).
    fn ensure_twins(&mut self, route: FrontLevelsRoute, owner: &mut impl LevelsOwner) -> Result<(), SummaryFailure> {
        let build_failure = match route {
            FrontLevelsRoute::FrontPass => &mut self.front_build_failure,
            FrontLevelsRoute::DenoisePack => &mut self.denoise_build_failure,
        };
        if let Some(failure) = *build_failure {
            return Err(failure);
        }
        if owner.has_levels() {
            return Ok(());
        }
        let started = Instant::now();
        // Владелец, который «построил» и всё равно не показывает близнецов, — отказ сборки, а не успех.
        let built = owner
            .ensure_levels()
            .and_then(|()| owner.has_levels().then_some(()).ok_or(SummaryFailure::BuildFailed));
        match built {
            Ok(()) => {
                tracing::info!(
                    target: "fasticamera::render::video_path",
                    ?route,
                    build_ms = started.elapsed().as_secs_f64() * 1000.0,
                    "видеошаг: близнецы шейдеров со сводкой уровней построены (слой журнала «Обработка и зум»)"
                );
                Ok(())
            }
            Err(failure) => {
                tracing::warn!(
                    target: "fasticamera::render::video_path",
                    ?route,
                    reason = failure.label(),
                    "видеошаг: близнецы шейдеров со сводкой уровней не построены, кадры идут без сводки"
                );
                *build_failure = Some(failure);
                Err(failure)
            }
        }
    }

    /// Взвод: слой включён — близнецы прохода строятся сейчас, а не на первом кадре записи (на Adreno сборка стоит
    /// сотни миллисекунд). Отказ ждёт первого кадра, которому сводка нужна: он и сообщит причину. Проход, которого на
    /// взводе ещё нет (шумодав и передний проход создаются лениво), достраивается на первом кадре — см. `resolve`.
    pub(in crate::vulkan_backend::camera) fn prebuild(
        &mut self,
        route: FrontLevelsRoute,
        owner: &mut impl LevelsOwner,
    ) {
        if self.ensure_twins(route, owner).is_ok() {
            self.readout.get_or_insert_with(|| Box::new(SummaryReadout::new()));
        }
    }

    /// Проход записал кадр слота: при `Collect` слот ждёт чтения сводки именно от этого прохода.
    pub(in crate::vulkan_backend::camera) fn note_recorded(
        &mut self,
        slot: usize,
        route: FrontLevelsRoute,
        summary: FrontSummary,
    ) {
        if self.route_in_slot.len() <= slot {
            self.route_in_slot.resize(slot + 1, None);
        }
        self.route_in_slot[slot] = matches!(summary, FrontSummary::Collect(_)).then_some(route);
    }

    /// Новая запись в слот отменяет ожидание сводки прошлой записи (какой бы проход её ни писал).
    pub(in crate::vulkan_backend::camera) fn forget_slot(&mut self, slot: usize) {
        if let Some(entry) = self.route_in_slot.get_mut(slot) {
            *entry = None;
        }
    }

    /// Слот собран или кадр не отправлен: ожидание сводки снимается. Возвращает проход, который её писал.
    pub(in crate::vulkan_backend::camera) fn take_route(&mut self, slot: usize) -> Option<FrontLevelsRoute> {
        self.route_in_slot.get_mut(slot).and_then(Option::take)
    }

    /// Приёмник чтения (есть, только если близнецы когда-либо строились).
    pub(in crate::vulkan_backend::camera) fn readout_mut(&mut self) -> Option<&mut SummaryReadout> {
        self.readout.as_deref_mut()
    }
}

/// Запрос сводки одного кадра вместе с каналом, который его исполняет: так проход шумодава получает всё нужное одним
/// аргументом, не зная устройства канала.
pub(in crate::vulkan_backend::camera) struct LevelsHook<'channel> {
    /// Что просит шаг.
    pub request: FrontLevelsRequest,
    /// Канал взвода.
    pub channel: &'channel mut FrontLevelsChannel,
}

/// Ошибка сборки близнецов → причина: «такой конфигурации нет» отделена от «не собралось».
pub(in crate::vulkan_backend::camera) fn failure_of_viewfinder_error(
    error: &isp_vulkan::viewfinder::ViewfinderError,
) -> SummaryFailure {
    match error {
        isp_vulkan::viewfinder::ViewfinderError::InvalidConfig { .. } => SummaryFailure::UnsupportedConfig,
        _ => SummaryFailure::BuildFailed,
    }
}

/// То же для ошибок шумодава.
pub(in crate::vulkan_backend::camera) fn failure_of_quality_error(
    error: &isp_vulkan::quality::QualityError,
) -> SummaryFailure {
    match error {
        isp_vulkan::quality::QualityError::InvalidConfig { .. } => SummaryFailure::UnsupportedConfig,
        _ => SummaryFailure::BuildFailed,
    }
}

impl super::CameraPipelines {
    /// Взвод: см. `MosaicPathState::arm_front_levels`.
    pub(in crate::vulkan_backend::camera) fn arm_front_levels(&mut self, request: FrontLevelsRequest) {
        self.mosaic_path.arm_front_levels(request);
    }

    /// Тестовый шов: снимает живой шумодав посреди взвода, как смена размера кадра или снятие видеопамяти.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn retire_viewfinder_denoiser_for_tests(&mut self) {
        self.mosaic_path.retire_denoiser_for_tests();
    }

    /// Причина, по которой запрос сводки уровней пришлось выполнить без сводки (раз за причину).
    pub(in crate::vulkan_backend::camera) fn take_front_levels_failure(&mut self) -> Option<SummaryFailure> {
        self.mosaic_path.take_front_levels_failure()
    }

    /// Сводка уровней слота после fence (не ждёт).
    pub(in crate::vulkan_backend::camera) fn collect_front_levels(&mut self, slot: usize) -> FrontLevelsCollected<'_> {
        self.mosaic_path.collect_front_levels(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> SummaryGrid {
        SummaryGrid::square(4).expect("сетка 4×4")
    }

    /// Проход, который нельзя трогать: запрос `Off` и кадр без плана не должны доходить до владельца.
    struct UntouchableOwner;

    impl LevelsOwner for UntouchableOwner {
        fn has_levels(&self) -> bool {
            panic!("наличие близнецов не должно проверяться")
        }

        fn ensure_levels(&mut self) -> Result<(), SummaryFailure> {
            panic!("близнецы не должны строиться")
        }

        fn check_levels_grid(&self, _: SummaryGrid, _: &PreviewGridPlan) -> Result<(), FrontLevelsSummaryError> {
            panic!("проверка сетки не должна вызываться")
        }
    }

    #[test]
    fn an_off_request_builds_nothing_checks_nothing_and_reports_nothing() {
        let mut channel = FrontLevelsChannel::default();
        let summary = channel.resolve(
            FrontLevelsRoute::FrontPass,
            FrontLevelsRequest::Off,
            None,
            &mut UntouchableOwner,
        );
        assert_eq!(summary, FrontSummary::Off);
        assert!(channel.take_failure().is_none());
        assert!(channel.readout_mut().is_none(), "приёмник не выделен");
    }

    #[test]
    fn a_collect_request_without_a_preview_plan_runs_off_and_names_the_reason() {
        let mut channel = FrontLevelsChannel::default();
        let summary = channel.resolve(
            FrontLevelsRoute::DenoisePack,
            FrontLevelsRequest::Collect(grid()),
            None,
            &mut UntouchableOwner,
        );
        assert_eq!(summary, FrontSummary::Off);
        assert_eq!(channel.take_failure(), Some(SummaryFailure::UnsupportedConfig));
    }

    #[test]
    fn a_slot_remembers_which_pass_wrote_its_summary_until_it_is_taken() {
        let mut channel = FrontLevelsChannel::default();
        channel.note_recorded(2, FrontLevelsRoute::DenoisePack, FrontSummary::Collect(grid()));
        channel.note_recorded(1, FrontLevelsRoute::FrontPass, FrontSummary::Off);
        assert_eq!(channel.take_route(1), None, "кадр без сводки — читать нечего");
        assert_eq!(channel.take_route(2), Some(FrontLevelsRoute::DenoisePack));
        assert_eq!(channel.take_route(2), None, "ожидание снимается одним чтением");
        assert_eq!(channel.take_route(9), None, "слот вне учёта — тоже ничего");
    }

    #[test]
    fn begin_arm_forgets_failures_and_waiting_slots() {
        let mut channel = FrontLevelsChannel::default();
        channel.note_recorded(0, FrontLevelsRoute::FrontPass, FrontSummary::Collect(grid()));
        channel.pending_failure = Some(SummaryFailure::BuildFailed);
        channel.begin_arm();
        assert_eq!(channel.take_route(0), None);
        assert!(channel.take_failure().is_none());
    }

    /// План сетки превью настоящего видеошага (4096×3072, экран 1080×1440): для сетки 4×4 «слишком крупной» не бывает.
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

    /// Проход с близнецами, которые можно «потерять» (как пересозданный шумодав) и сломать сборку.
    #[derive(Default)]
    struct FakeOwner {
        twins_built: bool,
        builds: u32,
        build_result: Option<SummaryFailure>,
        /// Сборка «удалась», но близнецов у владельца всё равно нет.
        build_claims_success_without_twins: bool,
    }

    impl LevelsOwner for FakeOwner {
        fn has_levels(&self) -> bool {
            self.twins_built
        }

        fn ensure_levels(&mut self) -> Result<(), SummaryFailure> {
            self.builds += 1;
            match self.build_result {
                Some(failure) => Err(failure),
                None => {
                    self.twins_built = !self.build_claims_success_without_twins;
                    Ok(())
                }
            }
        }

        fn check_levels_grid(&self, _: SummaryGrid, _: &PreviewGridPlan) -> Result<(), FrontLevelsSummaryError> {
            Ok(())
        }
    }

    fn collect(channel: &mut FrontLevelsChannel, owner: &mut FakeOwner) -> FrontSummary {
        channel.resolve(
            FrontLevelsRoute::DenoisePack,
            FrontLevelsRequest::Collect(grid()),
            Some(&video_plan()),
            owner,
        )
    }

    #[test]
    fn a_recreated_owner_gets_its_twins_rebuilt_instead_of_failing_the_step() {
        let mut channel = FrontLevelsChannel::default();
        let mut denoiser = FakeOwner::default();
        assert_eq!(collect(&mut channel, &mut denoiser), FrontSummary::Collect(grid()));
        assert_eq!(collect(&mut channel, &mut denoiser), FrontSummary::Collect(grid()));
        assert_eq!(denoiser.builds, 1, "у живого владельца близнецы строятся один раз");

        // Шумодав пересоздан посреди взвода: у нового близнецов нет, а канал взвод не менялся.
        let mut recreated = FakeOwner::default();
        assert_eq!(
            collect(&mut channel, &mut recreated),
            FrontSummary::Collect(grid()),
            "кадр на новом шумодаве снова со сводкой"
        );
        assert_eq!(recreated.builds, 1, "близнецы нового владельца достроены");
        assert!(channel.take_failure().is_none(), "пересоздание не отказ сводки");
    }

    #[test]
    fn a_genuine_build_failure_is_sticky_for_the_arm_and_forgotten_by_the_next_arm() {
        let mut channel = FrontLevelsChannel::default();
        let mut owner = FakeOwner {
            build_result: Some(SummaryFailure::BuildFailed),
            ..FakeOwner::default()
        };
        assert_eq!(collect(&mut channel, &mut owner), FrontSummary::Off);
        assert_eq!(channel.take_failure(), Some(SummaryFailure::BuildFailed));
        assert_eq!(collect(&mut channel, &mut owner), FrontSummary::Off);
        assert_eq!(
            channel.take_failure(),
            Some(SummaryFailure::BuildFailed),
            "причина повторяется"
        );
        assert_eq!(owner.builds, 1, "повторных попыток сборки в том же взводе нет");

        channel.begin_arm();
        owner.build_result = None;
        assert_eq!(collect(&mut channel, &mut owner), FrontSummary::Collect(grid()));
        assert_eq!(owner.builds, 2, "новый взвод пробует снова");
    }

    #[test]
    fn a_collect_request_whose_twins_are_missing_after_a_build_degrades_to_off() {
        let mut channel = FrontLevelsChannel::default();
        let mut owner = FakeOwner {
            build_claims_success_without_twins: true,
            ..FakeOwner::default()
        };
        assert_eq!(
            collect(&mut channel, &mut owner),
            FrontSummary::Off,
            "без близнецов запись не просим"
        );
        assert_eq!(channel.take_failure(), Some(SummaryFailure::BuildFailed));
    }
}
