//! Диагностические срезы `CameraScreenService` для сценариев и тестов (выделены из `camera_screen_service`,
//! сессия F1: разгрузка файла до мягкого предела 700 строк).
//!
//! Только чтение: методы отдают снимки состояния экрана, журнал снимков и счётчики восстановления и ничего не
//! меняют. Публичный API сервиса остаётся прежним: это второй `impl`-блок того же типа.

use super::*;

impl CameraScreenService {
    pub fn status(&self) -> &CameraScreenStatus {
        &self.status
    }

    /// Последний отчёт экрана с потока рендера; `None` — кадров ещё не было.
    pub fn report(&self) -> Option<ScreenReport> {
        self.board.as_ref().and_then(|board| board.latest())
    }

    /// Счётчики канала входа: живого экрана или (после снятия) последнего.
    pub fn input_stats(&self) -> ScreenInputStats {
        self.installed
            .as_ref()
            .map_or(self.last_input_stats, |installed| installed.sender.stats())
    }

    /// Вход, отброшенный потому, что экрана не было.
    /// Писатель действий и касаний для сценариев (клон канала входа установленного экрана); `None` — экрана нет.
    /// Не `&mut`: сценарий держит только чтение сервиса, а вход экрана — ограниченная очередь без ожиданий.
    pub fn input_injector(&self) -> Option<ScreenInputInjector> {
        self.installed.as_ref().map(|installed| installed.sender.injector())
    }

    pub fn dropped_input(&self) -> DroppedInputCounters {
        self.dropped
    }

    /// Последние запросы снимка, принятые сервисом (журнал ограничен), по порядку.
    pub fn capture_journal(&self) -> Vec<ShotRequest> {
        self.capture.journal()
    }

    /// Сколько запросов снимка принято за процесс: не ограничено журналом и не зависит от режима.
    pub fn capture_requests_accepted(&self) -> u64 {
        self.capture.accepted_total()
    }

    /// Режим съёмки (настоящий / фейк / фейк-запасной с причиной) и счётчики того, что за ним стоит.
    pub fn capture_diagnostics(&self) -> CaptureDiagnostics {
        self.capture.diagnostics()
    }

    /// Итоги настоящих снимков после курсора: адреса файлов и время фаз (для сценария `capture`).
    pub fn capture_phases_after(&self, cursor: PhaseCursor) -> PhaseBatch {
        self.capture.phases_after(cursor)
    }

    /// Выборы кадра настоящих снимков (для проверки «снимок без задержки» в сценарии `capture`).
    pub fn capture_frame_choices(&self) -> Vec<crate::still_choice_log::ChoiceEntry> {
        self.capture.frame_choices()
    }

    /// Маршруты настоящих снимков: со вспышкой или без и почему (сценарий `capture`, 14d).
    pub fn capture_flash_routes(&self) -> Vec<crate::still_capture_service::FlashRouteEntry> {
        self.capture.flash_routes()
    }

    /// Итоги камеры по снимкам со вспышкой: выдержка, ISO, доля света (сценарий `capture`, 14d).
    pub fn capture_flash_reports(&self) -> Vec<camera_core::flash_status::FlashStillReport> {
        self.capture.flash_reports()
    }

    /// Курсор «сейчас» журнала итогов снимков.
    pub fn capture_phase_cursor_now(&self) -> PhaseCursor {
        self.capture.phase_cursor_now()
    }

    /// Конфиг экрана (только чтение): стенд насыщения строит списки рисования теми же настройками, что продукт.
    pub fn config(&self) -> &CameraScreenConfig {
        &self.config
    }

    /// Библиотека пресетов вида (только чтение ручки): стенд берёт активный рецепт продукта. `None` — в сборке
    /// нет хранилища пресетов.
    pub fn look_handle(&self) -> Option<&LookHandle> {
        self.look.as_ref()
    }

    /// Сколько раз экран ставился (свежий `CameraScreen` на каждую установку).
    pub fn installs(&self) -> u64 {
        self.installs
    }

    /// Счётчики восстановления после снятия экрана рендером.
    pub fn recovery(&self) -> RecoveryCounters {
        self.recovery_counters
    }
}
