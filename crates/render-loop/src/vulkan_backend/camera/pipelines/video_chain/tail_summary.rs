//! Сводка шейдера видео-хвоста на стороне видеоцепочки (flight-recorder 01a, стадия `video_tail`).
//!
//! # Кто чем владеет
//! * механизм сводки (двойники пайплайнов, буферы по слотам, учёт ожидающих сводок) — `isp_vulkan::video`;
//! * ЭТОТ модуль — владелец жизни двойников внутри одного взвода видеоцепочки ([`TailSummaryChannel`]): когда их
//!   строить, строились ли они, не отказала ли сборка, и единственный приёмник прочитанной сводки;
//! * решение «нужна ли сводка этому кадру» принимает не он, а журнал (`journal::summary`): здесь оно приходит как
//!   [`TailSummaryRequest`], а возвращается уже проверенным («двойники готовы» или «сводки не будет»).
//!
//! # Инварианты
//! 1. Слой выключен — двойники НЕ строятся, буферы сводки НЕ создаются, приёмник не выделяется: число пайплайнов
//!    и память цепочки те же, что без журнала.
//! 2. Двойники строятся один раз за взвод: при взводе (если слой уже включён) или лениво на первом шаге, которому
//!    сводка нужна (слой включили при взведённой цепочке вне записи). Правду «двойники построены» знает `VideoFastIsp`
//!    (`has_tail_summary`), а не флаг канала: флаг мог бы пережить своего владельца. Отказ сборки запоминается до конца
//!    взвода — каждый шаг заново не пробует. Отвергнутая сетка тоже запоминается: проверка отказа строит текст ошибки,
//!    а на горячем пути аллокаций на отказах быть не должно.
//! 3. Журнал только наблюдает: отказ сводки никогда не отказывает шагу — шаг идёт как `Off`, причина уходит наверх.
//! 4. Приёмник [`SummaryReadout`] выделяется один раз вместе с двойниками; чтение кадра память не выделяет.

use std::time::Instant;

use gpu_vulkan::shader_summary::{SummaryGrid, SummaryReadout};
use isp_vulkan::quality::QualityError;
use isp_vulkan::video::{TailSummary, TailSummaryInfo};

use super::VideoChainController;
use crate::vulkan_backend::camera::journal::summary_failure::SummaryFailure;
use crate::vulkan_backend::camera::pipelines::CameraPipelines;

/// Что шаг просит у сводки хвоста. В отличие от `isp_vulkan::video::TailSummary` здесь нет варианта стенда замера
/// «сводка в шейдере выключена заголовком»: в продукте он невозможен по типу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend) enum TailSummaryRequest {
    /// Сводки нет: прежние пайплайны, ничего не пишется и не читается.
    Off,
    /// Сводка с сеткой зон `grid` (видеокарта урежет её до числа рабочих групп).
    Collect(SummaryGrid),
}

impl TailSummaryRequest {
    /// Запрос в словах механизма `isp-vulkan`.
    pub(super) fn for_isp(self) -> TailSummary {
        match self {
            Self::Off => TailSummary::Off,
            Self::Collect(grid) => TailSummary::Collect(grid),
        }
    }
}

/// Отказ `ensure_tail_summary`: «такой конфигурации нет» отделён от «не собралось».
fn failure_of_build_error(error: &QualityError) -> SummaryFailure {
    match error {
        QualityError::InvalidConfig { .. } => SummaryFailure::UnsupportedConfig,
        _ => SummaryFailure::BuildFailed,
    }
}

/// Итог подготовки шага к сводке: проверенный запрос и, если сводка запрошена, но недоступна, причина.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct TailSummaryDecision {
    /// Что шагу делать со сводкой на самом деле (при отказе — `Off`).
    pub request: TailSummaryRequest,
    /// Сводку просили, но двойников нет (причина). Повторяется на каждом шаге взвода — «один раз» делает журнал.
    pub unavailable: Option<SummaryFailure>,
}

impl TailSummaryDecision {
    const OFF: Self = Self {
        request: TailSummaryRequest::Off,
        unavailable: None,
    };

    /// Сводку просили, но её не будет по причине `failure`: шаг идёт без неё.
    const fn unavailable(failure: SummaryFailure) -> Self {
        Self {
            request: TailSummaryRequest::Off,
            unavailable: Some(failure),
        }
    }
}

/// Прочитанная сводка слота: описание и ссылка на приёмник со словами (живёт, пока не прочитана следующая).
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) struct ReadySummary<'readout> {
    /// Карта зон, вариант хвоста и единица.
    pub info: TailSummaryInfo,
    /// Слова зон «зона за зоной».
    pub readout: &'readout SummaryReadout,
}

/// Итог сбора сводки слота. Отказ чтения — отдельный случай, а не «нечего собирать».
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) enum TailSummaryCollected<'readout> {
    /// В слоте нет ожидающей сводки (кадр без сводки, не отправлен, уже собрана, двойников нет).
    NothingPending,
    /// Сводка прочитана.
    Ready(ReadySummary<'readout>),
    /// Чтение сводки отказало.
    Failed(QualityError),
}

/// Сводка хвоста одного взвода видеоцепочки (живёт и умирает вместе с `ActiveVideoChain`).
#[derive(Debug, Default)]
pub(super) struct TailSummaryChannel {
    /// Отказ сборки двойников в этом взводе (`None` — не отказывала): до конца взвода не пробуем.
    build_failure: Option<SummaryFailure>,
    /// Единственный приёмник взвода: выделяется при первой успешной подготовке, чтение кадра память не берёт.
    readout: Option<Box<SummaryReadout>>,
    /// Последняя сетка, которую кадр цепочки отверг (`GridTooCoarse`): повторный запрос той же сетки отвечает без
    /// повторной проверки (размер кадра цепочки на взвод не меняется).
    rejected_grid: Option<SummaryGrid>,
}

impl VideoChainController {
    /// Готовит шаг к сводке: при `Collect` строит двойники, если их ещё нет (взвод или первый шаг, которому
    /// сводка нужна). Нет активной цепочки или `Off` — ничего не строится.
    pub(in crate::vulkan_backend::camera) fn prepare_tail_summary(
        &mut self,
        wish: TailSummaryRequest,
    ) -> TailSummaryDecision {
        let Some(active) = self.active.as_mut() else {
            return TailSummaryDecision::OFF;
        };
        let TailSummaryRequest::Collect(grid) = wish else {
            return TailSummaryDecision::OFF;
        };
        let channel = &mut active.tail_summary;
        // Журнал только наблюдает: запрос, который запись кадра отвергла бы (и тем провалила бы сам кадр), до записи
        // проверяется той же проверкой `isp-vulkan`, и при отказе шаг идёт без сводки. Сетка может смениться вне записи,
        // поэтому проверка на каждом шаге (это арифметика); двойники при отказе не строятся. Уже отвергнутую сетку
        // повторно не проверяем: проверка на отказе строит текст ошибки, а шаг — горячий путь.
        if channel.rejected_grid == Some(grid) {
            return TailSummaryDecision::unavailable(SummaryFailure::GridTooCoarse);
        }
        if let Err(error) = active.isp.check_tail_summary_grid(grid) {
            // Раз на сетку: событие журнала — раз за взвод, этот текст нужен, чтобы видеть саму причину.
            tracing::warn!(
                target: "fasticamera::render::video_path",
                %error,
                "сетка зон сводки не годится для кадра цепочки: кадры идут без сводки"
            );
            channel.rejected_grid = Some(grid);
            return TailSummaryDecision::unavailable(SummaryFailure::GridTooCoarse);
        }
        if let Some(failure) = channel.build_failure {
            return TailSummaryDecision::unavailable(failure);
        }
        if !active.isp.has_tail_summary() {
            let started = Instant::now();
            match active.isp.ensure_tail_summary() {
                Ok(()) => tracing::info!(
                    target: "fasticamera::render::video_path",
                    build_ms = started.elapsed().as_secs_f64() * 1000.0,
                    "видеоцепочка: двойники шейдеров со сводкой построены (слой журнала «Обработка и зум»)"
                ),
                Err(error) => {
                    tracing::warn!(
                        target: "fasticamera::render::video_path",
                        %error,
                        "видеоцепочка: двойники шейдеров со сводкой не построены, кадры идут без сводки"
                    );
                    let failure = failure_of_build_error(&error);
                    channel.build_failure = Some(failure);
                    return TailSummaryDecision::unavailable(failure);
                }
            }
        }
        // Единственное выделение приёмника за взвод: чтение кадра дальше память не берёт.
        channel.readout.get_or_insert_with(|| Box::new(SummaryReadout::new()));
        TailSummaryDecision {
            request: wish,
            unavailable: None,
        }
    }

    /// Собирает сводку слота после fence слота (не ждёт). Двойников нет — `NothingPending` без обращения к GPU.
    pub(in crate::vulkan_backend::camera) fn collect_tail_summary(&mut self, slot: usize) -> TailSummaryCollected<'_> {
        let Some(active) = self.active.as_mut() else {
            return TailSummaryCollected::NothingPending;
        };
        // Приёмника нет — сводку никогда не просили (двойники не строились): читать нечего.
        let Some(readout) = active.tail_summary.readout.as_mut() else {
            return TailSummaryCollected::NothingPending;
        };
        match active.isp.collect_tail_summary(slot, readout) {
            Ok(isp_vulkan::video::TailSummaryCollect::Ready(info)) => TailSummaryCollected::Ready(ReadySummary {
                info,
                readout: &*readout,
            }),
            Ok(isp_vulkan::video::TailSummaryCollect::NothingPending) => TailSummaryCollected::NothingPending,
            Err(error) => TailSummaryCollected::Failed(error),
        }
    }

    /// Построены ли двойники активной цепочки (тестовый шов: «слой выключен — двойников нет»).
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend::camera) fn has_tail_summary(&self) -> bool {
        self.active.as_ref().is_some_and(|active| active.isp.has_tail_summary())
    }
}

impl CameraPipelines {
    /// См. [`VideoChainController::prepare_tail_summary`].
    pub(in crate::vulkan_backend::camera) fn prepare_tail_summary(
        &mut self,
        wish: TailSummaryRequest,
    ) -> TailSummaryDecision {
        self.video_chain.prepare_tail_summary(wish)
    }

    /// См. [`VideoChainController::collect_tail_summary`].
    pub(in crate::vulkan_backend::camera) fn collect_tail_summary(&mut self, slot: usize) -> TailSummaryCollected<'_> {
        self.video_chain.collect_tail_summary(slot)
    }

    /// Построены ли двойники сводки видеоцепочки (тестовый шов).
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn video_chain_has_tail_summary(&self) -> bool {
        self.video_chain.has_tail_summary()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_product_request_maps_to_the_matching_isp_request_and_never_to_the_bench_variant() {
        let grid = SummaryGrid::square(8).expect("сетка 8×8");
        assert_eq!(TailSummaryRequest::Off.for_isp(), TailSummary::Off);
        assert_eq!(TailSummaryRequest::Collect(grid).for_isp(), TailSummary::Collect(grid));
    }

    #[test]
    fn a_build_error_is_told_apart_as_unsupported_configuration_or_failed_build() {
        let unsupported = QualityError::InvalidConfig {
            what: "точный хвост".to_owned(),
        };
        let failed = QualityError::InvalidInput {
            what: "не собралось".to_owned(),
        };
        assert_eq!(failure_of_build_error(&unsupported), SummaryFailure::UnsupportedConfig);
        assert_eq!(failure_of_build_error(&failed), SummaryFailure::BuildFailed);
    }

    #[test]
    fn a_controller_without_a_chain_decides_off_and_has_nothing_to_collect() {
        let mut controller = VideoChainController::default();
        let grid = SummaryGrid::square(4).expect("сетка 4×4");
        assert_eq!(
            controller.prepare_tail_summary(TailSummaryRequest::Collect(grid)),
            TailSummaryDecision {
                request: TailSummaryRequest::Off,
                unavailable: None
            },
            "нет цепочки — нечего просить и не о чем сообщать"
        );
        assert!(matches!(
            controller.collect_tail_summary(0),
            TailSummaryCollected::NothingPending
        ));
    }
}
