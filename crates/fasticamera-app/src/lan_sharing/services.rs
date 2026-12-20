//! Набор служб сервера раздачи: сцены и проба скорости. Здесь же шов под будущие живые потоки.
//!
//! Сервер спрашивает службы по порядку, первая ответившая решает. Живой поток (RAW, обработанная картинка,
//! веб-камера) добавляется СЛУЖБОЙ в этот список, без правки сервера и службы сцен (см. `lan-share/PROTOCOL.md`,
//! раздел 6). Ничего из будущего здесь не реализовано.

use std::sync::Arc;

use lan_share::{LanService, SceneFilesService, SceneShelf, ShareIdentity, ThroughputProbeService};

/// Службы для одного запуска сервера.
pub(super) fn build_services(shelf: &Arc<dyn SceneShelf>, identity: &ShareIdentity) -> Vec<Arc<dyn LanService>> {
    vec![
        Arc::new(SceneFilesService::new(Arc::clone(shelf), identity.clone())),
        Arc::new(ThroughputProbeService::new()),
    ]
}
