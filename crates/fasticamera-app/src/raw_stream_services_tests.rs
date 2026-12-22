use std::sync::Mutex;

use super::*;

/// Счётчики, которые тест выставляет вручную.
#[derive(Default)]
struct ScriptedCounters(Mutex<RawStreamCounters>);

impl RawStreamCounterSource for ScriptedCounters {
    fn counters(&self) -> RawStreamCounters {
        *self.0.lock().expect("замок")
    }

    fn hub_lock_counters(&self) -> HubLockCounters {
        HubLockCounters::default()
    }
}

#[test]
fn detached_services_have_zero_counters_and_a_disarmed_probe() {
    let services = RawStreamServices::detached();
    assert_eq!(services.counters(), RawStreamCounters::default());
    assert_eq!(services.cpu_probe_mode(), CpuProbeMode::Disarmed);
}

#[test]
fn counters_follow_the_underlying_source_live() {
    let source = Arc::new(ScriptedCounters::default());
    let services = RawStreamServices::new(
        source.clone(),
        CpuAccessProbe::disarmed(),
        Arc::new(PortClocks::system()),
        RawFrameStreamConfig::default(),
    );
    assert_eq!(services.counters().frames_offered, 0);
    source.0.lock().expect("замок").frames_offered = 17;
    assert_eq!(services.counters().frames_offered, 17);
}

#[test]
fn probe_switch_is_shared_with_the_backend_handle_and_can_be_disarmed_twice() {
    // Бэкенд держит клон той же ручки: переключение сервиса должно быть ему видно.
    let backend_handle = CpuAccessProbe::disarmed();
    let services = RawStreamServices::new(
        Arc::new(NoStreamCounters),
        backend_handle.clone(),
        Arc::new(PortClocks::system()),
        RawFrameStreamConfig::default(),
    );
    services.arm_cpu_probe();
    assert_eq!(backend_handle.mode(), CpuProbeMode::CopyFirstRow);
    services.disarm_cpu_probe();
    services.disarm_cpu_probe();
    assert_eq!(backend_handle.mode(), CpuProbeMode::Disarmed);
}

#[test]
fn pool_plan_upper_bound_follows_the_stream_config() {
    let config = RawFrameStreamConfig {
        viewfinder_render_holds: 2,
        max_pending_frames: 3,
        pool_slack: 1,
        snapshot_ring_budget_bytes: 0,
        snapshot_ring_max_frames: 30,
        ..RawFrameStreamConfig::default()
    };
    let services = RawStreamServices::new(
        Arc::new(NoStreamCounters),
        CpuAccessProbe::disarmed(),
        Arc::new(PortClocks::system()),
        config.clone(),
    );
    let plan = services.pool_plan_upper_bound();
    // Верхняя оценка обеих политик: max(1, max_queued = 2) + два кадра у рендера.
    assert_eq!(plan.viewfinder, config.viewfinder_pool_cells());
    assert_eq!(plan.viewfinder, 4, "очередь джиттер-буфера (2) + два кадра у рендера");
    assert_eq!(plan.snapshot_ring, 0, "нулевой бюджет — кольца нет");
    assert_eq!(plan.reader_max_images(), 4 + 3 + 1);

    let with_ring = RawStreamServices::new(
        Arc::new(NoStreamCounters),
        CpuAccessProbe::disarmed(),
        Arc::new(PortClocks::system()),
        RawFrameStreamConfig {
            snapshot_ring_budget_bytes: 1,
            ..config
        },
    );
    assert_eq!(with_ring.pool_plan_upper_bound().snapshot_ring, 30);
    // Удержания снимков входят в maxImages только вместе с кольцом (решение 139 + 4 кадра разбега DN81).
    assert_eq!(with_ring.pool_plan_upper_bound().snapshot_capture_holds, 6);
    assert_eq!(
        with_ring.pool_plan_upper_bound().reader_max_images(),
        4 + 3 + 30 + 6 + 1
    );

    // Решение 139 + сессия 10 denoise: по умолчанию кольцо включено, 12 кадров + 6 удержаний снимков (2 активных + 4 разбега).
    let defaults = RawStreamServices::new(
        Arc::new(NoStreamCounters),
        CpuAccessProbe::disarmed(),
        Arc::new(PortClocks::system()),
        RawFrameStreamConfig::default(),
    )
    .pool_plan_upper_bound();
    assert_eq!((defaults.snapshot_ring, defaults.snapshot_capture_holds), (12, 6));
    assert_eq!(defaults.reader_max_images(), 4 + 2 + 12 + 6 + 1);
}
