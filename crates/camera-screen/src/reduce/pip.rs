//! Чистые переходы режима `Dual-Cam` PiP в редьюсере `camera-screen`.
//!
//! Обрабатывает включение режима, перетаскивание, щипок (`18%..45%`), двойной тап для свапа
//! камер (`FrontInPip ↔ RearInPip`), физику пружины на `Tick` и синхронизацию со снимком настроек.

use settings_contract::{DualCamToggle, FrontMirror, SettingChange, SettingsSnapshot};
use shell_contract::clock::MonotonicNanos;
use shell_contract::haptics::HapticPattern;
use ui_core::geometry::Point;
use video_contract::{
    DualCamWindowSource, MAX_PIP_SCALE, MIN_PIP_SCALE, NormalizedCoord, PipSafeMargins, PipScale, clamp_pip_geometry,
    settle_pip_on_release,
};

use super::Ctx;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::pip::{FALLBACK_FRAME_HEIGHT_PT, FALLBACK_FRAME_WIDTH_PT};

const NANOS_PER_SEC: f32 = 1_000_000_000.0;

fn frame_dimensions_pt(ctx: &Ctx<'_>) -> (f32, f32) {
    ctx.state
        .frame_rect_in_surface()
        .filter(|rect| rect.size.width > 0.0 && rect.size.height > 0.0)
        .map_or((FALLBACK_FRAME_WIDTH_PT, FALLBACK_FRAME_HEIGHT_PT), |rect| {
            (rect.size.width as f32, rect.size.height as f32)
        })
}

fn emit_render_if_changed(ctx: &mut Ctx<'_>, prev: crate::effect::DualCamRenderIntent) {
    let next = ctx.state.pip.render_intent();
    if next != prev {
        ctx.emit(Effect::UpdateDualCamRender(next));
    }
}

/// Включение или выключение режима `Dual-Cam` — **единственный** путь для всех входов: кнопки `Dual-Cam` на верхней
/// панели VIDEO (`ScreenAction::DualCamToggled`), пункта меню инструментов (`ToolOption::DualCam`) и значка ряда.
///
/// Вторую камеру и композицию включает ТОЛЬКО взвод превью: здесь меняется настройка (`Effect::Settings`), а сверка
/// взвода (`reduce/video_sync_arming.rs`) отправит `ArmPreview` с новой спецификацией. Отдельного эффекта «включить
/// вторую камеру» нет — второго пути включения не существует.
///
/// Во время записи (и пока старт ждёт подтверждения рекордера) переключать нельзя: режим меняет набор камер и
/// формат потока записи, а идущий ролик параметры не меняет.
pub(super) fn on_toggle(ctx: &mut Ctx<'_>, toggle: DualCamToggle) -> ActionOutcome {
    if ctx.state.shutter.is_video_active() || ctx.state.video.is_start_pending() {
        return ActionOutcome::Rejected(Rejection::RecordingInProgress);
    }
    let enabled = toggle.is_enabled();
    if ctx.state.pip.enabled == enabled {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    let prev_render = ctx.state.pip.render_intent();
    ctx.state.pip.enabled = enabled;
    ctx.state.pip.active_drag = false;
    ctx.state.pip.active_pinch = false;
    ctx.state.pip.pinch_base_scale = None;
    ctx.state.pip.settling = false;
    ctx.state.pip.spring.snap_to(ctx.state.pip.current);

    let prev_fps = ctx.state.effective_video_fps();
    let mut hypothetical = ctx.state.settings_view.video();
    hypothetical.dual_cam.enabled = toggle;
    let (next_fps, _) = crate::video::facts::resolve_effective_fps(&hypothetical, ctx.state.zoom.facing());
    emit_render_if_changed(ctx, prev_render);
    ctx.emit(Effect::Settings(SettingChange::VideoDualCamEnabled(toggle)));
    if next_fps != prev_fps {
        super::video::sync_manual_shutter_to_fps(ctx, next_fps);
    }
    ActionOutcome::Applied
}

/// Начало перетаскивания карточки PiP.
pub(super) fn on_drag_began(ctx: &mut Ctx<'_>, point: Point, at: MonotonicNanos) -> ActionOutcome {
    if !ctx.state.pip.enabled {
        return ActionOutcome::NoChange(NoChangeReason::PipNotActive);
    }
    if ctx.state.layout().is_some() && !ctx.state.is_pip_hit(point) {
        return ActionOutcome::NoChange(NoChangeReason::TapOutsideFrame);
    }
    ctx.state.pip.active_drag = true;
    ctx.state.pip.settling = false;
    ctx.state.pip.last_tick = Some(at);
    ctx.state.pip.spring.snap_to(ctx.state.pip.current);
    ActionOutcome::Applied
}

/// Сдвиг карточки PiP за пальцем (приращение в pt).
pub(super) fn on_dragged(ctx: &mut Ctx<'_>, delta_x_pt: f32, delta_y_pt: f32, at: MonotonicNanos) -> ActionOutcome {
    if !ctx.state.pip.enabled {
        return ActionOutcome::NoChange(NoChangeReason::PipNotActive);
    }
    if !delta_x_pt.is_finite() || !delta_y_pt.is_finite() {
        return ActionOutcome::Rejected(Rejection::InvalidZoomInput);
    }
    let (frame_w, frame_h) = frame_dimensions_pt(ctx);
    let prev_render = ctx.state.pip.render_intent();
    let mut moved = ctx.state.pip.current;
    let next_x = (moved.center_x.value() + delta_x_pt / frame_w).clamp(0.0, 1.0);
    let next_y = (moved.center_y.value() + delta_y_pt / frame_h).clamp(0.0, 1.0);
    moved.center_x = NormalizedCoord::try_new(next_x).unwrap_or(moved.center_x);
    moved.center_y = NormalizedCoord::try_new(next_y).unwrap_or(moved.center_y);
    let clamped = clamp_pip_geometry(moved, frame_w, frame_h, PipSafeMargins::default());

    ctx.state.pip.active_drag = true;
    ctx.state.pip.settling = false;
    ctx.state.pip.last_tick = Some(at);
    ctx.state.pip.current = clamped;
    ctx.state.pip.spring.snap_to(clamped);
    emit_render_if_changed(ctx, prev_render);
    ActionOutcome::Applied
}

/// Отпускание карточки PiP: вычисляем цель доводки (`settle_pip_on_release`) и включаем пружину.
pub(super) fn on_drag_ended(ctx: &mut Ctx<'_>, at: MonotonicNanos) -> ActionOutcome {
    if !ctx.state.pip.enabled {
        ctx.state.pip.active_drag = false;
        return ActionOutcome::NoChange(NoChangeReason::PipNotActive);
    }
    if !ctx.state.pip.active_drag {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    ctx.state.pip.active_drag = false;
    begin_spring_settle(ctx, at);
    ActionOutcome::Applied
}

/// Начало щипка по карточке PiP.
pub(super) fn on_pinch_began(ctx: &mut Ctx<'_>, at: MonotonicNanos) -> ActionOutcome {
    if !ctx.state.pip.enabled {
        return ActionOutcome::NoChange(NoChangeReason::PipNotActive);
    }
    ctx.state.pip.active_pinch = true;
    ctx.state.pip.settling = false;
    ctx.state.pip.pinch_base_scale = Some(ctx.state.pip.current.width_fraction.value());
    ctx.state.pip.last_tick = Some(at);
    ctx.state.pip.spring.snap_to(ctx.state.pip.current);
    ActionOutcome::Applied
}

/// Изменение масштаба карточки PiP щипком (`scale` относительно начала жеста, диапазон `0.18..0.45`).
pub(super) fn on_pinch_changed(ctx: &mut Ctx<'_>, scale: f64, at: MonotonicNanos) -> ActionOutcome {
    if !scale.is_finite() || scale <= 0.0 {
        return ActionOutcome::Rejected(Rejection::InvalidZoomInput);
    }
    if !ctx.state.pip.enabled {
        return ActionOutcome::NoChange(NoChangeReason::PipNotActive);
    }
    let base = ctx
        .state
        .pip
        .pinch_base_scale
        .unwrap_or_else(|| ctx.state.pip.current.width_fraction.value());
    let (frame_w, frame_h) = frame_dimensions_pt(ctx);
    let prev_render = ctx.state.pip.render_intent();

    let clamped_fraction = ((base as f64) * scale).clamp(f64::from(MIN_PIP_SCALE), f64::from(MAX_PIP_SCALE)) as f32;
    let mut scaled = ctx.state.pip.current;
    if let Ok(width_fraction) = PipScale::try_new(clamped_fraction) {
        scaled.width_fraction = width_fraction;
    }
    let clamped = clamp_pip_geometry(scaled, frame_w, frame_h, PipSafeMargins::default());

    ctx.state.pip.active_pinch = true;
    ctx.state.pip.settling = false;
    ctx.state.pip.pinch_base_scale = Some(base);
    ctx.state.pip.last_tick = Some(at);
    ctx.state.pip.current = clamped;
    ctx.state.pip.spring.snap_to(clamped);
    emit_render_if_changed(ctx, prev_render);
    ActionOutcome::Applied
}

/// Завершение щипка по карточке PiP.
pub(super) fn on_pinch_ended(ctx: &mut Ctx<'_>, at: MonotonicNanos) -> ActionOutcome {
    ctx.state.pip.pinch_base_scale = None;
    if !ctx.state.pip.enabled {
        ctx.state.pip.active_pinch = false;
        return ActionOutcome::NoChange(NoChangeReason::PipNotActive);
    }
    if !ctx.state.pip.active_pinch {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    ctx.state.pip.active_pinch = false;
    begin_spring_settle(ctx, at);
    ActionOutcome::Applied
}

/// Двойной тап по карточке PiP: меняет местами фронтальную и заднюю камеры (`FrontInPip ↔ RearInPip`).
pub(super) fn on_double_tap(ctx: &mut Ctx<'_>, point: Point, _at: MonotonicNanos) -> ActionOutcome {
    if !ctx.state.pip.enabled {
        return ActionOutcome::NoChange(NoChangeReason::PipNotActive);
    }
    if ctx.state.layout().is_some() && !ctx.state.is_pip_hit(point) {
        return ActionOutcome::NoChange(NoChangeReason::TapOutsideFrame);
    }
    let prev_render = ctx.state.pip.render_intent();
    let next_source = match ctx.state.pip.current.window_source {
        DualCamWindowSource::FrontInPip => DualCamWindowSource::RearInPip,
        DualCamWindowSource::RearInPip => DualCamWindowSource::FrontInPip,
    };
    ctx.state.pip.current.window_source = next_source;
    let mut target = ctx.state.pip.spring.target();
    target.window_source = next_source;
    ctx.state.pip.spring.set_target(target);
    if !ctx.state.pip.settling {
        ctx.state.pip.spring.snap_to(ctx.state.pip.current);
    }
    emit_render_if_changed(ctx, prev_render);
    ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
    ctx.emit(Effect::Settings(SettingChange::VideoDualCamPip(target)));
    ActionOutcome::Applied
}

/// Запускает доводку пружины к безопасным краям и сохраняет целевую геометрию в настройки.
fn begin_spring_settle(ctx: &mut Ctx<'_>, at: MonotonicNanos) {
    let (frame_w, frame_h) = frame_dimensions_pt(ctx);
    let prev_render = ctx.state.pip.render_intent();
    let settled = settle_pip_on_release(ctx.state.pip.current, frame_w, frame_h, PipSafeMargins::default());
    ctx.state.pip.last_tick = Some(at);
    ctx.state.pip.spring.set_target(settled);
    if ctx.state.pip.spring.is_settled() {
        ctx.state.pip.current = settled;
        ctx.state.pip.spring.snap_to(settled);
        ctx.state.pip.settling = false;
        emit_render_if_changed(ctx, prev_render);
    } else {
        ctx.state.pip.settling = true;
    }
    ctx.emit(Effect::Settings(SettingChange::VideoDualCamPip(settled)));
}

/// Продвигает пружину доводки PiP на `Tick` и отправляет в рендер промежуточные кадры.
pub(super) fn on_tick(ctx: &mut Ctx<'_>, now: MonotonicNanos) {
    // В покое состояние трогать нельзя: «пустой» тик обязан вернуть `NoChange` (`reduce/mod.rs`).
    if !ctx.state.pip.settling || !ctx.state.pip.enabled {
        return;
    }
    let dt_s = ctx.state.pip.last_tick.map_or(0.0, |prev| {
        (now.as_nanos().saturating_sub(prev.as_nanos()) as f32) / NANOS_PER_SEC
    });
    ctx.state.pip.last_tick = Some(now);
    if dt_s <= 0.0 {
        return;
    }
    let prev_render = ctx.state.pip.render_intent();
    let mut advanced = ctx.state.pip.spring.advance(dt_s);
    // Пружина интерполирует центр/размер, при этом аспект и активный источник окна сохраняются из `current`.
    advanced.aspect = ctx.state.pip.current.aspect;
    advanced.window_source = ctx.state.pip.current.window_source;
    ctx.state.pip.current = advanced;
    if ctx.state.pip.spring.is_settled() {
        let mut target = ctx.state.pip.spring.target();
        target.aspect = ctx.state.pip.current.aspect;
        target.window_source = ctx.state.pip.current.window_source;
        ctx.state.pip.current = target;
        ctx.state.pip.spring.snap_to(target);
        ctx.state.pip.settling = false;
        ctx.state.pip.last_tick = None;
    }
    emit_render_if_changed(ctx, prev_render);
}

/// Синхронизирует состояние PiP с новым снимком настроек (`DualCamToggle`, `PipAspectRatio`, `FrontMirror`).
pub(super) fn on_settings_snapshot(ctx: &mut Ctx<'_>, snapshot: &SettingsSnapshot) {
    let prev_render = ctx.state.pip.render_intent();

    let dual_cam = &snapshot.settings.video.dual_cam;
    let next_enabled = dual_cam.enabled.is_enabled();
    let next_mirror = snapshot.settings.photo.mirror_front == FrontMirror::LikePreview;

    ctx.state.pip.enabled = next_enabled;
    ctx.state.pip.mirror_front_in_output = next_mirror;

    let pip_changed_in_snapshot = ctx.state.pip.last_snapshot_pip != Some(dual_cam.pip);
    if pip_changed_in_snapshot {
        ctx.state.pip.last_snapshot_pip = Some(dual_cam.pip);
        if ctx.state.pip.is_interacting() || ctx.state.pip.settling {
            // Не прерываем активный палец смещением, но уважаем смену формы карточки из настроек.
            ctx.state.pip.current.aspect = dual_cam.pip.aspect;
            let mut target = ctx.state.pip.spring.target();
            target.aspect = dual_cam.pip.aspect;
            ctx.state.pip.spring.set_target(target);
        } else {
            ctx.state.pip.current = dual_cam.pip;
            ctx.state.pip.spring.snap_to(dual_cam.pip);
        }
    } else if !ctx.state.pip.is_interacting() && !ctx.state.pip.settling {
        ctx.state.pip.current.aspect = dual_cam.pip.aspect;
    }

    if !next_enabled {
        ctx.state.pip.active_drag = false;
        ctx.state.pip.active_pinch = false;
        ctx.state.pip.pinch_base_scale = None;
        ctx.state.pip.settling = false;
    }

    emit_render_if_changed(ctx, prev_render);
}
