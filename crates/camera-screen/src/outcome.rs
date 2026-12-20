//! Явный итог каждого действия: применено, ничего не изменилось (и почему) или отказано (и почему).
//!
//! Правило проекта: ошибки и отказы не глотаются молча. Отказ ничего не меняет в состоянии, кроме
//! счётчика [`RejectionCounters`]; эффекты отказанного действия отбрасываются.

/// Итог действия.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionOutcome {
    /// Действие изменило состояние и/или выдало эффекты.
    Applied,
    /// Действие допустимо, но менять нечего.
    NoChange(NoChangeReason),
    /// Действие недопустимо в текущем состоянии. Считается в [`RejectionCounters`].
    Rejected(Rejection),
}

/// Почему ничего не изменилось (это не ошибка).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoChangeReason {
    /// Тап мимо кадра (чёрная полоса): фокус не ставится.
    TapOutsideFrame,
    /// Значение уже такое.
    ValueUnchanged,
    /// Отпускание или автоповтор клавиши: в v1 удержание ничего не значит (место под QuickTake).
    KeyHoldNotSupported,
    /// Долгий тап при открытой панели не блокирует фокус.
    PanelOpen,
    /// Значок над кадром сейчас не показан (например, таймер выключен).
    IconNotShown,
    /// Закрывающий жест при уже закрытых панелях: закрывать нечего.
    NothingToClose,
    /// Фактов о камере нет, показывать нечего (например, точка камеры вне видимого кадра).
    NothingToShow,
    /// Клавиша громкости в режиме, где она не снимает (раздел калибровки, решение 185).
    VolumeKeyIgnoredInMode,
    /// Орган управления уже как в пресете: «↻» тусклая, сбрасывать нечего (решение 196).
    ControlMatchesPreset,
    /// Правок поверх пресета нет: отбрасывать или перезаписывать нечего.
    NoEditsOnTop,
    /// Ответ ввода текста или номер запроса не относится к ожидаемого запросу (устарел, вытеснен, дубль).
    StaleTextResult,
    /// Тап или долгий тап пришёлся внутрь карточки `Dual-Cam` PiP: фокус по фону не ставим.
    TapInsidePip,
    /// Жест PiP пришёл, когда режим `Dual-Cam` выключен.
    PipNotActive,
    /// Попытка изменить видеосостояние, которое уже активно (например, пауза на паузе).
    AlreadyInVideoState,
    /// Прежний запрос к платформе (системный SAF-пикер, цифровая клавиатура) ещё в пути: повторный тап не
    /// открывает второй диалог. Отличается от `ValueUnchanged`: значение тут ни при чём, ждём ответ платформы.
    RequestAlreadyInFlight,
    /// Факт о раздаче сцен пришёл при выключенном тумблере: он относится к прошлому включению и отброшен.
    StaleSceneSharingFact,
}

/// Причина отказа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// Затвор нажат при открытом меню Controls (решение 94: под шторкой).
    ShutterHiddenByMenu,
    /// Затвор нажат во время съёмки/записи.
    ShutterBusy,
    /// Камера не работает (стартует или недоступна).
    CameraNotLive,
    /// Нет геометрии потока: точку экрана не перевести в сенсор.
    StreamGeometryUnknown,
    /// Не удалось разрешить кадрирование или перевод координат.
    ViewfinderMappingFailed,
    /// Компенсация экспозиции у камеры не поддержана.
    ExposureUnsupported,
    /// Вариант не поддержан (например, автовспышка).
    UnsupportedOption,
    /// Инструмента нет в меню Controls режима.
    ToolNotInMenu,
    /// Инструмента нет среди значков над кадром.
    ToolNotInStrip,
    /// Режим не реализован.
    UnknownMode,
    /// Вариант не относится к открытому подменю или подменю не открыто.
    OptionNotInSubmenu,
    /// Итог или «кадр захвачен» пришёл не для ожидаемого снимка (устарел, дубль или чужой).
    StaleCaptureResult,
    /// Нажатие сверх ёмкости набора сохраняемых снимков (решение 140): «подожди», уже снятое не теряется.
    SavingQueueFull,
    /// Размер surface не даёт раскладки.
    InvalidSurface,
    /// Значок над кадром нажат при открытом меню Controls.
    PanelBlocksAction,
    /// Зум недоступен: каталога камер нет или в нём нет шкалы для этого направления (например, фронталки).
    ZoomUnavailable,
    /// Упора с таким номером в ленте зума нет.
    ZoomStopMissing,
    /// Масштаб щипка или запрошенный коэффициент не число / не больше нуля.
    InvalidZoomInput,
    /// Затвор нажат в режиме без затвора (раздел калибровки, решение 185).
    ShutterAbsentInMode,
    /// Действие раздела калибровки вне этого режима (ручки, приборы, «чистяк», пресеты в меню калибровки).
    NotInCalibrationMode,
    /// Фактов о виде нет: библиотеки пресетов нет, ручки отключены.
    LookFactsMissing,
    /// Полосы оттенка с таким идентификатором в фактах о виде нет.
    UnknownBand,
    /// Пресета с таким идентификатором в списке пресетов нет (или это не свой пресет там, где нужен свой).
    UnknownPreset,
    /// Активный пресет встроенный: его нельзя перезаписать.
    BuiltinPresetReadOnly,
    /// Действие управления камерой (фокус, экспозиция, зум, значки) в режиме без такого управления
    /// (`ModeBehaviour::camera_controls`).
    NotAvailableInMode,
    /// Кнопки света с таким номером в конфиге нет (или её число не принимается как белое).
    UnknownWhiteLight,
    /// Страница настроек открыта: затвор, клавиши громкости, видоискатель, зум и шторка не работают (решение 350).
    SettingsPageOpen,
    /// Действие страницы настроек пришло, когда она закрыта.
    SettingsPageClosed,
    /// Такой страницы настроек нет (подстраница пункта-переключателя).
    UnknownSettingsPage,
    /// Переключение задних объективов заблокировано настройкой `Lock Camera` во время видеозаписи.
    RearLensLocked,
    /// Память для видеозаписи недоступна (OTG отключён или нет места до твёрдого порога).
    StorageUnavailable,
    /// Действие недопустимо во время активной видеозаписи (например, смена режима).
    RecordingInProgress,
    /// Действие требует активной видеозаписи (пауза, фото во время видео, стоп).
    NotRecording,
    /// Координатор видеозаписи ещё финализирует прошлую запись или ждёт результата порта.
    VideoStillBusy,
    /// Режим стабилизации недоступен на выбранном формате записи (`Horizon` в `4K` на `50/60 к/с`, решение
    /// 10.12.2026): пункт неактивен, тап по нему (в обход экрана) получает отказ.
    StabilizationUnavailableForFormat,
    /// Действие недоступно, пока идёт RAW-сцена: фото во время записи (снимок нагрузил бы процессор и накопитель и
    /// мог бы оборвать сцену, FR90) и пауза (на паузе обработка идёт на кадрах, которых нет в сцене, FR92).
    NotAvailableDuringRawScene,
    /// Камера на паузе ради раздачи сцен (тумблер «Pause Preview», FR106): снимать и записывать нечем. Отказ снимается
    /// выключением раздачи, выключением тумблера или тем, что камера занята (занятую камеру пауза не трогает).
    PreviewPausedForSharing,
}

impl Rejection {
    /// Число причин (размер таблицы счётчиков). Сверяется с [`Rejection::ALL`] на этапе компиляции.
    const COUNT: usize = 37;

    /// Номер ячейки счётчика. `match` без `_`: новый вариант `Rejection` не скомпилируется, пока ему
    /// не дали номер, — забытая ячейка невозможна. Согласованность номеров с `ALL` проверяет тест.
    const fn slot(self) -> usize {
        match self {
            Rejection::ShutterHiddenByMenu => 0,
            Rejection::ShutterBusy => 1,
            Rejection::CameraNotLive => 2,
            Rejection::StreamGeometryUnknown => 3,
            Rejection::ViewfinderMappingFailed => 4,
            Rejection::ExposureUnsupported => 5,
            Rejection::UnsupportedOption => 6,
            Rejection::ToolNotInMenu => 7,
            Rejection::ToolNotInStrip => 8,
            Rejection::UnknownMode => 9,
            Rejection::OptionNotInSubmenu => 10,
            Rejection::StaleCaptureResult => 11,
            Rejection::InvalidSurface => 12,
            Rejection::PanelBlocksAction => 13,
            Rejection::ZoomUnavailable => 14,
            Rejection::ZoomStopMissing => 15,
            Rejection::InvalidZoomInput => 16,
            Rejection::SavingQueueFull => 17,
            Rejection::ShutterAbsentInMode => 18,
            Rejection::NotInCalibrationMode => 19,
            Rejection::LookFactsMissing => 20,
            Rejection::UnknownBand => 21,
            Rejection::UnknownPreset => 22,
            Rejection::BuiltinPresetReadOnly => 23,
            Rejection::NotAvailableInMode => 24,
            Rejection::UnknownWhiteLight => 25,
            Rejection::SettingsPageOpen => 26,
            Rejection::SettingsPageClosed => 27,
            Rejection::UnknownSettingsPage => 28,
            Rejection::RearLensLocked => 29,
            Rejection::StorageUnavailable => 30,
            Rejection::RecordingInProgress => 31,
            Rejection::NotRecording => 32,
            Rejection::VideoStillBusy => 33,
            Rejection::StabilizationUnavailableForFormat => 34,
            Rejection::NotAvailableDuringRawScene => 35,
            Rejection::PreviewPausedForSharing => 36,
        }
    }

    /// Все причины (для счётчиков и тестов полноты).
    pub const ALL: [Rejection; Rejection::COUNT] = [
        Rejection::ShutterHiddenByMenu,
        Rejection::ShutterBusy,
        Rejection::CameraNotLive,
        Rejection::StreamGeometryUnknown,
        Rejection::ViewfinderMappingFailed,
        Rejection::ExposureUnsupported,
        Rejection::UnsupportedOption,
        Rejection::ToolNotInMenu,
        Rejection::ToolNotInStrip,
        Rejection::UnknownMode,
        Rejection::OptionNotInSubmenu,
        Rejection::StaleCaptureResult,
        Rejection::InvalidSurface,
        Rejection::PanelBlocksAction,
        Rejection::ZoomUnavailable,
        Rejection::ZoomStopMissing,
        Rejection::InvalidZoomInput,
        Rejection::SavingQueueFull,
        Rejection::ShutterAbsentInMode,
        Rejection::NotInCalibrationMode,
        Rejection::LookFactsMissing,
        Rejection::UnknownBand,
        Rejection::UnknownPreset,
        Rejection::BuiltinPresetReadOnly,
        Rejection::NotAvailableInMode,
        Rejection::UnknownWhiteLight,
        Rejection::SettingsPageOpen,
        Rejection::SettingsPageClosed,
        Rejection::UnknownSettingsPage,
        Rejection::RearLensLocked,
        Rejection::StorageUnavailable,
        Rejection::RecordingInProgress,
        Rejection::NotRecording,
        Rejection::VideoStillBusy,
        Rejection::StabilizationUnavailableForFormat,
        Rejection::NotAvailableDuringRawScene,
        Rejection::PreviewPausedForSharing,
    ];
}

// Номера ячеек обязаны укладываться в таблицу: проверяется при сборке (полноту `ALL` — тест).
const _: () = {
    let mut index = 0;
    while index < Rejection::ALL.len() {
        assert!(Rejection::ALL[index].slot() < Rejection::COUNT);
        index += 1;
    }
};

/// Счётчики отказов по причинам: отказ не должен пропадать бесследно.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RejectionCounters {
    counts: [u32; Rejection::COUNT],
}

impl Default for RejectionCounters {
    fn default() -> Self {
        Self {
            counts: [0; Rejection::COUNT],
        }
    }
}

impl RejectionCounters {
    /// Сколько раз отказали по причине.
    pub fn get(&self, reason: Rejection) -> u32 {
        self.counts[reason.slot()]
    }

    /// Сумма по всем причинам.
    pub fn total(&self) -> u32 {
        self.counts.iter().fold(0u32, |sum, count| sum.saturating_add(*count))
    }

    pub(crate) fn record(&mut self, reason: Rejection) {
        let slot = &mut self.counts[reason.slot()];
        *slot = slot.saturating_add(1);
    }
}

#[cfg(test)]
#[path = "outcome_tests.rs"]
mod outcome_tests;
