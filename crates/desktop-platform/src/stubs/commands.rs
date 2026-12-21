//! Команды оболочки на ПК: разрешение камеры по политике, остальное — честные отказы.
//!
//! Решения по исходам (`ShellCommands`):
//! * разрешение камеры — по [`PermissionPolicy`], которую можно сменить на лету через
//!   [`PermissionPolicyHandle`]; ответ приходит событием `ShellEvent::CameraPermission`, как у телефона;
//! * галерея — `Queued` и следом `PlatformCommandFailed(OpenSystemGallery)`: контракт сам
//!   называет этот путь для «нет приложения галереи»;
//! * частота экрана — `Rejected` с именованным кодом: ПК её не меняет, а `Applied` и
//!   `DeferredUntilSurface` обещали бы обратное;
//! * удержание экрана — `Queued` + отказ `KeepScreenOn` (композитор ПК сам решает про гашение).

use std::sync::{Arc, Mutex, PoisonError};

use shell_contract::commands::{
    CommandOutcome, FrameRate, FrameRateOutcome, PlatformCommand, ScreenWake, ShellCommands,
};
use shell_contract::event::ShellEvent;
use shell_contract::permission::CameraPermission;

use super::refusal::{CommandRefusals, command_outcome_of};
use crate::run_journal::{StubOutcome, StubService};

/// Код отказа частоты экрана: `EOPNOTSUPP` Linux (95) со знаком минус, как отрицательные коды NDK.
pub const FRAME_RATE_UNSUPPORTED_STATUS: i32 = -95;

/// Что отвечает заглушка на запрос разрешения камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionPolicy {
    /// Разрешение выдано (по умолчанию в приложении на ПК).
    Granted,
    /// Разрешение отклонено — для проверки экрана «нет доступа к камере».
    Denied,
}

/// Общий хэндл политики: инструмент меняет её, пока приложение работает.
#[derive(Debug, Clone)]
pub struct PermissionPolicyHandle {
    policy: Arc<Mutex<PermissionPolicy>>,
}

impl PermissionPolicyHandle {
    pub fn new(initial: PermissionPolicy) -> Self {
        Self {
            policy: Arc::new(Mutex::new(initial)),
        }
    }

    /// Текущая политика.
    pub fn get(&self) -> PermissionPolicy {
        *self.policy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Меняет политику; действует на следующий запрос разрешения.
    pub fn set(&self, policy: PermissionPolicy) {
        *self.policy.lock().unwrap_or_else(PoisonError::into_inner) = policy;
    }
}

/// Команды оболочки ПК.
pub struct DesktopShellCommands {
    refusals: CommandRefusals,
    permission: PermissionPolicyHandle,
}

impl DesktopShellCommands {
    pub fn new(refusals: CommandRefusals, permission: PermissionPolicyHandle) -> Self {
        Self { refusals, permission }
    }
}

impl ShellCommands for DesktopShellCommands {
    fn request_camera_permission(&self) -> CommandOutcome {
        let (answer, outcome_in_journal, detail) = match self.permission.get() {
            PermissionPolicy::Granted => (CameraPermission::Granted, StubOutcome::Granted, "политика: выдано"),
            PermissionPolicy::Denied => (CameraPermission::Denied, StubOutcome::Denied, "политика: отказ"),
        };
        let delivery = self.refusals.send_event(ShellEvent::CameraPermission(answer));
        let command_outcome = command_outcome_of(delivery);
        // Если ответ не дошёл, в журнале это сбой, а не «разрешение выдано».
        let journaled = if command_outcome == CommandOutcome::Queued {
            outcome_in_journal
        } else {
            StubOutcome::Failed
        };
        self.refusals
            .journal()
            .record(StubService::Permissions, "request_camera_permission", detail, journaled);
        command_outcome
    }

    fn set_preferred_frame_rate(&self, rate: FrameRate) -> FrameRateOutcome {
        self.refusals.journal().record(
            StubService::ScreenRefreshRate,
            "set_preferred_frame_rate",
            &format!("{} Гц", rate.hertz()),
            StubOutcome::Unsupported,
        );
        FrameRateOutcome::Rejected {
            status: FRAME_RATE_UNSUPPORTED_STATUS,
        }
    }

    fn open_system_gallery(&self) -> CommandOutcome {
        self.refusals.refuse(
            StubService::Gallery,
            "open_system_gallery",
            "",
            PlatformCommand::OpenSystemGallery,
            "системной галереи на ПК нет",
        )
    }

    fn keep_screen_on(&self, wake: ScreenWake) -> CommandOutcome {
        let detail = match wake {
            ScreenWake::KeepOn => "keep_on",
            ScreenWake::AllowSleep => "allow_sleep",
        };
        self.refusals.refuse(
            StubService::ScreenWake,
            "keep_screen_on",
            detail,
            PlatformCommand::KeepScreenOn,
            "гашением экрана на ПК управляет композитор",
        )
    }
}
