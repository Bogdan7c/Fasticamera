//! Факты шумодава для журнала «чёрного ящика» (flight-recorder, сессия 04, E35/E37).
//!
//! # Чьё это
//! Владелец решения по кадру — проход шумодава ([`super::ViewfinderDenoisePass`]): только он знает запрос сброса,
//! который хранится для кадра, пересоздание шумодава и то, что именно записано в команды. Журнал только наблюдает
//! (E10): ничто здесь не читается решениями прохода.
//!
//! # Когда что снимается
//! * при подготовке кадра — [`PreparedFrameFacts`] (происхождение модели шума, ISO, выдержка, почему нет опоры);
//! * при записи команд — [`RecordedFrameFacts`] внутри ожидающей отправки заявки слота (откат неотправленного
//!   кадра выбрасывает её вместе с остальным, поэтому запись журнала при откате не появляется);
//! * при успешной отправке — [`SubmittedDenoise`]: итог для сессии, которая переводит его в записи журнала.
//!
//! Все значения — копируемые числа и перечисления без кучи: снять их стоит доли микросекунды, поэтому проход
//! снимает их всегда, а перевод в записи (дорогая часть) идёт лениво внутри `emit_*` журнала.

use denoise_model::{
    ActiveDenoiseLayers, DenoiseContext, DenoiseStrength, MemoryResetCause, NoiseCheckParams, NoiseThresholds,
    ViewfinderPolicyState, spatial::SpatialParams,
};
use denoise_vulkan::FusedOutcome;
use noise_model::NoiseModelProvenance;

use crate::vulkan_backend::camera::journal::sensor_delivery::GyroDeliveryFacts;
use crate::vulkan_backend::camera::pipelines::motion_bridge::AnchorGap;

/// Почему шумодав был создан заново (журнальная причина, E37): запрос сброса её не знает, потому что новый
/// шумодав рождается с пустой памятью, а не просит сброс.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum DenoiserRecreation {
    /// Размер кадра сменился: прежний шумодав не подходит.
    NewExtent,
    /// Видеопамять была снята политикой, потом шумодав понадобился снова.
    AfterVramRelease,
}

/// Хочет ли журнал факты отправленного кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum DenoiseFactsWish {
    /// Журнал выключен: проход ничего не собирает.
    NotWanted,
    /// Журнал включён: нужен итог кадра (событие сброса основы всегда, запись слоя — если слой включён).
    Wanted,
}

/// Что известно о кадре при подготовке и больше нигде не восстановить.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct PreparedFrameFacts {
    /// Откуда взята модель шума (`None` — модели нет).
    pub noise_provenance: Option<NoiseModelProvenance>,
    /// ISO кадра, если камера его сообщила.
    pub iso: Option<u32>,
    /// Выдержка кадра, нс, если камера её сообщила.
    pub exposure_ns: Option<i64>,
    /// Почему ответ движения заменён заглушкой (нет опоры, нет базы гироскопа, шум не готов).
    pub anchor_missing: Option<AnchorGap>,
    /// Что кольцо гироскопа отдало кадру (запись-вход `sensor_delivery`); `None` — окно гироскопа не читалось.
    pub gyro_delivery: Option<GyroDeliveryFacts>,
}

/// Что записано в команды кадра: решение политики и всё, чем кадр отличается от соседей по настройкам.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct RecordedFrameFacts {
    pub prepared: PreparedFrameFacts,
    pub layers: ActiveDenoiseLayers,
    /// Пороги модели шума кадра БЕЗ поправки на усреднение сетки превью (её делает шумодав внутри).
    pub noise: NoiseThresholds,
    /// Поправка на усреднение отсчётов сетки превью (`K_eff`), если план сетки был.
    pub averaging_factor: Option<f64>,
    pub policy_state: ViewfinderPolicyState,
    pub context: DenoiseContext,
    pub strength: DenoiseStrength,
    /// Шумодав пересоздан на этом кадре (причина, если она известна).
    pub recreation: Option<DenoiserRecreation>,
    /// CPU запланировал мягкую перевязку якоря (режим кадра «перевязка»).
    pub soft_rebase: bool,
    /// Предел веса накопления, с которым память перенесена в новую сетку на этом кадре (`None` — переноса не было).
    pub carried_frames: Option<f32>,
}

/// Итог отправленного кадра шумодава, снятый при отправке.
#[derive(Debug, Clone)]
pub(in crate::vulkan_backend::camera) struct SubmittedDenoiseFrame {
    /// Исход решения процессора по кадру.
    pub outcome: FusedOutcome,
    /// Запрос сброса, сохранённый для ЭТОГО кадра (а не причина из учёта: тот сводит несколько запросов в один).
    pub explicit_reset: Option<MemoryResetCause>,
    /// Память перенесена в новую сетку превью (смена плана зума).
    pub grid_carry: bool,
    /// Кадр запланирован ключевым.
    pub keyframe_promoted: bool,
    pub recorded: RecordedFrameFacts,
    /// Кадров в памяти с её начала (`FusedDenoiser::frames_held`, учёт памяти самого шумодава).
    pub frames_held: u64,
    /// Предел накопления, который шумодав ФАКТИЧЕСКИ отдал шейдеру (`FusedDenoiser::accumulation_limit_frames`).
    pub history_limit: f32,
    /// Предел веса накопления при переносе памяти в новую сетку (`None` — переноса не было).
    pub carried_frames: Option<f32>,
    /// Ручки временного слоя, которые были упакованы в команды кадра.
    pub temporal_knobs: NoiseCheckParams,
    /// Ручки пространственного слоя (`None` — слой выключен).
    pub spatial_params: Option<SpatialParams>,
}

/// Кадр прошёл мимо шумодава (политика увела его в bypass или он выключен).
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct BypassedDenoiseFrame {
    pub policy_state: ViewfinderPolicyState,
    pub context: DenoiseContext,
    pub strength: DenoiseStrength,
    /// Предел накопления, кадров (для строки истории записи).
    pub history_limit: f32,
    pub temporal_knobs: NoiseCheckParams,
}

/// Что отправленный кадр рассказывает журналу о шумодаве.
#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "значение собирается один раз на кадр на стеке; Box добавил бы аллокацию на горячем пути"
)]
pub(in crate::vulkan_backend::camera) enum SubmittedDenoise {
    /// Кадр обработан шумодавом.
    Frame(SubmittedDenoiseFrame),
    /// Кадр обошёл шумодав.
    Bypassed(BypassedDenoiseFrame),
}

/// Журнальные факты прохода, живущие между кадрами.
#[derive(Debug, Default)]
pub(super) struct PassJournalFacts {
    /// Видеопамять снята политикой, шумодав с тех пор не создавался.
    vram_released: bool,
    /// Шумодав создан при записи ТЕКУЩЕГО кадра (причина пересоздания) и ещё не ушёл в заявку слота.
    created_now: Option<DenoiserRecreation>,
}

impl PassJournalFacts {
    /// Политика сняла видеопамять шумодава (если шумодав был).
    pub(super) fn note_vram_released(&mut self) {
        self.vram_released = true;
    }

    /// Шумодав создан. `replaced_live` — до этого жил другой шумодав (другой размер кадра); иначе причина — снятая
    /// видеопамять, если она была (первое создание причины не имеет).
    pub(super) fn note_denoiser_created(&mut self, replaced_live: bool) {
        self.created_now = if replaced_live {
            Some(DenoiserRecreation::NewExtent)
        } else if self.vram_released {
            Some(DenoiserRecreation::AfterVramRelease)
        } else {
            None
        };
        self.vram_released = false;
    }

    /// Причина пересоздания, действующая на кадр, который записывается (отдаётся один раз).
    pub(super) fn take_created(&mut self) -> Option<DenoiserRecreation> {
        self.created_now.take()
    }

    /// Кадр не отправлен: причина пересоздания достанется следующему (как запрос сброса). Новая причина, возникшая
    /// между кадрами, главнее.
    pub(super) fn rearm_created(&mut self, recreation: Option<DenoiserRecreation>) {
        if self.created_now.is_none() {
            self.created_now = recreation;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_denoiser_has_no_recreation_cause_a_replaced_one_names_its_extent_and_a_released_one_the_vram() {
        let mut facts = PassJournalFacts::default();
        facts.note_denoiser_created(false);
        assert_eq!(facts.take_created(), None, "первое создание причины не имеет");

        facts.note_denoiser_created(true);
        assert_eq!(facts.take_created(), Some(DenoiserRecreation::NewExtent));
        assert_eq!(facts.take_created(), None, "причина кадра отдаётся один раз");

        facts.note_vram_released();
        facts.note_denoiser_created(false);
        assert_eq!(facts.take_created(), Some(DenoiserRecreation::AfterVramRelease));
        // Снятие видеопамяти «использовано»: следующее первое создание снова без причины.
        facts.note_denoiser_created(false);
        assert_eq!(facts.take_created(), None);
    }

    #[test]
    fn a_replaced_extent_wins_over_an_older_vram_release() {
        let mut facts = PassJournalFacts::default();
        facts.note_vram_released();
        facts.note_denoiser_created(true);
        assert_eq!(facts.take_created(), Some(DenoiserRecreation::NewExtent));
    }

    #[test]
    fn an_unsent_frame_hands_its_cause_to_the_next_one_but_never_overrides_a_newer_cause() {
        let mut facts = PassJournalFacts::default();
        facts.rearm_created(Some(DenoiserRecreation::AfterVramRelease));
        assert_eq!(facts.take_created(), Some(DenoiserRecreation::AfterVramRelease));

        facts.note_denoiser_created(true);
        facts.rearm_created(Some(DenoiserRecreation::AfterVramRelease));
        assert_eq!(
            facts.take_created(),
            Some(DenoiserRecreation::NewExtent),
            "причина, возникшая позже, главнее возвращённой"
        );
        facts.rearm_created(None);
        assert_eq!(facts.take_created(), None, "возвращать нечего — ничего не появляется");
    }
}
