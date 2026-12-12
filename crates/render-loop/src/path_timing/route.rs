//! Маршрут кадра файла на каждом шаге видео: прямая запись ISP в картинку кодера или прежний путь через собственную
//! картинку цепочки (с отдельным проходом переноса).
//!
//! Словарь маршрутов общий для решающего ([`crate::vulkan_backend`]: владелец видеопути выбирает маршрут шага) и
//! для измерителя: счётчики по маршрутам и причинам попадают в статус, поэтому на телефоне видно, что в обычной
//! записи с задней камерой каждый кадр файла идёт прямой записью, а любой другой исход назван своей причиной.

/// Маршрут одного шага видео.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepRoute {
    /// Хвост ISP пишет готовый кадр прямо в картинку swapchain кодера.
    Direct,
    /// Прежний путь: собственная картинка цепочки, а в кодер кадр попадает проходом переноса (если вообще попадает).
    ThroughChainImage(ThroughChainReason),
}

impl StepRoute {
    /// Метка маршрута для журнала «чёрного ящика» (`video_step.route`, `snake_case`):
    /// * `direct` — хвост ISP пишет кадр прямо в картинку кодера;
    /// * `through_chain_<причина>` — прежний путь через картинку цепочки, причина — [`ThroughChainReason::label`]
    ///   (`no_file_frame`, `disabled_by_switch`, `direct_write_unavailable`, `no_reserved_image`,
    ///   `front_camera_is_base_layer`, `chain_needs_scale`, `relative_quarter_turn`).
    ///
    /// Значения перечислены литералами, а не склеены: метка журнала — `&'static str` без выделения памяти.
    pub const fn journal_label(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::ThroughChainImage(reason) => match reason {
                ThroughChainReason::NoFileFrame => "through_chain_no_file_frame",
                ThroughChainReason::DisabledBySwitch => "through_chain_disabled_by_switch",
                ThroughChainReason::DirectWriteUnavailable => "through_chain_direct_write_unavailable",
                ThroughChainReason::NoReservedImage => "through_chain_no_reserved_image",
                ThroughChainReason::FrontCameraIsBaseLayer => "through_chain_front_camera_is_base_layer",
                ThroughChainReason::ChainNeedsScale => "through_chain_chain_needs_scale",
                ThroughChainReason::RelativeQuarterTurn => "through_chain_relative_quarter_turn",
            },
        }
    }
}

/// Почему шаг пошёл прежним путём. Каждая причина — отдельная цифра в статусе: слитый счётчик «не прямо» прятал бы,
/// какое именно условие не выполнено.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThroughChainReason {
    /// Кадр в файл не идёт: кодер не подключён, на паузе, в сбое, правила кормления его пропустили или экран его
    /// прячет (в файл идёт заполнитель).
    NoFileFrame,
    /// Прямая запись выключена переключателем замеров (`video_path_ab.encoder_write`).
    DisabledBySwitch,
    /// Прямой записи нет у цели или у цепочки: поверхность без `STORAGE`, формат без `STORAGE_IMAGE`, нет
    /// `shaderStorageImageWriteWithoutFormat` или приёмник не настоящая поверхность (подробности — в журнале и фактах
    /// поверхности).
    DirectWriteUnavailable,
    /// У шага нет картинки кодера: заранее не получена, а свободной сейчас нет (все заняты кодером).
    NoReservedImage,
    /// `Dual-Cam` со свапом слоёв: фоном файла стоит фронталка (кадр второй цепочки `SecondaryIspChain`), а не кадр,
    /// который пишет основной ISP. Фон приходится растягивать на весь кадр файла (настоящий масштаб), прямой записью
    /// основного ISP это не выразить.
    FrontCameraIsBaseLayer,
    /// Выход цепочки отличается от кадра файла настоящим МАСШТАБОМ (не центральной вырезкой и не поворотом на 180°):
    /// другая ширина или вырезка не на целый пиксель. Прямой записью это не выразить без второго расчёта кадра.
    ChainNeedsScale,
    /// Камера повёрнута относительно начала файла на четверть оборота (90°/270°): прямая запись умеет только 180°
    /// (тыл `90°` ↔ фронталка `270°`); четверть оборота у реальных пар камер не встречается.
    RelativeQuarterTurn,
}

impl ThroughChainReason {
    /// Все причины в порядке отчёта (индексы счётчиков).
    pub const ALL: [Self; 7] = [
        Self::NoFileFrame,
        Self::DisabledBySwitch,
        Self::DirectWriteUnavailable,
        Self::NoReservedImage,
        Self::FrontCameraIsBaseLayer,
        Self::ChainNeedsScale,
        Self::RelativeQuarterTurn,
    ];

    /// Число причин (размер массива счётчиков).
    pub const COUNT: usize = Self::ALL.len();

    /// Номер причины в массиве счётчиков.
    pub const fn index(self) -> usize {
        match self {
            Self::NoFileFrame => 0,
            Self::DisabledBySwitch => 1,
            Self::DirectWriteUnavailable => 2,
            Self::NoReservedImage => 3,
            Self::FrontCameraIsBaseLayer => 4,
            Self::ChainNeedsScale => 5,
            Self::RelativeQuarterTurn => 6,
        }
    }

    /// Стабильное имя причины для отчёта и журнала.
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoFileFrame => "no_file_frame",
            Self::DisabledBySwitch => "disabled_by_switch",
            Self::DirectWriteUnavailable => "direct_write_unavailable",
            Self::NoReservedImage => "no_reserved_image",
            Self::FrontCameraIsBaseLayer => "front_camera_is_base_layer",
            Self::ChainNeedsScale => "chain_needs_scale",
            Self::RelativeQuarterTurn => "relative_quarter_turn",
        }
    }
}

/// Счётчики маршрутов принятых сабмитов за окно замера: прямые шаги и шаги прежним путём по причинам.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncoderRouteCounters {
    /// Шагов, где готовый кадр записан прямо в картинку кодера.
    pub direct: u64,
    /// Шагов прежним путём, по причинам (индексы — [`ThroughChainReason::index`]).
    pub through_chain: [u64; ThroughChainReason::COUNT],
}

impl EncoderRouteCounters {
    /// Шагов прежним путём по причине `reason`.
    pub fn through_chain_for(&self, reason: ThroughChainReason) -> u64 {
        self.through_chain[reason.index()]
    }

    /// Шагов прежним путём по всем причинам.
    pub fn through_chain_total(&self) -> u64 {
        self.through_chain.iter().sum()
    }

    /// Шагов, чей кадр шёл в файл (прямо или с переносом): без `NoFileFrame`. Знаменатель доли «прямых шагов».
    pub fn file_frame_steps(&self) -> u64 {
        self.direct + self.through_chain_total() - self.through_chain_for(ThroughChainReason::NoFileFrame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_labels_name_the_route_and_the_reason_and_never_repeat() {
        assert_eq!(StepRoute::Direct.journal_label(), "direct");
        let mut seen = vec!["direct"];
        for reason in ThroughChainReason::ALL {
            let label = StepRoute::ThroughChainImage(reason).journal_label();
            assert_eq!(
                label,
                format!("through_chain_{}", reason.label()),
                "метка маршрута = префикс + имя причины отчёта"
            );
            assert!(!seen.contains(&label), "повтор метки {label}");
            seen.push(label);
        }
    }

    #[test]
    fn reason_indices_are_dense_unique_and_match_the_all_list() {
        for (position, reason) in ThroughChainReason::ALL.into_iter().enumerate() {
            assert_eq!(reason.index(), position, "{reason:?}");
        }
        let labels: Vec<&str> = ThroughChainReason::ALL
            .into_iter()
            .map(ThroughChainReason::label)
            .collect();
        for (position, label) in labels.iter().enumerate() {
            assert!(!labels[..position].contains(label), "повтор имени {label}");
        }
    }

    #[test]
    fn file_frame_steps_exclude_steps_without_a_file_frame() {
        let mut counters = EncoderRouteCounters {
            direct: 10,
            ..EncoderRouteCounters::default()
        };
        counters.through_chain[ThroughChainReason::NoFileFrame.index()] = 4;
        counters.through_chain[ThroughChainReason::FrontCameraIsBaseLayer.index()] = 3;
        assert_eq!(counters.through_chain_total(), 7);
        assert_eq!(counters.file_frame_steps(), 13);
        assert_eq!(
            counters.through_chain_for(ThroughChainReason::FrontCameraIsBaseLayer),
            3
        );
    }
}
