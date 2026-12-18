//! План сетки по зуму для каждого кадра видеоцепочки: выбирается ОДИН раз при приёме кадра и едет с ним через
//! очередь `look-ahead` до выдачи (сессия `11a`, пакет `P1b`).
//!
//! # Зачем «книга» планов
//! Стабилизатор держит кадр в очереди `look-ahead` несколько тактов: приём (`ingest`) и выдача (`prepare`) одного кадра
//! разнесены во времени. Если бы каждая сторона выбирала план по зуму «сейчас», граница окна стабилизатора (план при
//! приёме) и сетка шумодава (план при выдаче) разошлись бы на кадрах у переключения. Поэтому план выбирает только
//! приём, а выдача берёт его из книги по метке сенсора кадра.

use std::collections::VecDeque;

use camera_contract::geometry::{PixelRect, SensorOrientation};
use camera_contract::viewfinder_crop::{ViewfinderCrop, ZoomFactor};
use isp_vulkan::viewfinder::ViewfinderError;

use super::super::pipelines::video_chain::VideoChainSpec;
use crate::video_zoom_plan::{PlanKind, SelectedPlan, ZoomPlanConfig, ZoomPlanSelector, ZoomPlanning, ZoomView};

/// Сколько планов держит книга: глубина `look-ahead` не превышает 12 кадров, шагов в полёте — 3; с запасом.
const MAX_PENDING_PLANS: usize = 48;

/// Книга планов кадров видеоцепочки.
#[derive(Debug, Default)]
pub(super) struct FramePlanBook {
    /// Автомат выбора плана для текущей спецификации цепочки (пересоздаётся при её смене).
    selector: Option<ZoomPlanSelector>,
    /// Планы принятых, но ещё не выданных кадров: `(метка сенсора, план)`.
    pending: VecDeque<(u64, SelectedPlan)>,
    /// План последнего выданного кадра: его берут кадры «вне книги» (заполнитель, повтор кадра), чтобы лечь в ту же
    /// сетку, что и соседи по потоку, а не прыгнуть на широкий план посреди чёткого.
    last_emitted: Option<SelectedPlan>,
    /// Вид плана, последний раз названный журналу (любой источник плана, не только книга). Чистый факт наблюдения
    /// (E10): на выбор планов не влияет; сбрасывается вместе с автоматом, как и счётчик его смен.
    last_reported_kind: Option<PlanKind>,
    /// Тестовый шов: следующий принятый кадр в книгу не записывается (как кадр, не проходивший приём).
    #[cfg(feature = "test-support")]
    next_frame_left_out: bool,
}

impl FramePlanBook {
    /// План кадра при приёме. Запоминает его для выдачи. Для цепочки без планов по зуму — всегда широкий.
    ///
    /// # Errors
    /// Ошибка геометрии плана (дефект входов): кадр дальше не идёт, как и при ошибке плана на выдаче.
    pub(super) fn select_at_ingest(
        &mut self,
        spec: VideoChainSpec,
        timestamp_ns: u64,
        view: ZoomView,
        valid_area: PixelRect,
        sensor_orientation: SensorOrientation,
    ) -> Result<SelectedPlan, ViewfinderError> {
        let area = spec.processing_area();
        if self.selector.as_ref().is_none_or(|selector| selector.area() != area) {
            self.selector = Some(ZoomPlanSelector::new(area, ZoomPlanConfig::PRODUCT));
            self.pending.clear();
            self.last_emitted = None;
            self.last_reported_kind = None;
        }
        let selector = self.selector.as_mut().ok_or_else(|| ViewfinderError::InvalidGeometry {
            what: "автомат планов зума не создан".to_owned(),
        })?;
        // Для цепочки без чётких планов зум всегда «единичный»: автомат остаётся на широком плане.
        let view = match spec.zoom_planning {
            ZoomPlanning::SharpOnSettle => view,
            ZoomPlanning::WideOnly => ZoomView::UNIT,
        };
        let selected = selector.select(timestamp_ns, view, valid_area, sensor_orientation)?;
        if self.pending.len() >= MAX_PENDING_PLANS {
            let _ = self.pending.pop_front();
        }
        #[cfg(feature = "test-support")]
        if std::mem::take(&mut self.next_frame_left_out) {
            return Ok(selected);
        }
        self.pending.push_back((timestamp_ns, selected));
        Ok(selected)
    }

    /// Тестовый шов (фича `test-support`): следующий принятый кадр в книгу не записывается, и выдача берёт для него
    /// план соседа (`neighbour_plan`), как для кадра заполнителя или повтора. Одноразовый.
    #[cfg(feature = "test-support")]
    pub(super) fn leave_next_frame_out(&mut self) {
        self.next_frame_left_out = true;
    }

    /// План кадра при выдаче (шаг рисования): тот, что выбран при приёме. `None` — кадр не проходил приём (напр.
    /// кадр заполнителя или отладочный путь): вызывающий берёт широкий план по спецификации.
    pub(super) fn take_for_emit(&mut self, timestamp_ns: u64) -> Option<SelectedPlan> {
        let position = self.pending.iter().position(|(ts, _)| *ts == timestamp_ns)?;
        // Кадры выдаются по порядку приёма: всё, что старше выданного, потеряно по дороге — не копим.
        self.pending.drain(..position);
        let selected = self.pending.pop_front().map(|(_, plan)| plan);
        if selected.is_some() {
            self.last_emitted = selected;
        }
        selected
    }

    /// План для кадра, которого нет в книге (заполнитель, повтор кадра, отладочный путь): план ближайшего выданного
    /// кадра потока, если он ложится на этот кадр (та же ориентация, поле внутри `valid_area`). Иначе `None` —
    /// вызывающий берёт широкий план по спецификации. Так кадр восстановления не меняет сетку шумодава и окно
    /// стабилизатора относительно соседей: смена плана посреди чёткого дала бы перенос истории туда и обратно.
    pub(super) fn neighbour_plan(
        &self,
        valid_area: PixelRect,
        sensor_orientation: SensorOrientation,
    ) -> Option<SelectedPlan> {
        let neighbour = self.last_emitted?;
        (neighbour.plan.isp_geometry.sensor_orientation == sensor_orientation
            && neighbour.plan.fits_within_crop(valid_area))
        .then_some(neighbour)
    }

    /// Запоминает вид плана, с которым собран очередной шаг, и отдаёт вид ПРЕДЫДУЩЕГО шага (`None` — шаг первый после
    /// создания автомата). Для записи `zoom_plan_changed`: вид сравнивается по всем источникам плана (книга, сосед,
    /// умолчание цепочки), потому что смена видоискателя на экране идёт по тому плану, что реально использован.
    pub(super) fn note_reported_kind(&mut self, kind: PlanKind) -> Option<PlanKind> {
        self.last_reported_kind.replace(kind)
    }

    /// Сколько раз план менялся (широкий ↔ чёткий) с создания автомата.
    pub(super) fn switches(&self) -> u64 {
        self.selector.as_ref().map_or(0, ZoomPlanSelector::switches)
    }

    /// Начало RAW-сцены (E99): гистерезис автомата планов забывается. Книга планов уже принятых кадров НЕ чистится:
    /// кадры в очереди `look-ahead` выходят с планами, выбранными при приёме. `false` — автомата ещё нет (кадров не было).
    pub(super) fn restart_for_scene_start(&mut self) -> bool {
        let Some(selector) = self.selector.as_mut() else {
            return false;
        };
        selector.restart_rest_memory();
        true
    }

    /// Забыть всё (снятие взвода, обрыв потока).
    pub(super) fn clear(&mut self) {
        self.selector = None;
        self.pending.clear();
        self.last_emitted = None;
        self.last_reported_kind = None;
    }
}

/// Вид кадра по зуму: зум относительно кадрирования `1.0×` приложения и центр окна в пикселях буфера.
///
/// `framed_crop` — кадрирование приложения кадра (зум и центр — оптическая ось), `window` — окно файла, вокруг центра
/// которого строится чёткое поле (без стабилизации — окно с учётом кадрировки, со стабилизацией — кадрирование).
pub(super) fn zoom_view_of(framed_crop: &ViewfinderCrop, valid_area: PixelRect, window: PixelRect) -> ZoomView {
    let unit_crop = ViewfinderCrop {
        zoom: ZoomFactor::NONE,
        ..*framed_crop
    };
    let zoom = match (unit_crop.resolve(valid_area), framed_crop.resolve(valid_area)) {
        (Ok(unit), Ok(zoomed)) if zoomed.size.width > 0 => f64::from(unit.size.width) / f64::from(zoomed.size.width),
        _ => 1.0,
    };
    ZoomView {
        zoom,
        window_center: (
            f64::from(window.left) + f64::from(window.size.width) / 2.0,
            f64::from(window.top) + f64::from(window.size.height) / 2.0,
        ),
    }
}

#[cfg(test)]
#[path = "frame_plans_tests.rs"]
mod tests;
