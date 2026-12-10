//! Тесты команды «начать окно замера»: доставка в ящик потока рендера, отказ при мёртвом потоке и при поднявшемся
//! без рендера приложении, и то, что команда НЕ ставит учёт «сценарий трогал рендер».

use std::sync::Arc;

use render_loop::config::RenderLoopConfig;
use render_loop::mailbox::{InboxEvent, render_mailbox};
use render_loop::path_timing::TimingCommand;

use crate::gpu_services::{GpuServices, UnavailableDiagnostics, ValidationState};
use crate::gpu_test_support::{FakeRenderStatus, presenting_status};
use crate::viewfinder_control::{ControlDelivery, InboxRenderControl, RenderControl, UnavailableRenderControl};

fn gpu_with(control: Arc<dyn RenderControl>) -> GpuServices {
    GpuServices::new(
        FakeRenderStatus::live(presenting_status(), ValidationState::Enabled),
        Arc::new(UnavailableDiagnostics::new("не нужны")),
        RenderLoopConfig::default(),
        control,
    )
}

#[test]
fn the_window_command_reaches_the_render_thread_mailbox_exactly_once() {
    let (inbox, receiver) = render_mailbox();
    let gpu = gpu_with(Arc::new(InboxRenderControl::new(inbox)));

    assert_eq!(gpu.start_video_path_timing_window(), ControlDelivery::Delivered);

    let batch = receiver.take_pending();
    let commands: Vec<&InboxEvent> = batch.events.iter().map(|stamped| &stamped.event).collect();
    assert_eq!(commands.len(), 1, "одна просьба — одно событие: {commands:?}");
    assert!(
        matches!(commands[0], InboxEvent::Timing(TimingCommand::StartWindow)),
        "{commands:?}"
    );
}

#[test]
fn a_finished_render_thread_is_reported_as_gone_not_as_delivered() {
    let (inbox, receiver) = render_mailbox();
    let gpu = gpu_with(Arc::new(InboxRenderControl::new(inbox)));
    drop(receiver);

    assert_eq!(gpu.start_video_path_timing_window(), ControlDelivery::RenderGone);
}

#[test]
fn without_a_render_thread_the_refusal_carries_the_reason() {
    let gpu = gpu_with(Arc::new(UnavailableRenderControl::new("GPU не поднялся")));

    match gpu.start_video_path_timing_window() {
        ControlDelivery::RenderUnavailable { reason } => assert_eq!(reason, "GPU не поднялся"),
        other => panic!("ожидался отказ с причиной, а не {other:?}"),
    }
}

/// Управление рендером без измерителя (старые фейки) не должно молча «принимать» окно.
#[test]
fn a_control_without_the_meter_refuses_instead_of_pretending() {
    struct NoMeter;
    impl RenderControl for NoMeter {
        fn adjust(&self, _adjustment: crate::viewfinder_control::RenderAdjustment) -> ControlDelivery {
            ControlDelivery::Delivered
        }
        fn ui_overlay(&self, _command: render_loop::ui_overlay::UiOverlayCommand) -> ControlDelivery {
            ControlDelivery::Delivered
        }
    }
    let gpu = gpu_with(Arc::new(NoMeter));

    assert!(matches!(
        gpu.start_video_path_timing_window(),
        ControlDelivery::RenderUnavailable { .. }
    ));
}

/// Оболочка, которой ничего не нужно: возврат рендера не должен просить у неё ни одной команды.
struct SilentShell;

impl shell_contract::commands::ShellCommands for SilentShell {
    fn request_camera_permission(&self) -> shell_contract::commands::CommandOutcome {
        panic!("окно замера не должно просить разрешение камеры")
    }

    fn set_preferred_frame_rate(
        &self,
        _rate: shell_contract::commands::FrameRate,
    ) -> shell_contract::commands::FrameRateOutcome {
        panic!("окно замера не должно менять частоту экрана")
    }

    fn open_system_gallery(&self) -> shell_contract::commands::CommandOutcome {
        panic!("окно замера не должно открывать галерею")
    }

    fn keep_screen_on(&self, _wake: shell_contract::commands::ScreenWake) -> shell_contract::commands::CommandOutcome {
        panic!("окно замера не должно трогать гашение экрана")
    }
}

#[test]
fn starting_a_window_does_not_mark_any_render_setting_as_touched() {
    let (inbox, _receiver) = render_mailbox();
    let gpu = gpu_with(Arc::new(InboxRenderControl::new(inbox)));

    assert_eq!(gpu.start_video_path_timing_window(), ControlDelivery::Delivered);
    let restored = gpu.render_scenario_ended(&SilentShell);

    assert!(
        restored.is_empty(),
        "возвращать нечего: окно замера ничего не меняет: {restored:?}"
    );
}
