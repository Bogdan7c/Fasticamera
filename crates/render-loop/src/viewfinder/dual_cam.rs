//! Контракты режима `Dual-Cam` PiP в потоке рендера (`render-loop`, сессия 09).
//!
//! Нейтральные типы без Vulkan: настройки конфигурации показа PiP и накопительная диагностика
//! вторичного потока камеры (`secondary_frames`) для проверки zero-copy и отсутствия утечек лизингов.

use serde::{Deserialize, Serialize};
use video_contract::PipGeometry;

/// Конфигурация режима `Dual-Cam` PiP, передаваемая в поток рендера командой [`super::ViewfinderCommand::SetDualCam`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct DualCamRenderConfig {
    /// Включена ли композиция `Dual-Cam` (поток второй камеры + карточка PiP).
    pub enabled: bool,
    /// Геометрия, соотношение сторон (`3:4` или `9:16`) и активный слой карточки PiP.
    pub pip: PipGeometry,
    /// Зеркалить ли фронтальную камеру по горизонтали в выходном видеофайле (`FrontMirror::LikePreview`).
    /// На экране фронтальная камера зеркалится всегда как селфи-превью.
    pub mirror_front_in_output: bool,
}

/// Синхронизация пар `задняя + фронталка` во взведённом видеопути (пакет P3, накопительно).
///
/// Каждый выход задней — ровно один из `pairs / front_reused / rear_without_front / rear_superseded`;
/// `front_stalled_frames` входит в `front_reused`. Каждый обработанный кадр фронталки — ровно один из
/// `pairs / front_master_frames / front_skipped` (или ещё ждёт пары).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DualCamPairingDiagnostics {
    /// Выходов задней со своим кадром фронталки (каждый кадр фронталки один раз).
    pub pairs: u64,
    /// Из `pairs`: фронталка отставала по фазе, взят свежайший кадр не старше периода (а не `±период/2`).
    pub late_pairs: u64,
    /// Выходов задней, повторивших прошлый кадр фронталки (проскальзывание или простой).
    pub front_reused: u64,
    /// Из `front_reused`: кадров фронталки не было дольше двух периодов (карточка заморожена).
    pub front_stalled_frames: u64,
    /// Кадров фронталки, так и не попавших в пару (старше окна, вытеснены из кольца или переполнили очередь).
    pub front_skipped: u64,
    /// Кадров фронталки, записанных ведущими во время простоя задней (холодная смена объектива).
    pub front_master_frames: u64,
    /// Кадров фронталки, которые вели файл, но в кодер не попали (занят, окно паузы, сбой): файл их не содержит.
    pub lead_frames_unwritten: u64,
    /// Выходов задней до первого кадра фронталки (без карточки).
    pub rear_without_front: u64,
    /// Выходов задней после простоя, чьи метки уже заняты кадрами фронталки (в файл не идут).
    pub rear_superseded: u64,
}

impl DualCamPairingDiagnostics {
    /// Складывает счётчики (накопление по сессиям и клипам).
    pub fn absorb(&mut self, other: &Self) {
        self.pairs += other.pairs;
        self.late_pairs += other.late_pairs;
        self.front_reused += other.front_reused;
        self.front_stalled_frames += other.front_stalled_frames;
        self.front_skipped += other.front_skipped;
        self.front_master_frames += other.front_master_frames;
        self.lead_frames_unwritten += other.lead_frames_unwritten;
        self.rear_without_front += other.rear_without_front;
        self.rear_superseded += other.rear_superseded;
    }
}

/// Накопительная диагностика второго потока `Dual-Cam` в `render-loop` (за жизнь сессии/бэкенда).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DualCamRenderDiagnostics {
    /// Активен ли режим `Dual-Cam` в текущем снимке настроек.
    pub enabled: bool,
    /// Сколько новых кадров второй камеры импортировано без копий через `AHardwareBuffer`.
    pub secondary_frames_imported: u64,
    /// Сколько кадров второй камеры успешно прошли облегчённый `SecondaryIspChain`.
    pub secondary_frames_rendered: u64,
    /// Сколько новых кадров второй камеры не удалось подготовить/импортировать.
    pub secondary_frame_failures: u64,
    /// Сколько кадров второй камеры возвращено, пока старая цепочка ещё читалась GPU (смена потока фронталки).
    pub secondary_frames_dropped_awaiting_chain: u64,
    /// Сколько тиков показа/записи повторно использовали готовый `VideoOutputImage` второй камеры (`NoNewFrame`).
    pub secondary_reused_ticks: u64,
    /// Сколько лизингов второй камеры возвращено по завершению серии сабмитов (без fence).
    pub secondary_leases_released_by_completion: u64,
    /// Сколько лизингов второй камеры возвращено после подтверждённого простоя GPU при выключении/закрытии.
    pub secondary_leases_released_after_idle: u64,
    /// Сколько лизингов второй камеры намеренно утекло при зависшем GPU (учтённая утечка; в норме 0).
    pub secondary_leases_leaked_on_teardown: u64,
    /// Сколько кадров экрана скомпоновано через двухслойный `PipCompositor`.
    pub pip_frames_composed_display: u64,
    /// Сколько кадров видеокодера скомпоновано в один файл через `PipCompositor`.
    pub pip_frames_composed_encoder: u64,
    /// Сколько раз вторичный `VideoFastIsp` перепекал свой `DualLut65` 3D-LUT.
    pub secondary_lut_bakes: u64,
    /// Последнее измеренное время GPU прохода `SecondaryIspChain`, мкс (`None` — ещё не собрано).
    pub secondary_isp_gpu_us_last: Option<u64>,
    /// Копии видеокадров через CPU (`0`: всегда zero-copy внутри GPU).
    pub cpu_video_frame_copies: u64,
    /// Синхронизация пар во взведённом видеопути.
    pub pairing: DualCamPairingDiagnostics,
    /// Сколько ячеек кольца кадров фронталки выделено СЕЙЧАС (датчик, а не счётчик: ячейка — полный кадр фронталки на
    /// GPU, кольцо ≈ десятки МиБ). 0 — кольца нет. После выключения `Dual-Cam` кольцо обязано уйти на ближайшем простое GPU.
    pub front_ring_cells: u64,
}

impl DualCamRenderDiagnostics {
    /// Суммирует счётчики закончившейся сессии с текущей статистикой, обновляя флаг `enabled`.
    pub(crate) fn absorb(&mut self, other: &Self) {
        self.enabled = other.enabled;
        self.secondary_frames_imported += other.secondary_frames_imported;
        self.secondary_frames_rendered += other.secondary_frames_rendered;
        self.secondary_frame_failures += other.secondary_frame_failures;
        self.secondary_frames_dropped_awaiting_chain += other.secondary_frames_dropped_awaiting_chain;
        self.secondary_reused_ticks += other.secondary_reused_ticks;
        self.secondary_leases_released_by_completion += other.secondary_leases_released_by_completion;
        self.secondary_leases_released_after_idle += other.secondary_leases_released_after_idle;
        self.secondary_leases_leaked_on_teardown += other.secondary_leases_leaked_on_teardown;
        self.pip_frames_composed_display += other.pip_frames_composed_display;
        self.pip_frames_composed_encoder += other.pip_frames_composed_encoder;
        self.secondary_lut_bakes += other.secondary_lut_bakes;
        if other.secondary_isp_gpu_us_last.is_some() {
            self.secondary_isp_gpu_us_last = other.secondary_isp_gpu_us_last;
        }
        self.cpu_video_frame_copies += other.cpu_video_frame_copies;
        self.pairing.absorb(&other.pairing);
        // Датчик, а не счётчик: берётся значение текущей сессии, не сумма.
        self.front_ring_cells = other.front_ring_cells;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dual_cam_config_is_disabled_with_unmirrored_output() {
        let cfg = DualCamRenderConfig::default();
        assert!(!cfg.enabled);
        assert!(!cfg.mirror_front_in_output);
        assert_eq!(cfg.pip, PipGeometry::default());
    }

    #[test]
    fn diagnostics_absorb_sums_counters_and_updates_enabled_flag() {
        let mut total = DualCamRenderDiagnostics {
            enabled: true,
            secondary_frames_imported: 10,
            secondary_frames_rendered: 9,
            secondary_frame_failures: 1,
            secondary_frames_dropped_awaiting_chain: 2,
            secondary_reused_ticks: 4,
            secondary_leases_released_by_completion: 2,
            secondary_leases_released_after_idle: 1,
            secondary_leases_leaked_on_teardown: 0,
            pip_frames_composed_display: 12,
            pip_frames_composed_encoder: 8,
            secondary_lut_bakes: 2,
            secondary_isp_gpu_us_last: Some(1_100),
            cpu_video_frame_copies: 0,
            pairing: DualCamPairingDiagnostics {
                pairs: 30,
                late_pairs: 5,
                front_reused: 2,
                front_stalled_frames: 1,
                front_skipped: 1,
                front_master_frames: 4,
                lead_frames_unwritten: 0,
                rear_without_front: 1,
                rear_superseded: 0,
            },
            front_ring_cells: 6,
        };
        let next = DualCamRenderDiagnostics {
            enabled: false,
            secondary_frames_imported: 5,
            secondary_frames_rendered: 5,
            secondary_frame_failures: 0,
            secondary_frames_dropped_awaiting_chain: 1,
            secondary_reused_ticks: 3,
            secondary_leases_released_by_completion: 1,
            secondary_leases_released_after_idle: 2,
            secondary_leases_leaked_on_teardown: 1,
            pip_frames_composed_display: 6,
            pip_frames_composed_encoder: 4,
            secondary_lut_bakes: 1,
            secondary_isp_gpu_us_last: Some(950),
            cpu_video_frame_copies: 0,
            pairing: DualCamPairingDiagnostics {
                pairs: 10,
                late_pairs: 1,
                front_reused: 0,
                front_stalled_frames: 0,
                front_skipped: 2,
                front_master_frames: 6,
                lead_frames_unwritten: 0,
                rear_without_front: 0,
                rear_superseded: 3,
            },
            front_ring_cells: 0,
        };
        total.absorb(&next);
        assert!(!total.enabled);
        assert_eq!(total.secondary_frames_imported, 15);
        assert_eq!(total.secondary_frames_rendered, 14);
        assert_eq!(total.secondary_frame_failures, 1);
        assert_eq!(total.secondary_frames_dropped_awaiting_chain, 3);
        assert_eq!(total.secondary_reused_ticks, 7);
        assert_eq!(total.secondary_leases_released_by_completion, 3);
        assert_eq!(total.secondary_leases_released_after_idle, 3);
        assert_eq!(total.secondary_leases_leaked_on_teardown, 1);
        assert_eq!(total.pip_frames_composed_display, 18);
        assert_eq!(total.pip_frames_composed_encoder, 12);
        assert_eq!(total.secondary_lut_bakes, 3);
        assert_eq!(total.secondary_isp_gpu_us_last, Some(950));
        assert_eq!(total.cpu_video_frame_copies, 0);
        // Датчик: значение текущей сессии, а не сумма (кольцо ушло — 0, а не 6).
        assert_eq!(total.front_ring_cells, 0);
        assert_eq!(
            total.pairing,
            DualCamPairingDiagnostics {
                pairs: 40,
                late_pairs: 6,
                front_reused: 2,
                front_stalled_frames: 1,
                front_skipped: 3,
                front_master_frames: 10,
                lead_frames_unwritten: 0,
                rear_without_front: 1,
                rear_superseded: 3,
            }
        );
    }
}
