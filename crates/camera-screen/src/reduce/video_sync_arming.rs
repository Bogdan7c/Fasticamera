//! Сверка взвода превью видео (D1, пакет P2): после каждого принятого действия экран сравнивает желаемый взвод
//! с тем, что уже попросил у службы, и при расхождении отправляет ОДНУ команду.
//!
//! Одно место на все причины: вход/выход из `VIDEO` (меню режимов), новый снимок настроек, переворот камеры,
//! `Dual-Cam`, конец записи. Обработчики этих действий о взводе ничего не знают.
//!
//! # Инварианты
//! * Пока идёт запись или старт ждёт подтверждения, ни взвода, ни снятия нет: спецификация файла заперта до стопа.
//!   Расхождение не теряется — оно уйдёт первым же действием после остановки (`RecordingFinished`).
//! * Пока у экрана нет снимка настроек, желаемое неизвестно — команд нет (иначе превью взвелось бы под заводские
//!   настройки и сразу перевзвелось под настоящие).
//! * Повторной команды при неизменном желаемом нет (никакого «шторма» по тикам).
//! * Поворот телефона в ключ взвода не входит: в покое он не даёт ни `ArmPreview`, ни `DisarmPreview` (ориентацию
//!   приложение получает другим путём, а «верх» стабилизатора переезжает плавно без пересборки).
//! * Свежий экран (после переустановки) первой же сверкой заявляет своё желаемое — взвод ИЛИ снятие: служба
//!   не держит взвод, о котором текущий экран не просил.

use super::Ctx;
use crate::effect::{Effect, VideoScreenIntent};
use crate::mode_behaviour::ShutterRole;
use crate::video::{
    PreviewArmCause, PreviewArmKey, PreviewArmWish, VideoCommandId, VideoCommandKind, VideoCommandOutcome,
};

/// Что экран хочет сейчас. `None` — ещё неизвестно (нет снимка настроек).
fn desired_wish(ctx: &Ctx<'_>) -> Option<PreviewArmWish> {
    let state = &*ctx.state;
    state.settings_view.snapshot()?;
    if state.mode_behaviour().shutter_role != ShutterRole::Video {
        return Some(PreviewArmWish::Disarmed);
    }
    let dual_cam = if state.pip.enabled() {
        video_contract::DualCamToggle::On
    } else {
        video_contract::DualCamToggle::Off
    };
    // Сторона — та, что движок РЕАЛЬНО включил (как и в контексте службы): переворот взводится, когда фронтальная
    // камера пошла, а не в момент тапа, иначе служба собрала бы спецификацию ещё под заднюю.
    let facing = state
        .facts
        .lens
        .active
        .as_ref()
        .map_or_else(|| state.zoom.facing(), |active| active.facing);
    let key = PreviewArmKey::from_settings(&state.settings_view.video(), dual_cam, facing);
    Some(PreviewArmWish::Armed(key))
}

/// Спецификация заперта: запись идёт, на паузе или её старт ещё не подтверждён.
fn spec_locked_by_recording(ctx: &Ctx<'_>) -> bool {
    ctx.state.shutter.is_video_active() || ctx.state.video.is_start_pending()
}

/// Сверяет желаемый взвод с попрошенным и отправляет команду при расхождении (см. инварианты модуля).
pub(super) fn reconcile_preview_arming(ctx: &mut Ctx<'_>, recording_was_locked: bool) {
    let Some(desired) = desired_wish(ctx) else {
        return;
    };
    let requested = ctx.state.video.preview_arming.requested();
    if requested == Some(desired) || spec_locked_by_recording(ctx) {
        return;
    }
    let intent = match (requested, desired) {
        (_, PreviewArmWish::Disarmed) => VideoScreenIntent::DisarmPreview,
        (_, PreviewArmWish::Armed(_)) if recording_was_locked => {
            VideoScreenIntent::ArmPreview(PreviewArmCause::RecordingFinished)
        }
        (None | Some(PreviewArmWish::Disarmed), PreviewArmWish::Armed(_)) => {
            VideoScreenIntent::ArmPreview(PreviewArmCause::EnteredVideo)
        }
        (Some(PreviewArmWish::Armed(previous)), PreviewArmWish::Armed(next)) => {
            VideoScreenIntent::ArmPreview(next.cause_since(&previous))
        }
    };
    ctx.state.video.preview_arming.requested_now(desired);
    ctx.emit(Effect::Video(intent));
}

/// Снимок «была ли спецификация заперта» до действия: нужен, чтобы назвать причину перевзвода после стопа.
pub(super) fn capture_recording_lock(ctx: &Ctx<'_>) -> bool {
    spec_locked_by_recording(ctx)
}

/// Команда взвода получила номер.
pub(super) fn on_arming_submitted(ctx: &mut Ctx<'_>, kind: VideoCommandKind, id: VideoCommandId) {
    if is_arming_kind(kind) {
        ctx.state.video.preview_arming.submitted(id);
    }
}

/// Исход команды взвода пришёл. Отказ/сбой не повторяется сам: желаемое не менялось, а кнопка записи честно
/// откажет с баннером «превью не готово» (`VideoCommandProblem::PreviewNotArmed`).
pub(super) fn on_arming_finished(
    ctx: &mut Ctx<'_>,
    kind: VideoCommandKind,
    id: VideoCommandId,
    outcome: &VideoCommandOutcome,
) {
    if is_arming_kind(kind) {
        let failed = !matches!(outcome, VideoCommandOutcome::Accepted);
        ctx.state.video.preview_arming.finished(id, failed);
    }
}

/// Служба пропала: желаемое попросим заново у свежей службы (после переустановки экрана).
pub(super) fn on_control_lost(ctx: &mut Ctx<'_>) {
    ctx.state.video.preview_arming.forget();
}

/// Команда управления взводом (а не записью).
pub(super) const fn is_arming_kind(kind: VideoCommandKind) -> bool {
    matches!(kind, VideoCommandKind::ArmPreview | VideoCommandKind::DisarmPreview)
}
