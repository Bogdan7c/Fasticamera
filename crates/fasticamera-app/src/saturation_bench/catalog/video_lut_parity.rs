//! Группа работ `video_lut_parity` (сессия `16b`): паритет 3D-LUT `65³ DualCenterCorner`
//! внутри [`isp_vulkan::video::VideoFastIsp`] против точного цветового хвоста по всем 4 основам тона
//! (`AgX`, `ACES`, `filmic`, `Legacy`) на сцене-пробнике (`BenchScene::Probe`, 4K).

use super::*;

const fn lut_parity_row(
    name: &'static str,
    tone_base: VideoChainBenchToneBase,
    color_mode: VideoChainBenchColorMode,
    summary: &'static str,
) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::VideoChain16b {
            grid: VideoChainBenchGrid::Uhd4k,
            stab_margin_cells: (0, 0),
            denoise: VideoChainBenchDenoise::Off,
            tone_base,
            color_mode,
        },
        scene: BenchScene::Probe,
        group: WorkloadGroup::VideoLutParity,
        summary,
    }
}

/// Строки группы `video_lut_parity`: сначала точный эталон, затем LUT `65³` для каждой из 4 основ.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    lut_parity_row(
        "vlp_agx_exact",
        VideoChainBenchToneBase::Agx,
        VideoChainBenchColorMode::Exact,
        "Пробник 4K VideoFastIsp (AgX, точный хвост — эталон)",
    ),
    lut_parity_row(
        "vlp_agx_dual65",
        VideoChainBenchToneBase::Agx,
        VideoChainBenchColorMode::DualLut65,
        "Пробник 4K VideoFastIsp (AgX, LogShaper 65³ DualCenterCorner)",
    ),
    lut_parity_row(
        "vlp_aces_exact",
        VideoChainBenchToneBase::Aces,
        VideoChainBenchColorMode::Exact,
        "Пробник 4K VideoFastIsp (ACES, точный хвост — эталон)",
    ),
    lut_parity_row(
        "vlp_aces_dual65",
        VideoChainBenchToneBase::Aces,
        VideoChainBenchColorMode::DualLut65,
        "Пробник 4K VideoFastIsp (ACES, LogShaper 65³ DualCenterCorner)",
    ),
    lut_parity_row(
        "vlp_filmic_exact",
        VideoChainBenchToneBase::Filmic,
        VideoChainBenchColorMode::Exact,
        "Пробник 4K VideoFastIsp (filmic, точный хвост — эталон)",
    ),
    lut_parity_row(
        "vlp_filmic_dual65",
        VideoChainBenchToneBase::Filmic,
        VideoChainBenchColorMode::DualLut65,
        "Пробник 4K VideoFastIsp (filmic, LogShaper 65³ DualCenterCorner)",
    ),
    lut_parity_row(
        "vlp_legacy_exact",
        VideoChainBenchToneBase::Legacy,
        VideoChainBenchColorMode::Exact,
        "Пробник 4K VideoFastIsp (Legacy, точный хвост — эталон)",
    ),
    lut_parity_row(
        "vlp_legacy_dual65",
        VideoChainBenchToneBase::Legacy,
        VideoChainBenchColorMode::DualLut65,
        "Пробник 4K VideoFastIsp (Legacy, LogShaper 65³ DualCenterCorner)",
    ),
];
