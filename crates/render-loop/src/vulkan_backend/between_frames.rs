//! Подготовка объектов бэкенда МЕЖДУ кадрами: приборы, рендер UI, отзыв запроса приборов при уходе источника UI.
//!
//! Вынесено из `vulkan_backend.rs` без изменения поведения (предел размера модуля): все три метода — «сделать работу
//! сейчас, не внутри записи кадра», у них общая причина (создание объектов в кадре рвёт vsync).

use super::{LOG_TARGET, VulkanDisplayBackend, camera};

impl VulkanDisplayBackend {
    /// Источник UI ушёл (снят, заменён, сломался) — запрос цветовых приборов отзывается: картинку прибора рисовать
    /// некому, а считать её впустую нельзя (инвариант «закрытые приборы ничего не стоят»). Отзыв идёт через владельца
    /// запроса (`ViewfinderSettings`), затем свежие настройки уходят в живую сессию показа, а СВЕЖИЙ запрос (без
    /// источника — «закрыто») сразу попадает в `ScopePass`: набор выводится сейчас, а не на следующем кадре (кадров
    /// может не быть: пауза), и никакой путь подготовки не построит объекты по устаревшему запросу.
    pub(super) fn withdraw_scopes_if_ui_source_left(&mut self) {
        if !self.ui_overlay.take_source_lifetime_ended() {
            return;
        }
        if self.viewfinder_settings.withdraw_scopes() == camera::ScopeWithdrawal::Withdrawn {
            self.scope_withdrawals += 1;
            if let Some(display) = self.attached.as_mut() {
                display.apply_viewfinder_settings(self.viewfinder_settings.clone());
            }
        }
        self.prepare_scopes_between_frames();
    }

    /// Готовит объекты цветовых приборов МЕЖДУ кадрами (набор GPU и картинка под размер запроса), а не внутри записи
    /// кадра: создание пайплайнов в кадре рвёт vsync (то же правило, что у рендера UI). Зовётся после команды,
    /// подключения и конца кадра; когда готовить нечего, стоит несколько сравнений.
    pub(super) fn prepare_scopes_between_frames(&mut self) {
        let demand = self
            .viewfinder_settings
            .effective_scope_demand(self.ui_overlay.source_presence());
        if let Some(display) = self.attached.as_mut() {
            display.prepare_scopes(demand);
        }
    }

    /// Создать рендер UI сразу при установке источника — МЕЖДУ кадрами, а не в первом кадре с UI:
    /// конвейеры и загрузка атласа (блокирующая) заняли бы время записи кадра и сорвали бы его vsync
    /// (ревью сессии 11). Цели показа ещё нет (surface не прикреплён) — рендер создастся лениво в
    /// первом кадре, как раньше; отказ здесь не фатален: запись кадра повторит попытку и учтёт ошибку.
    pub(super) fn prepare_ui_renderer_between_frames(&mut self) {
        let Some(display) = self.attached.as_mut() else {
            return;
        };
        if let Err(error) = display.prepare_ui_overlay() {
            tracing::warn!(target: LOG_TARGET, %error, "рендер UI не создан при установке источника: повтор в кадре");
        }
    }
}
