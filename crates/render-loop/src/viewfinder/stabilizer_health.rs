//! «Здоровье» живой видеостабилизации: запустились ли датчики и сколько кадров стабилизатор
//! обработал в урезанном или приближённом виде.
//!
//! Раньше все эти ситуации были молчаливыми: ошибка старта гироскопа или гравитации проглатывалась,
//! кадр без парных метаданных получал выдержку «8 мс» и нулевое чтение матрицы, а «упёрся в предел»
//! нигде не считался. Из-за этого плохая стабилизация выглядела как «просто так получилось».
//! Здесь — единый владелец этих счётчиков; наружу (в [`super::video_probe::VideoProbeSinkDiagnostics`])
//! они выходят снимком, а читаются через именованные методы, а не через поля.

/// Почему датчик движения, который стабилизации был нужен, не запустился.
///
/// `Copy`: снимок диагностики копируется целиком, полный текст ошибки платформы уходит в журнал
/// (`tracing`), а не в снимок.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorUnavailableReason {
    /// Источника датчиков у видеопути нет вообще (приложение его не передало).
    NoMotionSource,
    /// На телефоне нет такого датчика.
    SensorAbsent,
    /// Датчик уже запущен этим источником.
    AlreadyRunning,
    /// Платформа вернула сбой при запуске.
    PlatformFailure,
}

/// Состояние запуска одного датчика движения для стабилизатора.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SensorStartState {
    /// Датчик стабилизации не нужен (режим `Off`, горизонт отключён) или ещё не запрашивался.
    #[default]
    NotRequested,
    /// Датчик запущен самим стабилизатором.
    Started,
    /// Используется живое кольцо, открытое шумодавом (собственная подписка не нужна).
    SharedWithDenoise,
    /// Датчик был нужен, но не запустился: стабилизация работает без него.
    Unavailable(SensorUnavailableReason),
}

impl SensorStartState {
    /// Датчик был нужен, но не запустился.
    pub const fn is_unavailable(self) -> bool {
        matches!(self, Self::Unavailable(_))
    }

    /// Показания датчика реально идут в стабилизатор.
    pub const fn is_delivering(self) -> bool {
        matches!(self, Self::Started | Self::SharedWithDenoise)
    }
}

/// Счётчики и состояния датчиков стабилизатора (Copy-снимок для диагностики видеопути).
///
/// Владелец — стабилизатор в `render-loop`; наружу выходят только именованные чтения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StabilizerHealthDiagnostics {
    gyro_start: SensorStartState,
    gravity_start: SensorStartState,
    gyro_start_failures: u64,
    frames_without_vertical_reference: u64,
    frames_at_horizon_limit: u64,
    frames_at_bounds_limit: u64,
    frames_with_fallback_metadata: u64,
    frames_with_assumed_geometry: u64,
}

impl StabilizerHealthDiagnostics {
    /// Состояние запуска гироскопа.
    pub const fn gyro_start(&self) -> SensorStartState {
        self.gyro_start
    }

    /// Состояние запуска датчика гравитации (вертикаль для удержания горизонта).
    pub const fn gravity_start(&self) -> SensorStartState {
        self.gravity_start
    }

    /// Гироскоп был нужен, но не запустился (стабилизация без него невозможна).
    pub const fn gyro_not_started(&self) -> bool {
        self.gyro_start.is_unavailable()
    }

    /// Гравитация была нужна (режим с горизонтом), но не запустилась.
    pub const fn gravity_not_started(&self) -> bool {
        self.gravity_start.is_unavailable()
    }

    /// Сколько раз запуск гироскопа не удался (повторные попытки учитываются каждая).
    pub const fn gyro_start_failures(&self) -> u64 {
        self.gyro_start_failures
    }

    /// Кадры режима с горизонтом, у которых в момент обработки не было ни одного показания гравитации.
    pub const fn frames_without_vertical_reference(&self) -> u64 {
        self.frames_without_vertical_reference
    }

    /// Кадры, у которых выравнивание горизонта упёрлось в предел угла (`FrameHorizonReport::is_leveling_at_limit`).
    /// Отдельный признак от [`Self::frames_at_bounds_limit`]: один кадр может нести оба.
    pub const fn frames_at_horizon_limit(&self) -> u64 {
        self.frames_at_horizon_limit
    }

    /// Кадры, у которых сетка варпа зажата границей кадра (`WarpGrid::is_boundary_clamped`: пока смещение границы не
    /// вернулось, а не только на кадре касания). Предел горизонта считается отдельно: [`Self::frames_at_horizon_limit`].
    pub const fn frames_at_bounds_limit(&self) -> u64 {
        self.frames_at_bounds_limit
    }

    /// Кадры без парных метаданных захвата (или без выдержки/перекоса в них): время кадра достроено.
    pub const fn frames_with_fallback_metadata(&self) -> u64 {
        self.frames_with_fallback_metadata
    }

    /// Кадры, геометрия камеры которых придумана: профиля устройства нет, он не знает камеру или не дал геометрию.
    /// Фокус при этом взят долей ширины кадра, а сдвиг часов гироскопа равен нулю, поэтому поправка может быть неточной.
    pub const fn frames_with_assumed_geometry(&self) -> u64 {
        self.frames_with_assumed_geometry
    }

    /// Итог запуска гироскопа (собственная подписка, общее кольцо или отказ).
    pub(crate) fn note_gyro_start(&mut self, state: SensorStartState) {
        if state.is_unavailable() {
            self.gyro_start_failures = self.gyro_start_failures.saturating_add(1);
        }
        self.gyro_start = state;
    }

    /// Итог запуска гравитации.
    pub(crate) fn note_gravity_start(&mut self, state: SensorStartState) {
        self.gravity_start = state;
    }

    /// Кадр режима с горизонтом обработан без показаний гравитации.
    pub(crate) fn note_frame_without_vertical_reference(&mut self) {
        self.frames_without_vertical_reference = self.frames_without_vertical_reference.saturating_add(1);
    }

    /// Сетка варпа кадра зажата границей.
    pub(crate) fn note_frame_at_bounds_limit(&mut self) {
        self.frames_at_bounds_limit = self.frames_at_bounds_limit.saturating_add(1);
    }

    /// Время кадра достроено из памяти потока или из «неизвестно».
    pub(crate) fn note_frame_with_fallback_metadata(&mut self) {
        self.frames_with_fallback_metadata = self.frames_with_fallback_metadata.saturating_add(1);
    }

    /// Геометрия камеры кадра придумана (не взята из профиля устройства).
    pub(crate) fn note_frame_with_assumed_geometry(&mut self) {
        self.frames_with_assumed_geometry = self.frames_with_assumed_geometry.saturating_add(1);
    }

    /// Кадр, у которого выравнивание горизонта упёрлось в предел угла (`FrameHorizonReport::is_leveling_at_limit`).
    pub(crate) fn note_frame_at_horizon_limit(&mut self) {
        self.frames_at_horizon_limit = self.frames_at_horizon_limit.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_gyro_start_is_visible_and_counted_while_not_requested_is_not_a_failure() {
        let mut health = StabilizerHealthDiagnostics::default();
        assert!(!health.gyro_not_started(), "по умолчанию отказа нет");
        health.note_gyro_start(SensorStartState::Unavailable(SensorUnavailableReason::SensorAbsent));
        health.note_gyro_start(SensorStartState::Unavailable(SensorUnavailableReason::SensorAbsent));
        assert!(health.gyro_not_started());
        assert_eq!(health.gyro_start_failures(), 2);
        health.note_gyro_start(SensorStartState::Started);
        assert!(!health.gyro_not_started());
        assert!(health.gyro_start().is_delivering());
        assert_eq!(health.gyro_start_failures(), 2, "счётчик отказов не обнуляется успехом");
        assert!(!health.gravity_not_started(), "гравитацию никто не запрашивал");
    }

    #[test]
    fn frame_counters_are_independent() {
        let mut health = StabilizerHealthDiagnostics::default();
        health.note_frame_without_vertical_reference();
        health.note_frame_at_bounds_limit();
        health.note_frame_at_bounds_limit();
        health.note_frame_with_fallback_metadata();
        health.note_frame_at_horizon_limit();
        assert_eq!(health.frames_without_vertical_reference(), 1);
        assert_eq!(health.frames_at_bounds_limit(), 2);
        assert_eq!(health.frames_with_fallback_metadata(), 1);
        assert_eq!(health.frames_at_horizon_limit(), 1);
    }
}
