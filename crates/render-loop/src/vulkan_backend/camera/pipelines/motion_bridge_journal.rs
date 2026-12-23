//! Факты моста движения для журнала «чёрного ящика» (flight-recorder, сессия 04, E37): почему у кадра нет опоры для
//! совмещения и что решил GPU-решатель по слоту.
//!
//! Журнал только наблюдает (E10): ни одно значение отсюда не участвует в решениях моста. Поэтому факты живут
//! отдельным значением [`BridgeJournalFacts`], которое мост лишь кормит в местах, где состояние рождается, а читает
//! проход шумодава (причина отсутствия опоры) и сессия (вердикт решателя слота).

use ash::vk;
use frame_journal::record::AlignmentFate;
use motion_vulkan::{
    InlineAlignDiagnostics, InlineAlignRequest, InlineAlignSlotReport, InlineAlignmentSession, InlineTileResults,
    MotionVulkanError,
};

use crate::vulkan_backend::camera::journal::sensor_delivery::GyroDeliveryFacts;
use crate::vulkan_backend::camera::pipelines::denoise_summaries::TileCopyRequest;

/// Почему у кадра нет опорного кадра для совмещения (журнальный факт «почему опоры нет»).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum AnchorGap {
    /// Решатель на GPU решил «сброс» на одном из прошлых кадров, и опора снята.
    GpuFallbackReset,
    /// Опора снята по другой причине (смена потока, сброс памяти, возврат из фона) и перестраивается.
    AnchorRebuild,
    /// Модель шума была не готова, поэтому опору не строили.
    NoiseNotReady,
    /// Опора есть, но нет базы гироскопа, от которой считать смещение.
    NoGyroBase,
}

/// Итог GPU-решателя слота для журнала: вердикт и (если копию просили) результат каждой плитки.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct AlignOutcome {
    /// Вердикт решателя по кадру.
    pub verdict: InlineAlignDiagnostics,
    /// Результат каждой плитки Лукаса–Канаде «как есть»; `None` — копию не просили или она не снималась.
    pub tiles: Option<InlineTileResults>,
}

/// Факты моста для журнала.
#[derive(Debug, Default)]
pub(super) struct BridgeJournalFacts {
    /// Почему опоры сейчас нет. Липкий: живёт, пока опору не построят заново (см. [`Self::note_anchor_established`]);
    /// поэтому причина доезжает до кадра, который первым после этого останется без опоры.
    anchor_gap: Option<AnchorGap>,
    /// Причина для кадра, который подготавливается СЕЙЧАС: что стало «заменителем» ответа движения.
    stand_in: Option<AnchorGap>,
    /// Что кольцо гироскопа отдало кадру, который подготавливается СЕЙЧАС (`None` — окно гироскопа не читалось).
    gyro_delivery: Option<GyroDeliveryFacts>,
    /// Вердикт решателя по слоту (`None` — решатель в слоте не работал), ждёт, пока сессия заберёт его после fence.
    verdicts: Vec<Option<InlineAlignDiagnostics>>,
    /// Что мост сделал с вердиктом слота (`answer_fate`).
    fates: Vec<AlignmentFate>,
    /// Просит ли журнал копию плиток на записи совмещения СЛЕДУЮЩЕГО кадра (ставит проход шумодава на каждом кадре).
    tile_copy: TileCopyRequest,
    /// Последнее решение журнала о плитках (взвод или очередной кадр): по нему буферы копии готовятся вне записи команд.
    armed_tile_copy: TileCopyRequest,
    /// Выделение буферов копии для живой сессии отказало: до нового взвода или новой сессии не повторяется.
    tile_buffers_failed: bool,
    /// Слот просил копию плиток на своей последней записи: после fence её надо забрать (иначе чтения нет вовсе).
    tiles_requested: Vec<bool>,
    /// Плитки только что собранного слота (ждут, пока сессия заберёт их вместе с вердиктом).
    tiles: Vec<Option<InlineTileResults>>,
    /// Какие сбои уже названы в текстовом логе в этом взводе: журнал и кадр не должны получать строку лога на каждом кадре.
    warned: WarnedThisArm,
}

/// Сбои моста, которые логируются с ограничением частоты.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BridgeIssue {
    /// Буферы копии плиток для журнала не подготовлены (журнальный сбой: кадр совмещён, плиток нет).
    TileBuffersNotPrepared,
    /// Просьба копии плиток отвергнута сессией (журнальный сбой).
    TileRequestRejected,
    /// Копию плиток не удалось записать в командный буфер (журнальный сбой).
    TileCopyNotRecorded,
    /// Записанную копию плиток не удалось прочитать (журнальный сбой).
    TileReadFailed,
    /// Сбор слота GPU-совмещения отказал (сбой самого совмещения, не журнала).
    SlotCollectFailed,
}

impl BridgeIssue {
    const COUNT: usize = 5;

    const fn index(self) -> usize {
        self as usize
    }

    /// Журнальные сбои называются один раз за взвод; сбой самого совмещения — первый раз и затем каждый
    /// `SLOT_COLLECT_REPEAT_EVERY`-й, чтобы постоянный отказ не пропал из лога насовсем, но и не засорял его.
    const fn should_report(self, occurrences: u64) -> bool {
        match self {
            Self::SlotCollectFailed => occurrences == 1 || occurrences.is_multiple_of(SLOT_COLLECT_REPEAT_EVERY),
            _ => occurrences == 1,
        }
    }
}

/// Раз во сколько повторов логируется стойкий сбой сбора слота совмещения.
const SLOT_COLLECT_REPEAT_EVERY: u64 = 120;

/// Счётчики сбоев текущего взвода (сбрасываются на взводе видеоцепочки).
#[derive(Debug, Default)]
struct WarnedThisArm {
    occurrences: [u64; BridgeIssue::COUNT],
}

impl WarnedThisArm {
    /// Сбой случился: `Some(сколько раз за взвод)`, если его пора записать в лог, иначе `None`.
    fn note(&mut self, issue: BridgeIssue) -> Option<u64> {
        let counter = &mut self.occurrences[issue.index()];
        *counter += 1;
        issue.should_report(*counter).then_some(*counter)
    }
}

impl BridgeJournalFacts {
    /// Факты для кольца из `frame_slots` слотов.
    pub(super) fn new(frame_slots: usize) -> Self {
        Self {
            anchor_gap: None,
            stand_in: None,
            gyro_delivery: None,
            verdicts: vec![None; frame_slots],
            fates: vec![AlignmentFate::Absent; frame_slots],
            tile_copy: TileCopyRequest::Off,
            armed_tile_copy: TileCopyRequest::Off,
            tile_buffers_failed: false,
            tiles_requested: vec![false; frame_slots],
            tiles: vec![None; frame_slots],
            warned: WarnedThisArm::default(),
        }
    }

    /// Опора снята без указания причины: перестраивается. Более конкретная причина, уже записанная, остаётся.
    pub(super) fn note_anchor_invalidated(&mut self) {
        self.anchor_gap.get_or_insert(AnchorGap::AnchorRebuild);
    }

    /// Опора снята потому, что GPU решил сброс (вызывается ПОСЛЕ снятия опоры, причина уточняется).
    pub(super) fn note_gpu_fallback_reset(&mut self) {
        self.anchor_gap = Some(AnchorGap::GpuFallbackReset);
    }

    /// Опору не строили, потому что модель шума не готова (вызывается ПОСЛЕ снятия опоры, причина уточняется). Причина
    /// относится и к кадру, который подготавливается СЕЙЧАС: у него опоры нет именно поэтому, а не «когда-нибудь потом».
    pub(super) fn note_noise_not_ready(&mut self) {
        self.anchor_gap = Some(AnchorGap::NoiseNotReady);
        self.stand_in = Some(AnchorGap::NoiseNotReady);
    }

    /// Опора снята обходом (политика пропустила шумодав, временной слой выключен, шумодав остановлен): прежняя
    /// причина отсутствия опоры к тому, что будет после обхода, не относится. Иначе устаревший «сброс GPU» или «шум не
    /// готов» приклеился бы к первому перезапуску после обхода.
    pub(super) fn forget_anchor_gap(&mut self) {
        self.anchor_gap = None;
    }

    /// Опора построена заново: причины отсутствия больше нет.
    pub(super) fn note_anchor_established(&mut self) {
        self.anchor_gap = None;
    }

    /// Начало подготовки очередного кадра: прежняя причина-заменитель к нему не относится.
    pub(super) fn begin_prepare(&mut self) {
        self.stand_in = None;
        self.gyro_delivery = None;
    }

    /// Окно гироскопа кадра прочитано из кольца: что оно отдало.
    pub(super) fn note_gyro_delivery(&mut self, delivery: GyroDeliveryFacts) {
        self.gyro_delivery = Some(delivery);
    }

    /// Доставка гироскопа подготовленного кадра (отдаётся один раз).
    pub(super) fn take_gyro_delivery(&mut self) -> Option<GyroDeliveryFacts> {
        self.gyro_delivery.take()
    }

    /// Ответ движения заменён из-за отсутствия опоры: причина — липкая, а если её нет, опору перестраивают.
    pub(super) fn note_stand_in_for_missing_anchor(&mut self) {
        self.stand_in = Some(self.anchor_gap.unwrap_or(AnchorGap::AnchorRebuild));
    }

    /// Ответ движения заменён из-за отсутствия базы гироскопа.
    pub(super) fn note_stand_in_for_missing_gyro_base(&mut self) {
        self.stand_in = Some(AnchorGap::NoGyroBase);
    }

    /// Причина-заменитель подготовленного кадра (отдаётся один раз).
    pub(super) fn take_stand_in(&mut self) -> Option<AnchorGap> {
        self.stand_in.take()
    }

    /// Слот собирается: прежний вердикт и плитки слота устарели.
    pub(super) fn clear_verdict(&mut self, slot: usize) {
        if let Some(entry) = self.verdicts.get_mut(slot) {
            *entry = None;
        }
        if let Some(entry) = self.fates.get_mut(slot) {
            *entry = AlignmentFate::Absent;
        }
        if let Some(entry) = self.tiles.get_mut(slot) {
            *entry = None;
        }
    }

    /// Кадр слота не отправлен: сессия сняла копию плиток вместе с откатом, ожидание чтения снимается тоже.
    pub(super) fn clear_tile_request(&mut self, slot: usize) {
        if let Some(requested) = self.tiles_requested.get_mut(slot) {
            *requested = false;
        }
    }

    /// Просьба журнала на кадр, который записывается сейчас. Она же — последнее решение журнала о плитках: слой,
    /// включённый уже после взвода, получает буферы до записи команд кадра ([`super::MotionBridge::set_tile_copy_request`]),
    /// а выключенный — перестаёт их требовать у сессий, созданных позже (E13).
    pub(super) fn set_tile_copy(&mut self, request: TileCopyRequest) {
        self.tile_copy = request;
        self.armed_tile_copy = request;
    }

    /// Буферы копии для живой сессии уже пытались выделить в этом взводе и не вышло: повторять на каждом кадре незачем.
    pub(super) fn tile_buffers_failed(&self) -> bool {
        self.tile_buffers_failed
    }

    /// Создана новая сессия совмещения: прежний отказ выделения к ней не относится.
    pub(super) fn session_created(&mut self) {
        self.tile_buffers_failed = false;
    }

    /// Прямо перед записью совмещения слота (`record_align_and_patch`): если журнал просит, сессия получает одноразовую
    /// просьбу скопировать плитки. Просьба делается ТОЛЬКО на кадре, который совмещает (на якорном и пропущенном её
    /// нет): иначе она осталась бы взведённой и сработала на чужом кадре, возможно после выключения слоя. Ожидание
    /// чтения слота ставится не здесь, а после записи ([`Self::note_align_recorded`]): только если копия записана.
    pub(super) fn request_tiles_before_align(&mut self, session: &mut InlineAlignmentSession, slot: usize) {
        if self.tile_copy == TileCopyRequest::Off {
            return;
        }
        if let Err(error) = session.request_tile_results(slot)
            && let Some(count) = self.warned.note(BridgeIssue::TileRequestRejected)
        {
            tracing::warn!(target: super::LOG_TARGET, %error, slot, count, "копия плиток совмещения для журнала не запрошена (раз за взвод)");
        }
    }

    /// Совмещение слота записано: если копию плиток записали, слот ждёт чтения после fence; отказ копии (журнальный
    /// сбой, совмещение выполнено как обычно) называется один раз за взвод. Ожидание чтения появляется ТОЛЬКО после
    /// записанной копии: слот, где копия не снята, читать нечего.
    pub(super) fn note_align_recorded(&mut self, session: &mut InlineAlignmentSession, slot: usize) {
        match session.take_tile_copy_failure(slot) {
            Ok(Some(error)) => {
                if let Some(count) = self.warned.note(BridgeIssue::TileCopyNotRecorded) {
                    tracing::warn!(target: super::LOG_TARGET, %error, slot, count, "копия плиток совмещения для журнала не записана, кадр совмещён без неё (раз за взвод)");
                }
            }
            Ok(None) => {}
            Err(error) => {
                if let Some(count) = self.warned.note(BridgeIssue::TileRequestRejected) {
                    tracing::warn!(target: super::LOG_TARGET, %error, slot, count, "отказ копии плиток совмещения не прочитан (раз за взвод)");
                }
            }
        }
        if session.has_pending_tile_results(slot)
            && let Some(requested) = self.tiles_requested.get_mut(slot)
        {
            *requested = true;
        }
    }

    /// Слот собирается: если слот ждёт чтения плиток, они забираются (один раз) и ждут вердикта. Чтение — только у
    /// слота с записанной копией: без неё ни чтения, ни буфера (E13).
    pub(super) fn take_tiles_after_collect(&mut self, session: &mut InlineAlignmentSession, slot: usize) {
        let Some(requested) = self.tiles_requested.get_mut(slot) else {
            return;
        };
        if !std::mem::take(requested) {
            return;
        }
        match session.take_tile_results(slot) {
            Ok(tiles) => {
                if let Some(entry) = self.tiles.get_mut(slot) {
                    *entry = tiles;
                }
            }
            Err(error) => {
                if let Some(count) = self.warned.note(BridgeIssue::TileReadFailed) {
                    tracing::warn!(target: super::LOG_TARGET, %error, slot, count, "плитки совмещения для журнала не прочитаны (раз за взвод)");
                }
            }
        }
    }

    /// Взвод видеоцепочки: счёт сбоев взвода начинается заново, запоминается, просит ли журнал плитки.
    pub(super) fn begin_arm(&mut self, request: TileCopyRequest) {
        self.warned = WarnedThisArm::default();
        self.tile_buffers_failed = false;
        self.armed_tile_copy = request;
    }

    /// Просит ли журнал плитки на этом взводе (по решению, принятому при взводе).
    pub(super) fn tile_copy_armed(&self) -> bool {
        self.armed_tile_copy == TileCopyRequest::Copy
    }

    /// Готовит буферы копии плиток живой сессии вне записи кадра. Отказ — журнальный сбой: раз за взвод в лог, плиток
    /// у кадров не будет, совмещение не страдает (E10).
    pub(super) fn prepare_tile_buffers(&mut self, session: &mut InlineAlignmentSession) {
        if let Err(error) = session.prepare_tile_results() {
            self.tile_buffers_failed = true;
            if let Some(count) = self.warned.note(BridgeIssue::TileBuffersNotPrepared) {
                tracing::warn!(target: super::LOG_TARGET, %error, count, "буферы копии плиток совмещения не выделены (раз за взвод)");
            }
        }
    }

    /// Запись совмещения слота вместе с журнальной копией плиток: просьба о копии — прямо перед записью, учёт записанной
    /// копии — только после успешной записи. Результат записи возвращается как есть: журнал на решения моста не влияет (E10).
    pub(super) fn record_align_and_patch(
        &mut self,
        session: &mut InlineAlignmentSession,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        request: &InlineAlignRequest,
    ) -> Result<bool, MotionVulkanError> {
        self.request_tiles_before_align(session, slot);
        let recorded = session.record_align_and_patch(command_buffer, slot, request);
        if recorded.is_ok() {
            self.note_align_recorded(session, slot);
        }
        recorded
    }

    /// Сбор слота совмещения после fence вместе с журнальными плитками: они забираются сразу, пока слот не получил новую
    /// запись. Результат сбора возвращается как есть (в том числе ошибка).
    pub(super) fn collect_slot(
        &mut self,
        session: &mut InlineAlignmentSession,
        slot: usize,
    ) -> Result<InlineAlignSlotReport, MotionVulkanError> {
        let collected = session.collect_slot(slot);
        self.take_tiles_after_collect(session, slot);
        collected
    }

    /// Сбой сбора слота пишется в текстовый лог с ограничением частоты: первый за взвод и затем редкие повторы.
    pub(super) fn log_slot_collect_failure(&mut self, error: &MotionVulkanError) {
        if let Some(count) = self.note_slot_collect_failure() {
            tracing::warn!(target: super::LOG_TARGET, %error, count, "ошибка сбора слота GPU-совмещения (первая за взвод и затем редкие повторы)");
        }
    }

    /// Сбой сбора слота совмещения: `Some(сколько раз за взвод)`, если пора писать в лог.
    pub(super) fn note_slot_collect_failure(&mut self) -> Option<u64> {
        self.warned.note(BridgeIssue::SlotCollectFailed)
    }

    /// Вердикт решателя только что собранного слота.
    pub(super) fn store_verdict(&mut self, slot: usize, verdict: Option<InlineAlignDiagnostics>) {
        if let Some(entry) = self.verdicts.get_mut(slot) {
            *entry = verdict;
        }
    }

    /// Что мост сделал с вердиктом только что собранного слота.
    pub(super) fn store_fate(&mut self, slot: usize, fate: AlignmentFate) {
        if let Some(entry) = self.fates.get_mut(slot) {
            *entry = fate;
        }
    }

    /// Судьба вердикта слота (отдаётся один раз; `Absent` — отвечать было нечему).
    pub(super) fn take_fate(&mut self, slot: usize) -> AlignmentFate {
        self.fates.get_mut(slot).map_or(AlignmentFate::Absent, |entry| {
            std::mem::replace(entry, AlignmentFate::Absent)
        })
    }

    /// Вердикт слота (отдаётся один раз).
    pub(super) fn take_verdict(&mut self, slot: usize) -> Option<InlineAlignDiagnostics> {
        self.verdicts.get_mut(slot).and_then(Option::take)
    }

    /// Плитки слота (отдаются один раз).
    fn take_tiles(&mut self, slot: usize) -> Option<InlineTileResults> {
        self.tiles.get_mut(slot).and_then(Option::take)
    }
}

impl super::MotionBridge {
    /// Журнал: почему ответ движения последнего подготовленного кадра — заменитель (отдаётся один раз).
    pub(in crate::vulkan_backend::camera) fn take_anchor_missing_fact(&mut self) -> Option<AnchorGap> {
        self.journal.take_stand_in()
    }

    /// Журнал: что кольцо гироскопа отдало последнему подготовленному кадру (отдаётся один раз). `None` — окно не
    /// читалось (нет опоры, нет базы гироскопа, шум не готов): шумодав гироскоп на этом кадре не потреблял.
    pub(in crate::vulkan_backend::camera) fn take_gyro_delivery_fact(&mut self) -> Option<GyroDeliveryFacts> {
        self.journal.take_gyro_delivery()
    }

    /// Журнал: опору не строили, потому что модель шума не готова (вызывается после `invalidate_anchor`).
    pub(in crate::vulkan_backend::camera) fn note_anchor_gap_noise_not_ready(&mut self) {
        self.journal.note_noise_not_ready();
    }

    /// Опора снята обходом шумодава или выключением временного слоя: как [`Self::invalidate_anchor`], но журнал забывает
    /// прежнюю причину отсутствия опоры (она к последующему перезапуску не относится).
    pub(in crate::vulkan_backend::camera) fn invalidate_anchor_for_bypass(&mut self) {
        self.invalidate_anchor();
        self.journal.forget_anchor_gap();
    }

    /// Журнал: итог GPU-решателя слота, собранного последним `collect_slot` (отдаётся один раз): вердикт и плитки.
    /// Плитки без вердикта не отдаются (решатель не работал — записи нет), но и не переживают слот.
    pub(in crate::vulkan_backend::camera) fn take_align_outcome(&mut self, slot: usize) -> Option<AlignOutcome> {
        let tiles = self.journal.take_tiles(slot);
        self.journal
            .take_verdict(slot)
            .map(|verdict| AlignOutcome { verdict, tiles })
    }

    /// Что стало с вердиктом слота, собранного последним `collect_slot` (отдаётся один раз).
    pub(in crate::vulkan_backend::camera) fn take_align_fate(&mut self, slot: usize) -> AlignmentFate {
        self.journal.take_fate(slot)
    }

    /// Журнал: что журнал просит у копии плиток на кадре, который записывается сейчас. Слой, включённый после взвода
    /// (настройка меняется вне записи), получает буферы копии здесь — один раз, ДО записи команд кадра, а не внутри
    /// записи совмещения; отказ выделения не повторяется на каждом кадре до нового взвода.
    pub(in crate::vulkan_backend::camera) fn set_tile_copy_request(&mut self, request: TileCopyRequest) {
        self.journal.set_tile_copy(request);
        if request == TileCopyRequest::Copy
            && !self.journal.tile_buffers_failed()
            && self
                .live_align
                .as_ref()
                .is_some_and(|set| set.session.tile_copy_memory_bytes() == 0)
        {
            self.prepare_tile_copy_buffers();
        }
    }

    /// Взвод видеоцепочки: счёт сбоев взвода начинается заново; журнал просит плитки — буферы копии готовятся сейчас,
    /// а не на записи кадра. Слой выключен — не выделяется ничего (E13).
    pub(in crate::vulkan_backend::camera) fn arm_tile_copy(&mut self, request: TileCopyRequest) {
        self.journal.begin_arm(request);
        self.prepare_tile_copy_buffers();
    }

    /// Создана новая живая сессия совмещения: прежний отказ выделения к ней не относится, а если журнал просит плитки,
    /// буферы копии нужны ей до первой записи кадра.
    pub(super) fn note_live_session_created(&mut self) {
        self.journal.session_created();
        self.prepare_tile_copy_buffers();
    }

    /// Готовит буферы копии плиток живой сессии, если журнал на этом взводе просит плитки (идемпотентно). Вызывается
    /// при взводе и при создании сессии: сессия может появиться позже взвода.
    pub(super) fn prepare_tile_copy_buffers(&mut self) {
        if !self.journal.tile_copy_armed() {
            return;
        }
        if let Some(set) = self.live_align.as_mut() {
            self.journal.prepare_tile_buffers(&mut set.session);
        }
    }

    /// Память буферов копии плиток для журнала (сессии, живая и уходящие). В [`Self::alignment_memory_bytes`] не входит:
    /// диагностика памяти совмещения не зависит от слоя журнала (E10).
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn journal_tile_copy_memory_bytes(&self) -> u64 {
        let live = self
            .live_align
            .as_ref()
            .map_or(0, |set| set.session.tile_copy_memory_bytes());
        let retiring: u64 = self
            .retiring_align
            .iter()
            .map(|set| set.session.tile_copy_memory_bytes())
            .sum();
        live + retiring
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sticky_cause_survives_a_generic_invalidation_and_ends_when_an_anchor_is_established() {
        let mut facts = BridgeJournalFacts::new(2);
        facts.note_anchor_invalidated();
        facts.note_gpu_fallback_reset();
        // Очередное снятие опоры без причины конкретную не затирает.
        facts.note_anchor_invalidated();
        facts.begin_prepare();
        facts.note_stand_in_for_missing_anchor();
        assert_eq!(facts.take_stand_in(), Some(AnchorGap::GpuFallbackReset));
        assert_eq!(facts.take_stand_in(), None, "причина кадра отдаётся один раз");
        facts.note_anchor_established();
        facts.begin_prepare();
        facts.note_stand_in_for_missing_anchor();
        assert_eq!(
            facts.take_stand_in(),
            Some(AnchorGap::AnchorRebuild),
            "опору построили, новое отсутствие — снова общая перестройка"
        );
    }

    #[test]
    fn a_stand_in_cause_is_per_frame_and_a_missing_gyro_base_is_its_own_cause() {
        let mut facts = BridgeJournalFacts::new(1);
        facts.note_noise_not_ready();
        facts.begin_prepare();
        facts.note_stand_in_for_missing_gyro_base();
        assert_eq!(facts.take_stand_in(), Some(AnchorGap::NoGyroBase));
        facts.begin_prepare();
        assert_eq!(facts.take_stand_in(), None, "кадр без заменителя причины не получает");
    }

    #[test]
    fn a_verdict_is_handed_out_once_per_slot_and_unknown_slots_are_ignored() {
        let mut facts = BridgeJournalFacts::new(2);
        assert_eq!(facts.take_verdict(0), None, "решатель в слоте не работал");
        facts.store_verdict(7, None);
        facts.clear_verdict(7);
        assert_eq!(facts.take_verdict(7), None, "слота нет — не паника");
    }

    #[test]
    fn the_noise_not_ready_frame_carries_its_own_cause_without_waiting_for_a_later_frame() {
        let mut facts = BridgeJournalFacts::new(1);
        facts.begin_prepare();
        facts.note_anchor_invalidated();
        facts.note_noise_not_ready();
        assert_eq!(
            facts.take_stand_in(),
            Some(AnchorGap::NoiseNotReady),
            "кадр без модели шума называет причину сам"
        );
        // Следующий кадр без обхода тоже без опоры: причина липкая и доезжает до него.
        facts.begin_prepare();
        facts.note_stand_in_for_missing_anchor();
        assert_eq!(facts.take_stand_in(), Some(AnchorGap::NoiseNotReady));
    }

    #[test]
    fn a_bypass_makes_the_journal_forget_a_stale_cause_so_it_cannot_label_a_later_restart() {
        let mut facts = BridgeJournalFacts::new(1);
        facts.note_anchor_invalidated();
        facts.note_gpu_fallback_reset();
        // Обход снимает опору «по другой причине» и забывает прежнюю.
        facts.note_anchor_invalidated();
        facts.forget_anchor_gap();
        facts.begin_prepare();
        facts.note_stand_in_for_missing_anchor();
        assert_eq!(
            facts.take_stand_in(),
            Some(AnchorGap::AnchorRebuild),
            "после обхода перезапуск — общая перестройка, а не давний сброс GPU"
        );
    }

    #[test]
    fn a_tile_copy_failure_is_logged_once_per_arm_and_a_persistent_slot_failure_only_now_and_then() {
        let mut facts = BridgeJournalFacts::new(1);
        for attempt in 1..=5_u64 {
            let first = facts.warned.note(BridgeIssue::TileCopyNotRecorded);
            assert_eq!(
                first.is_some(),
                attempt == 1,
                "журнальный сбой: только первый раз взвода"
            );
        }
        let reported: Vec<u64> = (1..=250_u64)
            .filter_map(|_| facts.note_slot_collect_failure())
            .collect();
        assert_eq!(reported, [1, 120, 240], "сбой самого совмещения: первый и каждый 120-й");
        // Новый взвод начинает счёт заново и называет сбой снова.
        facts.begin_arm(TileCopyRequest::Copy);
        assert_eq!(facts.warned.note(BridgeIssue::TileCopyNotRecorded), Some(1));
        assert!(facts.tile_copy_armed());
        facts.begin_arm(TileCopyRequest::Off);
        assert!(!facts.tile_copy_armed(), "слой выключен — буферы готовить не нужно");
        // Последнее решение журнала побеждает: включили после взвода — готовим, выключили — перестаём (E13).
        facts.set_tile_copy(TileCopyRequest::Copy);
        assert!(facts.tile_copy_armed());
        facts.set_tile_copy(TileCopyRequest::Off);
        assert!(
            !facts.tile_copy_armed(),
            "выключенный слой не требует буферов у сессий, созданных позже"
        );
    }
}
