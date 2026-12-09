//! Поведение режима как ДАННЫЕ (решения 94, 185): затвор, клавиша громкости, раскладка, место видоискателя и
//! наличие раздела калибровки задаёт запись режима в реестре, а не `if mode == …` в коде затвора или раскладки.
//!
//! Новый режим — новая запись [`ModeBehaviour`] в `ModeRegistry`; код затвора, меню и раскладки при этом не
//! правится: он спрашивает поведение у текущего режима (`ScreenState::mode_behaviour`).

/// Есть ли у режима затвор (кнопка на экране и сам снимок).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutterPresence {
    /// Затвор есть: кнопка рисуется и снимает.
    Present,
    /// Затвора нет (раздел калибровки, решение 185: «из раздела не снимают»): нажатие отвергается.
    Absent,
}

/// Есть ли у режима управление камерой: фокус по тапу, AE/AF LOCK, компенсация экспозиции, зум и значки над кадром.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraControls {
    /// Управление есть (PHOTO).
    Present,
    /// Управления нет (раздел калибровки): такие действия редьюсер отвергает сам, а не полагается на то, что
    /// виджетов для них на экране нет.
    Absent,
}

/// Что режим делает со слежением за белым («Auto», white-balance 04) — данные, а не `if mode == …` (решение 289).
///
/// Это ЖЕЛАНИЕ экрана, не команда: приложение каждый кадр сверяет его с тем, что уже принято движком, и шлёт
/// разницу, пока она не принята (уровень, а не одноразовое событие: потерянный «Running» не должен оставить белое
/// замороженным навсегда).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteTrackingHold {
    /// Слежение работает как обычно (если «Auto» включён).
    Running,
    /// Слежение на паузе, пока открыт раздел калибровки: белое стоит, а режим «Auto» остаётся включённым и
    /// запомненным, после выхода слежение продолжается с того же белого (решения 289, 294).
    PausedForCalibration,
}

/// Что режим делает со слежением автоэкспозиции (08d) — данные, а не проверка имени режима.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExposureTrackingHold {
    /// Автоэкспозиция отслеживает сцену как обычно.
    Running,
    /// Слежение на паузе, пока открыт CALIBRATE: экспозиция и ISO остаются с которыми вошли (08d).
    PausedForCalibration,
}

/// Какие органы белого есть у режима.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteControls {
    /// Все: «Auto», «Phone», долгое нажатие на кнопку у затвора, шкалы и свет (PHOTO).
    Full,
    /// Только ручное белое и «Phone»: «Auto» и долгое нажатие не живут (раздел калибровки, решение 294).
    ManualOnly,
}

/// Что делает затвор в режиме.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutterRole {
    /// Фотосъёмка (и удержание для QuickTake в режиме `PHOTO`).
    Photo,
    /// Видеосъёмка (тап запускает и останавливает запись).
    Video,
}

/// Что делает аппаратная клавиша громкости в режиме.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeKeyRole {
    /// Снимает (решение 94: и при открытом меню Controls).
    Shoots,
    /// Запускает и останавливает видеозапись (и при открытом меню Controls).
    RecordsVideo,
    /// Игнорируется: в разделе калибровки клавиша громкости не снимает (исключение из решения 94).
    Ignored,
}

/// Как раскладка режима относится к повороту телефона.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutPolicy {
    /// Раскладка всегда портретная, при повороте крутятся только значки (решение 165).
    PortraitFixed,
    /// Раскладка перестраивается под положение телефона (раздел калибровки, решение 185: «обе ориентации»).
    FollowsOrientation,
}

/// Где режим держит видоискатель.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewfinderPlacement {
    /// Кадр выбранного соотношения сторон на привычном месте (PHOTO).
    FramedByAspect,
    /// Фиксированное кадрирование 16:9 на эталонной высоте (VIDEO).
    FixedSixteenByNine,
    /// Один видоискатель на весь экран, режим «cover» (решение 203): стекло ручек и прибора лежит поверх.
    FullScreenCover,
}

/// Есть ли у режима раздел калибровки: ручки вида, приборы, меню пресетов, кнопка «чистяк».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalibrationSurface {
    /// Раздела нет: меню «шесть точек» открывает меню Controls, приборы скрыты.
    Absent,
    /// Раздел есть: меню «шесть точек» открывает меню калибровки, прибор показан, «чистяк» работает.
    Present,
}

/// Поведение режима. Все поля — данные: проверяются тестами реестра, а не логикой обработчиков.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeBehaviour {
    /// Есть ли затвор.
    pub shutter: ShutterPresence,
    /// Роль затвора: фото или видео.
    pub shutter_role: ShutterRole,
    /// Роль клавиши громкости.
    pub volume_key: VolumeKeyRole,
    /// Как раскладка следует за поворотом.
    pub layout: LayoutPolicy,
    /// Где видоискатель.
    pub viewfinder: ViewfinderPlacement,
    /// Есть ли раздел калибровки.
    pub calibration: CalibrationSurface,
    /// Есть ли управление камерой (фокус, экспозиция, зум, значки над кадром).
    pub camera_controls: CameraControls,
    /// Что режим хочет от слежения за белым.
    pub white_tracking: WhiteTrackingHold,
    /// Что режим хочет от слежения автоэкспозиции.
    pub exposure_tracking: ExposureTrackingHold,
    /// Какие органы белого есть в режиме.
    pub white_controls: WhiteControls,
}

impl ModeBehaviour {
    /// PHOTO: затвор есть (фото + QuickTake), громкость снимает, раскладка портретная, кадр по соотношению сторон.
    pub const PHOTO: ModeBehaviour = ModeBehaviour {
        shutter: ShutterPresence::Present,
        shutter_role: ShutterRole::Photo,
        volume_key: VolumeKeyRole::Shoots,
        layout: LayoutPolicy::PortraitFixed,
        viewfinder: ViewfinderPlacement::FramedByAspect,
        calibration: CalibrationSurface::Absent,
        camera_controls: CameraControls::Present,
        white_tracking: WhiteTrackingHold::Running,
        exposure_tracking: ExposureTrackingHold::Running,
        white_controls: WhiteControls::Full,
    };

    /// VIDEO: затвор пишет видео, громкость переключает запись, видоискатель 16:9, ручное белое и выдержка активны.
    pub const VIDEO: ModeBehaviour = ModeBehaviour {
        shutter: ShutterPresence::Present,
        shutter_role: ShutterRole::Video,
        volume_key: VolumeKeyRole::RecordsVideo,
        layout: LayoutPolicy::PortraitFixed,
        viewfinder: ViewfinderPlacement::FixedSixteenByNine,
        calibration: CalibrationSurface::Absent,
        camera_controls: CameraControls::Present,
        white_tracking: WhiteTrackingHold::Running,
        exposure_tracking: ExposureTrackingHold::Running,
        white_controls: WhiteControls::Full,
    };

    /// CALIBRATE (решения 185, 203): затвора нет, громкость не снимает, обе ориентации, видоискатель на весь экран.
    pub const CALIBRATE: ModeBehaviour = ModeBehaviour {
        shutter: ShutterPresence::Absent,
        shutter_role: ShutterRole::Photo,
        volume_key: VolumeKeyRole::Ignored,
        layout: LayoutPolicy::FollowsOrientation,
        viewfinder: ViewfinderPlacement::FullScreenCover,
        calibration: CalibrationSurface::Present,
        camera_controls: CameraControls::Absent,
        white_tracking: WhiteTrackingHold::PausedForCalibration,
        exposure_tracking: ExposureTrackingHold::PausedForCalibration,
        white_controls: WhiteControls::ManualOnly,
    };

    /// Есть ли у режима раздел калибровки.
    pub const fn has_calibration_surface(self) -> bool {
        matches!(self.calibration, CalibrationSurface::Present)
    }

    /// Есть ли у режима управление камерой.
    pub const fn has_camera_controls(self) -> bool {
        matches!(self.camera_controls, CameraControls::Present)
    }

    /// Есть ли у режима затвор.
    pub const fn has_shutter(self) -> bool {
        matches!(self.shutter, ShutterPresence::Present)
    }
}

/// Доступность режима калибровки в реестре (флаг конфига, решение 185).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalibrationAvailability {
    /// Режим CALIBRATE стоит в карусели рядом с PHOTO.
    Enabled,
    /// Режима нет: приложение выглядит как до 14b.
    Disabled,
}
