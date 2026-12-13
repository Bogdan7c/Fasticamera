//! Конфиг страницы настроек: тексты и списки допустимых вариантов (решения 355–357).

use serde::{Deserialize, Serialize};
use settings_contract::{
    EncoderQuality, EncoderQualityError, MeteringPeriod, MeteringPeriodError, SummaryGridSetting,
    SummaryGridSettingError,
};
use thiserror::Error;
use video_contract::VideoDeviceLimits;

use super::text::SettingsPageText;

/// Ошибка конфига страницы настроек.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SettingsPageConfigError {
    #[error("список качества {list}: {source}")]
    Quality {
        list: &'static str,
        #[source]
        source: EncoderQualityError,
    },
    #[error("список качества {list} пуст: выбирать было бы не из чего")]
    EmptyQualityList { list: &'static str },
    #[error("список сеток сводки summary_grid_choices пуст: выбирать было бы не из чего")]
    EmptySummaryGridChoices,
    #[error("сетка сводки в summary_grid_choices: {0}")]
    SummaryGridChoice(#[source] SummaryGridSettingError),
    #[error(
        "список сеток сводки summary_grid_choices должен идти по возрастанию без повторов: {previous}, потом {next}"
    )]
    SummaryGridChoicesNotIncreasing { previous: u8, next: u8 },
    #[error("умолчание сетки сводки {default} должно быть среди вариантов summary_grid_choices")]
    SummaryGridDefaultNotChoosable { default: u8 },
    #[error("список частот замера metering_period_choices пуст: выбирать было бы не из чего")]
    EmptyMeteringPeriodChoices,
    #[error("частота замера в metering_period_choices: {0}")]
    MeteringPeriodChoice(#[source] MeteringPeriodError),
    #[error(
        "список частот замера metering_period_choices должен идти по возрастанию без повторов: {previous}, потом {next}"
    )]
    MeteringPeriodChoicesNotIncreasing { previous: u8, next: u8 },
    #[error("умолчание частоты замера {default} должно быть среди вариантов metering_period_choices")]
    MeteringPeriodDefaultNotChoosable { default: u8 },
    #[error("текст values.metering_every_n_frames должен содержать {{n}}: на его место встаёт число кадров")]
    MeteringTemplateWithoutPlaceholder,
    #[error("срок подтверждения очистки журналов должен быть больше нуля: второе касание не успеть")]
    ZeroClearJournalsConfirmWindow,
}

/// Умолчание срока подтверждения очистки журналов, мс (см. [`SettingsPageConfig::clear_journals_confirm_ms`]).
const DEFAULT_CLEAR_JOURNALS_CONFIRM_MS: u32 = 3_000;

/// Конфиг страницы настроек.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SettingsPageConfig {
    /// Тексты (английские умолчания, решение 356).
    pub text: SettingsPageText,
    /// Варианты качества HEIF в порядке показа. `[estimate]` 70…100: умолчание словаря 95, окончательный выбор по фото и
    /// весу — на приёмке 16x (решение 353). Текущее значение из файла, которого нет в списке, показывается отдельной строкой.
    pub heif_quality_choices: Vec<u8>,
    /// Варианты качества JPEG. `[estimate]` как у HEIF.
    pub jpeg_quality_choices: Vec<u8>,
    /// Показывать ли строку «HEIF quality» на главной странице. По умолчанию скрыта (16x): см. [`HeifQualityRow`].
    pub heif_quality_row: HeifQualityRow,
    /// Показывать ли группу «Recorder» (длина серии RAW). По умолчанию скрыта: см. [`RecorderRows`].
    pub recorder_rows: RecorderRows,
    /// Потолки видеокодеков и камер устройства: из них страница честно объясняет, что реально получит запись
    /// (срез битрейта потолком, откат «Соцсетей», поведение `Horizon`). Умолчание — паспорт единственного
    /// поддерживаемого телефона, тот же, что у драйвера записи приложения (`VideoDeviceLimits::oneplus_cph2447`);
    /// приложение подставляет свой, когда устройств станет больше.
    pub video_device_limits: VideoDeviceLimits,
    /// Сколько мс после первого касания «Clear Journals» ждать второго (очистка необратима, поэтому двойное
    /// касание, а не одно). `[estimate]` 3000: хватает, чтобы прочитать «Tap Again to Clear» и нажать; дольше —
    /// риск, что забытое первое касание превратится в случайную очистку. Подбирается на приёмке.
    pub clear_journals_confirm_ms: u32,
    /// Стороны сетки зон сводки шейдера, из которых выбирает страница Debug (FR21, FR34: 4, 8, 16, 32). Строго по возрастанию,
    /// каждая в 1..=32, среди них умолчание настройки (`SummaryGridSetting::DEFAULT`). Верхний предел сверху проверяет
    /// конфиг запуска против `JournalConfig::summary_grid_max_side`. Текущее значение из файла, которого нет в списке,
    /// показывается отдельной строкой (как качество).
    pub summary_grid_choices: Vec<u8>,
    /// Частоты замера автоматики («каждый N-й кадр»), из которых выбирает подстраница «Metering rate» (FR39). Строго по
    /// возрастанию, каждая в 1..=15 (границы словаря настроек), среди них умолчание (`MeteringPeriod::DEFAULT`).
    /// Текущее значение из файла, которого нет в списке, показывается отдельной строкой (как качество и сетка).
    pub metering_period_choices: Vec<u8>,
}

/// Видимость группы «Recorder» на главной странице.
///
/// Серии RAW пишет только сборка-рекордер REC (DN18): в обычных сборках рекордера нет, строка без поведения была бы
/// переключателем без дела (решение 351). Значение настройки есть во всех сборках; сборка REC ставит `Shown`
/// в конфиге экрана (`camera_screen.settings_page.recorder_rows`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecorderRows {
    /// Группы нет — страница прежняя, байт в байт.
    #[default]
    Hidden,
    /// Группа есть: строка «Series length» ведёт на подстраницу вариантов.
    Shown,
}

/// Видимость строки «HEIF quality».
///
/// Почему по умолчанию `Hidden` (приёмка 16x, слово владельца): аппаратный кодер HEIC телефона
/// (`c2.qti.heic.encoder`, режим постоянного качества) игнорирует качество — при 10, 70 и 95 файл весит одинаково,
/// хотя `HeifWriter` получает выбранное число. Переключателей без поведения у нас нет (решение 351).
/// Сама настройка, её файл и путь до кодера не тронуты: когда найдётся путь кодера, который слушает качество,
/// строку возвращает одно значение `Shown` в данных.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeifQualityRow {
    /// Строки нет: качество HEIF остаётся тем, что лежит в настройках (умолчание 95).
    Hidden,
    /// Строка есть и ведёт на подстраницу вариантов.
    Shown,
}

impl Default for SettingsPageConfig {
    fn default() -> Self {
        Self {
            text: SettingsPageText::default(),
            heif_quality_choices: vec![70, 80, 85, 90, 95, 100],
            jpeg_quality_choices: vec![70, 80, 85, 90, 95, 100],
            heif_quality_row: HeifQualityRow::Hidden,
            recorder_rows: RecorderRows::Hidden,
            video_device_limits: VideoDeviceLimits::oneplus_cph2447(),
            clear_journals_confirm_ms: DEFAULT_CLEAR_JOURNALS_CONFIRM_MS,
            summary_grid_choices: vec![4, 8, 16, 32],
            metering_period_choices: (1..=15).collect(),
        }
    }
}

impl SettingsPageConfig {
    /// Проверка: каждое качество — допустимое значение словаря, списки не пусты.
    pub fn validate(&self) -> Result<(), SettingsPageConfigError> {
        if self.clear_journals_confirm_ms == 0 {
            return Err(SettingsPageConfigError::ZeroClearJournalsConfirmWindow);
        }
        self.validate_summary_grid_choices()?;
        self.validate_metering_period_choices()?;
        self.text.values.validate_metering_template()?;
        for (list, values) in [
            ("heif_quality_choices", &self.heif_quality_choices),
            ("jpeg_quality_choices", &self.jpeg_quality_choices),
        ] {
            if values.is_empty() {
                return Err(SettingsPageConfigError::EmptyQualityList { list });
            }
            for value in values {
                EncoderQuality::try_from(*value).map_err(|source| SettingsPageConfigError::Quality { list, source })?;
            }
        }
        Ok(())
    }

    /// Список сеток: не пуст, каждая в допустимых пределах, строго по возрастанию, умолчание выбираемо.
    fn validate_summary_grid_choices(&self) -> Result<(), SettingsPageConfigError> {
        if self.summary_grid_choices.is_empty() {
            return Err(SettingsPageConfigError::EmptySummaryGridChoices);
        }
        for side in &self.summary_grid_choices {
            SummaryGridSetting::try_from(*side).map_err(SettingsPageConfigError::SummaryGridChoice)?;
        }
        for pair in self.summary_grid_choices.windows(2) {
            if pair[0] >= pair[1] {
                return Err(SettingsPageConfigError::SummaryGridChoicesNotIncreasing {
                    previous: pair[0],
                    next: pair[1],
                });
            }
        }
        let default = SummaryGridSetting::DEFAULT;
        if !self.summary_grid_choices.contains(&default.side()) {
            return Err(SettingsPageConfigError::SummaryGridDefaultNotChoosable {
                default: default.side(),
            });
        }
        Ok(())
    }

    /// Список частот замера: не пуст, каждая в допустимых пределах, строго по возрастанию, умолчание выбираемо.
    fn validate_metering_period_choices(&self) -> Result<(), SettingsPageConfigError> {
        if self.metering_period_choices.is_empty() {
            return Err(SettingsPageConfigError::EmptyMeteringPeriodChoices);
        }
        for value in &self.metering_period_choices {
            MeteringPeriod::try_from(*value).map_err(SettingsPageConfigError::MeteringPeriodChoice)?;
        }
        for pair in self.metering_period_choices.windows(2) {
            if pair[0] >= pair[1] {
                return Err(SettingsPageConfigError::MeteringPeriodChoicesNotIncreasing {
                    previous: pair[0],
                    next: pair[1],
                });
            }
        }
        let default = MeteringPeriod::DEFAULT;
        if !self.metering_period_choices.contains(&default.every_n_frames()) {
            return Err(SettingsPageConfigError::MeteringPeriodDefaultNotChoosable {
                default: default.every_n_frames(),
            });
        }
        Ok(())
    }

    /// Проверенные варианты частоты замера (`validate` уже отверг недопустимые).
    pub(crate) fn metering_periods(&self) -> Vec<MeteringPeriod> {
        self.metering_period_choices
            .iter()
            .filter_map(|value| MeteringPeriod::try_from(*value).ok())
            .collect()
    }

    /// Проверенные варианты сетки сводки (`validate` уже отверг недопустимые).
    pub(crate) fn summary_grids(&self) -> Vec<SummaryGridSetting> {
        self.summary_grid_choices
            .iter()
            .filter_map(|side| SummaryGridSetting::try_from(*side).ok())
            .collect()
    }

    /// Проверенные варианты качества HEIF.
    pub(crate) fn heif_qualities(&self) -> Vec<EncoderQuality> {
        Self::qualities_of(&self.heif_quality_choices)
    }

    /// Проверенные варианты качества JPEG.
    pub(crate) fn jpeg_qualities(&self) -> Vec<EncoderQuality> {
        Self::qualities_of(&self.jpeg_quality_choices)
    }

    /// Значения вне допустимых отбрасываются: `validate` уже отверг такой конфиг при сборке экрана.
    fn qualities_of(values: &[u8]) -> Vec<EncoderQuality> {
        values
            .iter()
            .filter_map(|value| EncoderQuality::try_from(*value).ok())
            .collect()
    }
}
