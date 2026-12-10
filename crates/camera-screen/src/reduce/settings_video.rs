//! Обработчики раздела `Settings → Video ›`: ввод чисел с клавиатуры и SAF-пикер USB OTG / папки.

use settings_contract::SettingChange;
use shell_contract::haptics::HapticPattern;
use shell_contract::saf_storage::{SafPickOutcome, SafPickRequestId, SafPickResult};
use shell_contract::text_input::{TextInputOutcome, TextInputResult, TextRequestId};
use video_contract::{StorageDestination, UriRef};

use super::Ctx;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::settings_page::{
    KeyboardEntry, NumericNotice, NumericNoticeKind, SafNotice, SafPickerTarget, SliderTarget, clamp_edge,
};
use crate::settings_view::{NumericInputFlow, SafPickFlow};

/// Нажатие на интерактивное значение слайдера: открывает цифровую клавиатуру.
///
/// Пока прежний запрос клавиатуры в пути (ждём номер или ответ), повторный тап ничего не открывает: двойной тап
/// не должен плодить диалоги и путать, чей ответ пришёл.
pub(super) fn on_slider_keyboard_requested(ctx: &mut Ctx<'_>, target: SliderTarget) -> ActionOutcome {
    if !ctx.state.is_settings_page_open() {
        return ActionOutcome::Rejected(Rejection::SettingsPageClosed);
    }
    if ctx.state.settings_view.numeric_input() != NumericInputFlow::Idle {
        return ActionOutcome::NoChange(NoChangeReason::RequestAlreadyInFlight);
    }
    let video = ctx.state.settings_view.video();
    ctx.state.settings_view.forget_numeric_notice_of(target);
    ctx.state
        .settings_view
        .set_numeric_input(NumericInputFlow::AwaitingId(target));
    ctx.emit(Effect::RequestText {
        purpose: target.text_purpose(),
        initial_text: target.initial_input_text(&video),
    });
    ActionOutcome::Applied
}

/// Платформа выдала номер запросу текста — если мы ждём ввод числа, забираем этот номер себе.
pub(super) fn try_claim_text_request_id(ctx: &mut Ctx<'_>, id: TextRequestId) -> bool {
    let NumericInputFlow::AwaitingId(target) = ctx.state.settings_view.numeric_input() else {
        return false;
    };
    ctx.state
        .settings_view
        .set_numeric_input(NumericInputFlow::Pending { id, target });
    true
}

/// Платформа отказалась показать клавиатуру — сбрасываем ожидание номера, если оно было из настроек.
pub(super) fn try_clear_text_request_not_sent(ctx: &mut Ctx<'_>) -> bool {
    if matches!(ctx.state.settings_view.numeric_input(), NumericInputFlow::AwaitingId(_)) {
        ctx.state.settings_view.set_numeric_input(NumericInputFlow::Idle);
        ctx.emit(Effect::Haptic(HapticPattern::Error));
        return true;
    }
    false
}

/// Ответ клавиатуры для числового поля настроек; `None` — номер не принадлежит настройкам.
pub(super) fn try_finish_numeric_input(ctx: &mut Ctx<'_>, result: &TextInputResult) -> Option<ActionOutcome> {
    let NumericInputFlow::Pending { id, target } = ctx.state.settings_view.numeric_input() else {
        return None;
    };
    if id != result.id {
        return None;
    }
    ctx.state.settings_view.set_numeric_input(NumericInputFlow::Idle);
    match &result.outcome {
        TextInputOutcome::Entered(text) => apply_keyboard_entry(ctx, target, target.keyboard_entry(text)),
        TextInputOutcome::Cancelled | TextInputOutcome::Superseded => {}
        TextInputOutcome::Unavailable => ctx.emit(Effect::Haptic(HapticPattern::Error)),
    }
    Some(ActionOutcome::Applied)
}

/// Применяет разобранный ввод (решение владельца 09.12.2026, пункт B): пусто — отмена без изменений; не число —
/// уведомление и хаптика ошибки; вне диапазона — значение у ближайшей границы и уведомление «Maximum …».
fn apply_keyboard_entry(ctx: &mut Ctx<'_>, target: SliderTarget, entry: KeyboardEntry) {
    match entry {
        KeyboardEntry::Empty => {}
        KeyboardEntry::NotANumber => {
            ctx.state.settings_view.set_numeric_notice(Some(NumericNotice {
                target,
                kind: NumericNoticeKind::NotANumber,
            }));
            ctx.emit(Effect::Haptic(HapticPattern::Error));
        }
        KeyboardEntry::Number(clamped) => {
            let notice = clamp_edge(clamped.clamp).map(|edge| NumericNotice {
                target,
                kind: NumericNoticeKind::Clamped {
                    edge,
                    applied: clamped.value,
                },
            });
            ctx.state.settings_view.set_numeric_notice(notice);
            ctx.emit(Effect::Settings(clamped.value.change()));
            ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
        }
    }
}

/// Нажатие на строку «Choose Folder...» / «Choose USB OTG...»: открывает системный SAF-пикер.
///
/// Пока прежний запрос пикера в пути (ждём номер или выбор), повторный тап — без последствий: двойной тап не
/// открывает второй пикер (Android отказал бы ему, а ответ первого потерялся бы).
pub(super) fn on_saf_picker_requested(ctx: &mut Ctx<'_>, target: SafPickerTarget) -> ActionOutcome {
    if !ctx.state.is_settings_page_open() {
        return ActionOutcome::Rejected(Rejection::SettingsPageClosed);
    }
    if ctx.state.settings_view.saf_pick() != SafPickFlow::Idle {
        return ActionOutcome::NoChange(NoChangeReason::RequestAlreadyInFlight);
    }
    let initial_tree_uri = match &ctx.state.settings_view.video().storage {
        StorageDestination::CustomSafFolder(uri) | StorageDestination::UsbOtgSaf(uri) => Some(uri.as_str().to_owned()),
        StorageDestination::DefaultMediaStore => None,
    };
    ctx.state.settings_view.set_saf_notice(None);
    ctx.state.settings_view.set_saf_pick(SafPickFlow::AwaitingId(target));
    ctx.emit(Effect::RequestSafDirectory {
        target,
        initial_tree_uri,
    });
    ActionOutcome::Applied
}

/// Платформа выдала номер запросу пикера. Номер берётся только в ожидании; повтор того же номера (или чужой номер,
/// когда пикер уже ждёт выбора) — без изменений.
pub(super) fn on_saf_request_issued(ctx: &mut Ctx<'_>, id: SafPickRequestId, target: SafPickerTarget) -> ActionOutcome {
    if !matches!(ctx.state.settings_view.saf_pick(), SafPickFlow::AwaitingId(_)) {
        return ActionOutcome::NoChange(NoChangeReason::StaleTextResult);
    }
    ctx.state
        .settings_view
        .set_saf_pick(SafPickFlow::Pending { id, target });
    ActionOutcome::Applied
}

pub(super) fn on_saf_request_not_sent(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if !matches!(ctx.state.settings_view.saf_pick(), SafPickFlow::AwaitingId(_)) {
        return ActionOutcome::NoChange(NoChangeReason::StaleTextResult);
    }
    ctx.state.settings_view.set_saf_pick(SafPickFlow::Idle);
    ctx.emit(Effect::Haptic(HapticPattern::Error));
    ActionOutcome::Applied
}

/// Ответ системного пикера. Принятый каталог становится местом записи; не принятый (отказ второй линии, ответ не на
/// наш запрос) не должен оставить за собой постоянное право Android — его отпускает [`release_unadopted_tree`].
pub(super) fn on_saf_picked(ctx: &mut Ctx<'_>, result: SafPickResult) -> ActionOutcome {
    let SafPickFlow::Pending { id, target } = ctx.state.settings_view.saf_pick() else {
        return on_unexpected_saf_result(ctx, result);
    };
    if id != result.id {
        return on_unexpected_saf_result(ctx, result);
    }
    ctx.state.settings_view.set_saf_pick(SafPickFlow::Idle);
    match result.outcome {
        SafPickOutcome::Selected {
            tree_uri,
            is_removable_usb,
            ..
        } => {
            // Платформа проверяет съёмность сама (W5); это вторая линия на случай платформы без проверки.
            if target == SafPickerTarget::UsbOtg && !is_removable_usb {
                release_unadopted_tree(ctx, tree_uri);
                reject_picked_folder(ctx, SafNotice::UsbDriveNotRemovable);
                return ActionOutcome::Applied;
            }
            let uri_ref = match UriRef::try_from(tree_uri.clone()) {
                Ok(uri_ref) => uri_ref,
                Err(_) => {
                    // Адрес не годится для настроек, но право на него платформа уже взяла: отпускаем по строке.
                    release_unadopted_tree(ctx, tree_uri);
                    reject_picked_folder(ctx, SafNotice::FolderUnavailable);
                    return ActionOutcome::Applied;
                }
            };
            let dest = match target {
                SafPickerTarget::CustomFolder => StorageDestination::CustomSafFolder(uri_ref),
                SafPickerTarget::UsbOtg => StorageDestination::UsbOtgSaf(uri_ref),
            };
            ctx.state.settings_view.set_saf_notice(None);
            // Вердикт владельца ещё впереди: если он откажет, право на этот каталог придётся отпустить.
            ctx.state.settings_view.propose_saf_tree(&tree_uri);
            ctx.emit(Effect::Settings(SettingChange::VideoStorageDestination(dest)));
            ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
        }
        SafPickOutcome::Cancelled => {}
        // Причина — типом: экран говорит своими словами из таблицы текстов, прозу платформы пишет журнал оболочки.
        // Отказ и `Unavailable` дерева не несут: платформа право не брала (или ответ потерян), отпускать нечего.
        SafPickOutcome::Rejected { cause } => reject_picked_folder(ctx, SafNotice::for_rejection(cause)),
        SafPickOutcome::Unavailable => reject_picked_folder(ctx, SafNotice::FolderUnavailable),
    }
    ActionOutcome::Applied
}

/// Ответ пикера, которого экран не ждёт (пикер не открыт, чужой номер). Применить его нельзя, но если в нём выбранный
/// каталог, платформа уже взяла на него право — его надо отпустить, иначе право утечёт.
fn on_unexpected_saf_result(ctx: &mut Ctx<'_>, result: SafPickResult) -> ActionOutcome {
    if let SafPickOutcome::Selected { tree_uri, .. } = result.outcome
        && release_unadopted_tree(ctx, tree_uri)
    {
        return ActionOutcome::Applied;
    }
    ActionOutcome::NoChange(NoChangeReason::StaleTextResult)
}

/// Просит отпустить право на каталог, который экран не принял местом записи. `true` — просьба выдана.
///
/// Охрана: каталог, который и есть действующее место записи, не отпускается никогда (пользователь выбрал ту же
/// папку заново, а проверка её отвергла: рабочее право не должно умереть вместе с отказом). Пустой адрес отпускать
/// нечем.
fn release_unadopted_tree(ctx: &mut Ctx<'_>, tree_uri: String) -> bool {
    if tree_uri.trim().is_empty() || ctx.state.settings_view.storage_uses_tree(&tree_uri) {
        return false;
    }
    ctx.emit(Effect::ReleaseSafGrant { tree_uri });
    true
}

/// Владелец настроек отверг смену места записи после удачного пикера: платформа право на выбранный каталог уже
/// взяла, а местом записи он не стал — отпускаем (с той же охраной рабочего места, что и [`release_unadopted_tree`]).
pub(super) fn release_rejected_saf_proposal(ctx: &mut Ctx<'_>) {
    if let Some(tree_uri) = ctx.state.settings_view.take_rejected_saf_proposal() {
        release_unadopted_tree(ctx, tree_uri);
    }
}

/// Новый снимок настроек мог убрать каталог SAF из места записи: его постоянное право больше не нужно.
/// Какой каталог выпал, решает `SettingsView` (см. `settings_view::storage_watch`); здесь только эффект.
pub(super) fn release_unused_saf_tree(ctx: &mut Ctx<'_>) {
    if let Some(tree_uri) = ctx.state.settings_view.take_unused_saf_tree() {
        ctx.emit(Effect::ReleaseSafGrant { tree_uri });
    }
}

/// Выбранный каталог не взят: уведомление и хаптика ошибки.
fn reject_picked_folder(ctx: &mut Ctx<'_>, notice: SafNotice) {
    ctx.state.settings_view.set_saf_notice(Some(notice));
    ctx.emit(Effect::Haptic(HapticPattern::Error));
}

#[cfg(test)]
#[path = "settings_video_tests.rs"]
mod tests;
