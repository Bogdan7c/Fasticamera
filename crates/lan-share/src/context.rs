//! Общее состояние сервера, которое делят поток приёма и потоки соединений.

use std::sync::Arc;

use crate::config::LanShareConfig;
use crate::registry::ConnectionRegistry;
use crate::service::LanService;
use crate::stats::StatsCounters;
use crate::stop_signal::StopSignal;

/// Всё, что нужно потокам сервера и что не меняется после запуска (кроме счётчиков и сигнала).
pub(crate) struct ServerContext {
    pub(crate) config: LanShareConfig,
    pub(crate) services: Vec<Arc<dyn LanService>>,
    pub(crate) stop: StopSignal,
    pub(crate) registry: Arc<ConnectionRegistry>,
    pub(crate) stats: StatsCounters,
}

impl ServerContext {
    pub(crate) fn new(config: LanShareConfig, services: Vec<Arc<dyn LanService>>) -> Arc<Self> {
        let registry = ConnectionRegistry::new(config.max_connections);
        Arc::new(Self {
            config,
            services,
            stop: StopSignal::new(),
            registry,
            stats: StatsCounters::default(),
        })
    }
}
