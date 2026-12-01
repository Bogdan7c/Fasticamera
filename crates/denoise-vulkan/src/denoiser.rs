//! [`TemporalDenoiser`] — владелец GPU-состояния временного слоя: память прошлых кадров (две пары «значения +
//! карта накопления» по кругу), uniform-блоки кадров по слотам, все пайплайны. Правила «сложить или начать заново,
//! и почему» — только у учёта `denoise_model::MemoryLedger`: слой исполняет его решение, но не повторяет его.
//!
//! # Как владелец ведёт слой по кадру
//! 1. [`TemporalDenoiser::prepare_frame`] — факты кадра (поток, номер, модель шума, совмещение, экспозиция).
//! 2. Цепочка V4 зовёт `check` (без побочных эффектов) и `record` шва [`MosaicStage`]. `record` спрашивает учёт
//!    ровно один раз, пишет uniform слота и один dispatch: начало памяти или сложение.
//! 3. После fence слота — [`MosaicStage::release_slot_after_fence`].
//! 4. [`TemporalDenoiser::last_outcome`] — что стало с кадром; [`TemporalDenoiser::latest_history`] — карта
//!    накопления для пространственного слоя (готова после записанного кадра, видна следующим compute-проходам
//!    после барьера цепочки).
//!
//! Сброс — [`TemporalDenoiser::reset`] с причиной; первый кадр после него — выход = вход бит-в-бит.
//!
//! # Синхронизация
//! Цепочка V4 ставит глобальный барьер compute → compute до и после стадии. Его первая область охватывает и
//! команды прошлых сабмитов той же очереди, поэтому «кадр k пишет пару A → кадр k+1 читает A и пишет B» не требует
//! своих барьеров. Команд передачи (копирований, заливок) слой не пишет.
//!
//! # Отказы
//! Отказ проверки (`check`) — ошибка до команд, итог прошлого кадра не меняется (`check` без побочных эффектов);
//! причину как тип даёт [`TemporalDenoiser::refusal_for`]. При отказе в `record` факты кадра считаются использованными, учёт
//! не спрошен, итог — [`TemporalOutcome::Refused`]. Ошибка ПОСЛЕ решения учёта — учёт просит сброс
//! (`ProcessingFailed`), итог — [`TemporalOutcome::Failed`].
//!
//! # Усиление отсчёта `g` > 0 — инвариант типов, а не проверка кадра
//! Шейдеры слоя делят на `g = s · wb` (память = вход / g; `temporal_restart.glsl`, проходы сложения) и при `g = 0`
//! записали бы в память inf/NaN молча, тогда как эталон CPU (`denoise_model::driver::restart`) вернул бы ошибку.
//! Отказа «нулевое усиление» у слоя нет сознательно (ревью сессии 05, пакет J): такой кадр построить нельзя.
//! Точки карты виньетирования конечны и ≥ 1 (`camera_contract::lens_shading::LensShadingGainGrid::new`, другие
//! конструкторы сетки этот инвариант сохраняют, `Deserialize` у сетки нет), билинейная выборка между ними тоже ≥ 1,
//! без карты `s = 1`; баланс белого — `max(N) / N_c ≥ 1` при нейтрали конечной и > 0 (`CameraNeutral::new`). Значит,
//! `g ≥ 1`. Закрепляет тест `tests/gain_invariant.rs`; новый писатель плоскости с другим источником усилений обязан
//! сохранить `g > 0` или добавить отказ здесь.

use ash::vk;
use denoise_model::{FrameDecision, MemoryLedger, MemoryResetCause, TemporalParams, TemporalVariant};
use gpu_vulkan::compute::BindingWrite;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, QualityError};

use crate::ablation::TemporalAblation;
use crate::frame::{TemporalFrameFacts, TemporalOutcome, TemporalRefusal};
use crate::layout::{HistoryLayout, HistoryPrecision};
use crate::pipelines::{TemporalPipelines, fold_binding, groups_for, restart_binding};
use crate::uniforms::{FRAME_UNIFORM_BYTES, FrameUniformSource, frame_uniform_bytes};

/// Настройка слоя при создании.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TemporalDenoiserConfig {
    /// Размер плоскости шва (чётные стороны).
    pub extent: vk::Extent2D,
    /// Слотов кадра в полёте (uniform-блоки и наборы дескрипторов — по слотам).
    pub frame_slots: usize,
    /// Точность значений памяти (на всё время жизни слоя).
    pub precision: HistoryPrecision,
    /// Вариант временного слоя и его ручки (меняются между кадрами: [`TemporalDenoiser::set_variant`]).
    pub variant: TemporalVariant,
    /// Общие параметры рамки: предел накопления, способ выборки, порог насыщения.
    pub params: TemporalParams,
}

/// Слой не создан.
#[derive(Debug, thiserror::Error)]
pub enum TemporalCreateError {
    #[error(transparent)]
    Extent(#[from] crate::layout::ExtentError),
    #[error("временному слою нужен хотя бы один слот кадра")]
    NoFrameSlots,
    #[error(transparent)]
    Ablation(#[from] crate::ablation::AblationError),
    #[error("GPU: {0}")]
    Gpu(#[from] gpu_vulkan::error::GpuError),
}

/// Одна пара плоскостей памяти.
struct HistoryPair {
    values: DeviceBuffer,
    counts: DeviceBuffer,
}

/// Байты GPU, выделенные слоем.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemporalMemoryBytes {
    /// Две пары «значения + карта накопления» (память устройства).
    pub history_planes: u64,
    /// Uniform-блоки кадров по слотам (память, видимая CPU).
    pub frame_uniforms: u64,
}

impl TemporalMemoryBytes {
    pub const fn total(&self) -> u64 {
        self.history_planes + self.frame_uniforms
    }
}

/// Последняя записанная память: плоскости для чтения следующими проходами (пространственный слой 06 читает карту).
#[derive(Debug, Clone, Copy)]
pub struct HistoryView<'a> {
    /// Значения памяти (раскладка — `crate::layout`).
    pub values: &'a DeviceBuffer,
    /// Карта накопления: `f16` парами, знак — метка насыщения (`crate::layout`, `temporal_memory.glsl`).
    pub counts: &'a DeviceBuffer,
    pub precision: HistoryPrecision,
    pub extent: vk::Extent2D,
}

/// Временной слой шумодава на GPU (см. модуль).
pub struct TemporalDenoiser {
    layout: HistoryLayout,
    variant: TemporalVariant,
    params: TemporalParams,
    ledger: MemoryLedger,
    pending: Option<TemporalFrameFacts>,
    outcome: TemporalOutcome,
    pipelines: TemporalPipelines,
    pairs: [HistoryPair; 2],
    /// Какая пара держит память последнего записанного кадра (`None` — ещё ни одного).
    latest: Option<usize>,
    frame_uniforms: Vec<HostBuffer>,
}

impl std::fmt::Debug for TemporalDenoiser {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "TemporalDenoiser({:?}, {:?}, {:?})",
            self.layout, self.variant, self.outcome
        )
    }
}

impl TemporalDenoiser {
    /// Создаёт память, uniform-блоки и ВСЕ пайплайны слоя (позже не создаётся ничего).
    pub fn new(context: &GpuContext, config: &TemporalDenoiserConfig) -> Result<Self, TemporalCreateError> {
        Self::new_with_ablation(context, config, TemporalAblation::None)
    }

    /// Слой под опыт стенда насыщения `ablation` (только строки абляции стенда; см. [`crate::ablation`]).
    pub fn new_with_ablation(
        context: &GpuContext,
        config: &TemporalDenoiserConfig,
        ablation: TemporalAblation,
    ) -> Result<Self, TemporalCreateError> {
        // Опыт проверяется до любых объектов GPU: отказ ничего не создаёт.
        let shaders = ablation.shaders(config.precision)?;
        let layout = HistoryLayout::new(config.extent, config.precision)?;
        if config.frame_slots == 0 {
            return Err(TemporalCreateError::NoFrameSlots);
        }
        let pair = || -> Result<HistoryPair, TemporalCreateError> {
            Ok(HistoryPair {
                values: DeviceBuffer::new(context, layout.value_plane_bytes())?,
                counts: DeviceBuffer::new(context, layout.count_plane_bytes())?,
            })
        };
        let pairs = [pair()?, pair()?];
        let frame_uniforms = (0..config.frame_slots)
            .map(|_| HostBuffer::new(context, FRAME_UNIFORM_BYTES, HostBufferUsage::UniformParameters))
            .collect::<Result<Vec<_>, _>>()?;
        let pipelines = TemporalPipelines::new(context, shaders, config.frame_slots, ablation)?;
        Ok(Self {
            layout,
            variant: config.variant,
            params: config.params,
            ledger: MemoryLedger::new(),
            pending: None,
            outcome: TemporalOutcome::NoFrameYet,
            pipelines,
            pairs,
            latest: None,
            frame_uniforms,
        })
    }

    /// Факты следующего кадра (до `check`/`record` шва).
    pub fn prepare_frame(&mut self, facts: &TemporalFrameFacts) {
        self.pending = Some(facts.clone());
    }

    /// Сбросить память: следующий кадр начнёт её заново с причиной `cause`.
    pub fn reset(&mut self, cause: MemoryResetCause) {
        self.ledger.request_reset(cause);
    }

    /// Сменить вариант или его ручки (со следующего кадра; пайплайны всех вариантов уже созданы). Режим шва
    /// ([`MosaicStage::access`]) может смениться вместе с вариантом — цепочка спросит его на следующем кадре.
    pub fn set_variant(&mut self, variant: TemporalVariant) {
        self.variant = variant;
    }

    /// Сменить общие параметры (предел, выборку, порог насыщения, допуск совмещения) со следующего кадра.
    pub fn set_params(&mut self, params: TemporalParams) {
        self.params = params;
    }

    /// Что стало с последним кадром.
    pub fn last_outcome(&self) -> &TemporalOutcome {
        &self.outcome
    }

    /// Счётчики учёта памяти (начала по причинам, сложения, пропуски).
    pub fn accounting(&self) -> &denoise_model::LedgerAccounting {
        self.ledger.accounting()
    }

    /// Байты GPU слоя (сумма выделений). Одинаковы у всех вариантов: плоскости режима «чтение соседей» (вход и черновик
    /// размера кадра) принадлежат цепочке V4 (`QualityPlanes`, свободные до Menon плоскости), а не слою, и сюда не
    /// входят; соседей кандидат 2 читает прямо из плоскости входа, своих буферов для окрестности у слоя нет.
    pub fn memory_bytes(&self) -> TemporalMemoryBytes {
        let history_planes = self
            .pairs
            .iter()
            .map(|pair| pair.values.size_bytes() + pair.counts.size_bytes())
            .sum();
        let frame_uniforms = self.frame_uniforms.iter().map(HostBuffer::size_bytes).sum();
        TemporalMemoryBytes {
            history_planes,
            frame_uniforms,
        }
    }

    /// Память последнего записанного кадра (`None` — кадров ещё не было или последний не удался).
    pub fn latest_history(&self) -> Option<HistoryView<'_>> {
        self.latest.map(|index| HistoryView {
            values: &self.pairs[index].values,
            counts: &self.pairs[index].counts,
            precision: self.layout.precision(),
            extent: self.layout.extent(),
        })
    }

    /// Типизированная проверка кадра без побочных эффектов — та же, что у `check` и `record` шва. Цепочка V4 зовёт
    /// `check`, и при отказе там до `record` дело не доходит: [`Self::last_outcome`] остаётся итогом прошлого
    /// записанного кадра. Владелец, которому нужна причина отказа как тип (стенд, журнал), спрашивает её здесь.
    pub fn refusal_for(&self, frame: &MosaicStageFrame<'_>) -> Result<(), TemporalRefusal> {
        if frame.planes.access() != self.access() {
            return Err(TemporalRefusal::WrongPlaneLayout);
        }
        if let MosaicStagePlanes::ReadNeighbours(planes) = frame.planes
            && planes.check_distinct().is_err()
        {
            return Err(TemporalRefusal::NeighbourPlanesShared);
        }
        let extent = self.layout.extent();
        if frame.extent != extent {
            return Err(TemporalRefusal::ExtentMismatch {
                expected: (extent.width, extent.height),
                actual: (frame.extent.width, frame.extent.height),
            });
        }
        let needed_bytes = self.layout.frame_plane_bytes();
        for plane in [frame.planes.input(), frame.planes.output()] {
            if plane.size_bytes() < needed_bytes {
                return Err(TemporalRefusal::PlaneTooSmall {
                    needed_bytes,
                    actual_bytes: plane.size_bytes(),
                });
            }
        }
        if frame.frame_slot >= self.frame_uniforms.len() {
            return Err(TemporalRefusal::FrameSlotOutOfRange {
                slot: frame.frame_slot,
                slots: self.frame_uniforms.len(),
            });
        }
        match &self.pending {
            None => Err(TemporalRefusal::FactsMissing),
            Some(facts) if facts.sequence.0 != frame.sequence => Err(TemporalRefusal::FactsForAnotherFrame {
                prepared: facts.sequence.0,
                frame: frame.sequence,
            }),
            Some(_) => Ok(()),
        }
    }

    /// Записать решение учёта: uniform слота и один dispatch. Пара записи — не та, что держит память.
    fn record_decision(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        decision: &FrameDecision,
    ) -> Result<usize, QualityError> {
        let target = self.latest.map_or(0, |latest| 1 - latest);
        let slot = frame.frame_slot;
        let source = match decision {
            FrameDecision::Restart(_) => FrameUniformSource::Restart,
            FrameDecision::Fold(plan) => FrameUniformSource::Fold(plan),
        };
        let bytes = frame_uniform_bytes(source, &self.layout, &self.variant, &self.params);
        self.frame_uniforms[slot].write_bytes(0, &bytes)?;
        let frame_binding = self.frame_uniforms[slot].binding();
        let meaning = frame.meaning.bindings();
        let written = &self.pairs[target];
        match decision {
            FrameDecision::Restart(_) => {
                let writes = [
                    write(restart_binding::PLANE_IN, frame.planes.input().read_only_binding()),
                    write(restart_binding::MEMORY_OUT, written.values.read_write_binding()),
                    write(restart_binding::COUNT_OUT, written.counts.read_write_binding()),
                    write(restart_binding::FRAME, frame_binding),
                    write(restart_binding::MEANING, meaning.parameters()),
                    write(restart_binding::LENS_SHADING, meaning.lens_shading_map()),
                    // «На месте» выход — та же плоскость (пайплайн её не пишет); «чтение соседей» — копия входа.
                    write(restart_binding::PLANE_OUT, frame.planes.output().read_write_binding()),
                ];
                let access = frame.planes.access();
                let groups = groups_for(self.layout.cells(), self.pipelines.restart_local());
                let pipeline = self.pipelines.restart_mut(access);
                pipeline.bind(slot, &writes)?;
                pipeline.record_dispatch(command_buffer, slot, &[], groups)?;
            }
            FrameDecision::Fold(_) => {
                // Учёт складывает только после начала памяти, а начало всегда записано (иначе учёт уже просил
                // сброс). Расхождение — ошибка, а не чтение мусора.
                let latest = self.latest.ok_or_else(|| QualityError::InvalidInput {
                    what: "временной слой: решение «сложить», а памяти на GPU нет".to_owned(),
                })?;
                let read = &self.pairs[latest];
                let writes = [
                    write(fold_binding::PLANE_IN, frame.planes.input().read_only_binding()),
                    write(fold_binding::PLANE_OUT, frame.planes.output().read_write_binding()),
                    write(fold_binding::MEMORY_IN, read.values.read_only_binding()),
                    write(fold_binding::COUNT_IN, read.counts.read_only_binding()),
                    write(fold_binding::MEMORY_OUT, written.values.read_write_binding()),
                    write(fold_binding::COUNT_OUT, written.counts.read_write_binding()),
                    write(fold_binding::FRAME, frame_binding),
                    write(fold_binding::MEANING, meaning.parameters()),
                    write(fold_binding::LENS_SHADING, meaning.lens_shading_map()),
                ];
                let groups = groups_for(self.layout.cells(), self.pipelines.fold_local(&self.variant));
                let pipeline = self.pipelines.fold_mut(&self.variant, self.params.sampler);
                pipeline.bind(slot, &writes)?;
                pipeline.record_dispatch(command_buffer, slot, &[], groups)?;
            }
        }
        Ok(target)
    }
}

fn write(binding: u32, resource: gpu_vulkan::compute::DescriptorResource) -> BindingWrite {
    BindingWrite { binding, resource }
}

/// Итог кадра по решению учёта.
fn outcome_of(decision: &FrameDecision) -> TemporalOutcome {
    match decision {
        FrameDecision::Restart(reason) => TemporalOutcome::Restarted(reason.clone()),
        FrameDecision::Fold(plan) => TemporalOutcome::Folded {
            alignment: plan.alignment,
            skipped_frames: plan.skipped_frames,
        },
    }
}

impl MosaicStage for TemporalDenoiser {
    /// Режим — свойство ВАРИАНТА: кандидат 1 читает и пишет только свою ячейку 2×2 — «на месте»; кандидат 2 читает
    /// соседей текущего кадра — «чтение соседей» (вход только читается, выход пишется целиком, в том числе в кадре
    /// начала памяти — копией входа).
    ///
    /// Устойчивость на кадр: вариант меняет только [`TemporalDenoiser::set_variant`] (`&mut self`), а цепочка V4 держит
    /// стадию взаймы на весь кадр, поэтому между её вопросом о режиме, `check` и `record` вариант не сменится. Если
    /// владелец сменит вариант между раскладкой плоскостей и записью (в обход цепочки), кадр получит отказ
    /// [`TemporalRefusal::WrongPlaneLayout`] до первой команды — не гонку. Память при смене варианта НЕ сбрасывается:
    /// единицы памяти и карта накопления у вариантов одни.
    fn access(&self) -> MosaicStageAccess {
        match self.variant {
            TemporalVariant::NoiseModelCheck(_) => MosaicStageAccess::InPlace,
            TemporalVariant::NeighbourhoodClamp(_) => MosaicStageAccess::ReadNeighbours,
        }
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.refusal_for(frame).map_err(|refusal| QualityError::InvalidInput {
            what: refusal.to_string(),
        })?;
        let restart_groups = groups_for(self.layout.cells(), self.pipelines.restart_local());
        self.pipelines
            .restart(self.access())
            .check_dispatch_shape(0, restart_groups)?;
        let fold_groups = groups_for(self.layout.cells(), self.pipelines.fold_local(&self.variant));
        self.pipelines
            .fold(&self.variant, self.params.sampler)
            .check_dispatch_shape(0, fold_groups)?;
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        if let Err(refusal) = self.refusal_for(frame) {
            self.pending = None;
            self.outcome = TemporalOutcome::Refused(refusal.clone());
            return Err(QualityError::InvalidInput {
                what: refusal.to_string(),
            });
        }
        let Some(facts) = self.pending.take() else {
            // Недостижимо: `refusal` проверил факты; ответ — тот же отказ, а не паника.
            self.outcome = TemporalOutcome::Refused(TemporalRefusal::FactsMissing);
            return Err(QualityError::InvalidInput {
                what: TemporalRefusal::FactsMissing.to_string(),
            });
        };
        let decision = self
            .ledger
            .decide(&facts.as_ledger_facts(), self.params.alignment_tolerance);
        match self.record_decision(command_buffer, frame, &decision) {
            Ok(target) => {
                self.latest = Some(target);
                self.outcome = outcome_of(&decision);
                Ok(())
            }
            Err(error) => {
                // Учёт уже считает кадр выполненным (контракт учёта): просим сброс, память GPU не доверяем.
                self.ledger.request_reset(MemoryResetCause::ProcessingFailed);
                self.latest = None;
                self.outcome = TemporalOutcome::Failed;
                Err(error)
            }
        }
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.pipelines.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}
