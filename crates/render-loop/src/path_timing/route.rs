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
    /// Картинка кодера не получена заранее (все заняты и срок ожидания вышел).
    NoReservedImage,
    /// Включён `Dual-Cam`: выход задней может уйти в PiP, а пара решается после ISP.
    DualCamPip,
    /// Выход цепочки другого размера, чем кадр файла (QuickTake из `PHOTO`, портрет в альбомный файл): окно источника
    /// не тождественное, нужен перенос с подрезкой или поворотом.
    ChainSizeDiffersFromFile,
    /// Камера повёрнута относительно начала файла (переворот спереди/сзади в одном файле): нужен поворот на 180°.
    RelativeRotation,
    /// Следующий шаг (дубль кадра фронтальной камеры в файле 50/60) прочтёт ПОЛНЫЙ кадр этого шага, а прямой шаг с
    /// половинным превью его не пишет: кадр идёт с переносом.
    FullFrameForFrontDuplicate,
    /// Приложение заказало фото во время записи: ему нужен полный кадр, которого прямой шаг с половинным превью не пишет.
    FullFrameForPhoto,
}

impl ThroughChainReason {
    /// Все причины в порядке отчёта (индексы счётчиков).
    pub const ALL: [Self; 9] = [
        Self::NoFileFrame,
        Self::DisabledBySwitch,
        Self::DirectWriteUnavailable,
        Self::NoReservedImage,
        Self::DualCamPip,
        Self::ChainSizeDiffersFromFile,
        Self::RelativeRotation,
        Self::FullFrameForFrontDuplicate,
        Self::FullFrameForPhoto,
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
            Self::DualCamPip => 4,
            Self::ChainSizeDiffersFromFile => 5,
            Self::RelativeRotation => 6,
            Self::FullFrameForFrontDuplicate => 7,
            Self::FullFrameForPhoto => 8,
        }
    }

    /// Стабильное имя причины для отчёта и журнала.
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoFileFrame => "no_file_frame",
            Self::DisabledBySwitch => "disabled_by_switch",
            Self::DirectWriteUnavailable => "direct_write_unavailable",
            Self::NoReservedImage => "no_reserved_image",
            Self::DualCamPip => "dual_cam_pip",
            Self::ChainSizeDiffersFromFile => "chain_size_differs_from_file",
            Self::RelativeRotation => "relative_rotation",
            Self::FullFrameForFrontDuplicate => "full_frame_for_front_duplicate",
            Self::FullFrameForPhoto => "full_frame_for_photo",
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
        counters.through_chain[ThroughChainReason::DualCamPip.index()] = 3;
        assert_eq!(counters.through_chain_total(), 7);
        assert_eq!(counters.file_frame_steps(), 13);
        assert_eq!(counters.through_chain_for(ThroughChainReason::DualCamPip), 3);
    }
}
