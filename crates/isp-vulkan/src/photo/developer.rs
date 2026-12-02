//! [`PhotoDeveloper`] — стадия «проявление» снимка по полосам.
//!
//! # Протокол (рендер вызывает между кадрами видоискателя)
//! ```text
//! begin(request)                                  — выделяет картинку снимка, uniform, привязки (CPU, без GPU)
//! повторять:
//!   record_next_slice(command_buffer) → Recorded  — одна полоса в командный буфер кадра
//!   [рендер отправляет буфер с fence]
//!   slice_completed()                             — после fence этого сабмита
//! record_next_slice → Finished                    — полос больше нет
//! finish() → DevelopedPhoto                       — после fence последней полосы
//! ```
//! Полосы разных сабмитов упорядочены очередью (один GPU), поэтому рендер может записывать следующую полосу,
//! не дожидаясь fence предыдущей; `slice_completed` вызывается по числу подтверждённых fence-ей сабмитов.
//!
//! # Что внутри полосы
//! Область полосы (crop-ширина + ореол по ширине × строки полосы + ореол по высоте) проявляется как
//! самостоятельная мини-картинка: уровни+баланс из буфера захвата → Menon (8 проходов стенда V4) → выход
//! (матрицы, охват, тон, OETF, квантование) в окно картинки снимка. Геометрия и ореол — [`super::slicing`].
//!
//! # Память
//! Плоскости f32 — семь штук размером «область полосы» (а не кадра): для 4096×3072 при полосе 256 строк это
//! 4096 × 282 × 4 Б × 7 = 32,3 МБ = 30,8 МиБ (кадр целиком — 7 × 48 МиБ = 336 МиБ). Остальное — выход (картинка снимка
//! 4096×3072×4 = 48 МиБ на GPU, по запросу столько же в памяти хоста) и буфер захвата (24 МиБ).
//!
//! # Уничтожение
//! `PhotoDeveloper` с неподтверждёнными полосами (записаны, fence не подтверждён) при уничтожении
//! ТЕРЯЕТСЯ вместе со всеми объектами Vulkan (лучше утечка, чем уничтожение работающего GPU, соглашение крейта).

use std::sync::Arc;

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize};
use gpu_vulkan::compute::{BindingKind, BindingWrite};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::record_compute_pass_dependency;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::host_readback::HostReadbackBuffer;
use gpu_vulkan::one_shot_queue::{CompletedWork, SubmittedWork};
use gpu_vulkan::rgba8_image::Rgba8StorageImage;
use still_contract::mirror::PixelFlip;
use still_contract::shot::Rgba8Image;

use super::capture::RawCapture;
use super::config::{PhotoConfig, ToneModelSpecialization};
use super::developed::{DevelopRequest, DevelopedPhoto, DevelopmentStart, SliceOutcome};
use super::error::PhotoError;
use super::finishing;
use super::output_pass::OutputPasses;
use super::pixels::{GpuPixels, seal_or_leak};
use super::slice_pushes::SlicePushes;
use super::slicing::{DevelopmentPlan, crop_outside, max_region_rows, plan_development};
use super::targets::DevelopTargets;
use super::thumbnail::ThumbnailPlan;
use super::thumbnail_pass::{ThumbnailJob, ThumbnailPass};
use super::timing::{PhotoGpuPoint, PhotoGpuTimer, PhotoGpuTimingCollect, SliceStep};
use crate::frame_style::{FrameStyleBuffers, check_style_fits};
use crate::lens_shading_map::{LensShadingMapBuffer, check_lens_shading_step};
use crate::quality::demosaic::{MenonPass, create_pass_pipelines};
use crate::quality::frame_params::{
    CfaCode, FRAME_PARAMETERS_BYTES, OutputWindowOrigin, SourceAddressing, check_supported, frame_parameter_bytes,
};
use crate::quality::pass::QualityPass;
use crate::quality::planes::{LinearRgbPlanes, QualityPlanes};
use crate::quality::stages::{OutputUniforms, output_binding_writes};
use crate::shaders::blobs;
use crate::tone_base::ToneBaseKind;

/// Единственный слот наборов дескрипторов: проявление одно за раз.
const SLOT: usize = 0;

/// Привязки шейдера уровней: сырые отсчёты (чтение), uniform кадра, мозаика (запись), карта виньетирования.
const LEVELS_BINDINGS: [BindingKind; 4] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::ReadWriteStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
];

/// Проявитель снимка. Живёт долго (пайплайны и плоскости создаются один раз); проявляет одну картинку за раз.
pub struct PhotoDeveloper {
    /// `None` только внутри `Drop` (см. «Уничтожение» в документации модуля).
    parts: Option<Box<DeveloperParts>>,
}

impl std::fmt::Debug for PhotoDeveloper {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.parts {
            Some(parts) => write!(
                formatter,
                "PhotoDeveloper({:?}, busy: {})",
                parts.planes,
                parts.job.is_some()
            ),
            None => write!(formatter, "PhotoDeveloper(released)"),
        }
    }
}

impl PhotoDeveloper {
    /// Создаёт проявитель. `max_valid_width` — наибольшая ширина полезной области кадра (чётная): плоскости
    /// выделяются под область полосы такой ширины. Больше памяти, чем `max_region_rows × ширина × 28 байт`,
    /// проявитель не держит.
    pub fn new(context: &GpuContext, config: &PhotoConfig, max_valid_width: u32) -> Result<Self, PhotoError> {
        config.validate()?;
        let local = config.local_size()?;
        local.validate_for_device(context)?;
        let planes = QualityPlanes::new(
            context,
            vk::Extent2D {
                width: max_valid_width,
                height: max_region_rows(config.slice_rows),
            },
        )?;
        let menon = create_pass_pipelines(context, &planes, local, 1)?;
        let levels = QualityPass::new(
            context,
            "isp-photo-levels",
            blobs::PHOTO_LEVELS_COMP,
            &LEVELS_BINDINGS,
            local,
            1,
        )?;
        let output = OutputPasses::new(context, local, config.tone_model_specialization)?;
        // Миниатюра необязательна: нет пайплайна — снимки проявляются без неё (причина — в `ThumbnailOutcome`).
        let thumbnail_pass = ThumbnailPass::new(context)
            .inspect_err(|error| {
                tracing::warn!(target: "fasticamera::isp", %error, "пайплайн миниатюры не создан: снимки без миниатюры");
            })
            .ok();
        Ok(Self {
            parts: Some(Box::new(DeveloperParts {
                job: None,
                timer: None,
                thumbnail_pass,
                output,
                menon,
                levels,
                planes,
                config: *config,
                max_valid_width,
                context: context.clone(),
            })),
        })
    }

    /// Начинает проявление: проверяет вход, строит план полос, выделяет картинку снимка (и буфер для JPEG по
    /// запросу), привязывает ресурсы. GPU не трогает и команд не пишет.
    ///
    /// Ошибка не оставляет активной проявки. Пока проявка не завершена ([`Self::finish`]) или не отменена
    /// ([`Self::cancel`]), повторный `begin` — `Busy`.
    pub fn begin(&mut self, request: &DevelopRequest<'_>) -> Result<DevelopmentStart, PhotoError> {
        // Сначала вход (те же отказы `Busy`/`InvalidInput`, что и раньше), только потом — выделение целей.
        self.check_request(request)?;
        let parts = self.parts_mut()?;
        let thumbnail = parts.thumbnail_plan_for(request)?;
        let context = parts.context.clone();
        let targets = DevelopTargets::allocate(&context, request.crop.size, request.readback, thumbnail)?;
        self.begin_with_targets(request, targets)
    }

    /// Проверяет запрос так же, как `begin` (занятость, параметры, область снимка, план полос), но ничего не
    /// выделяет и не меняет: вызывающий узнаёт об отказе ДО того, как закажет цели на другом потоке.
    pub fn check_request(&self, request: &DevelopRequest<'_>) -> Result<(), PhotoError> {
        let parts = self.parts.as_deref().ok_or(PhotoError::OutOfOrder {
            what: "проявитель уже уничтожается",
        })?;
        parts.plan_for(request).map(|_| ())
    }

    /// То же, но цели (картинка и копия для JPEG) выделены заранее, возможно на другом потоке
    /// ([`DevelopTargets::allocate`]): здесь — только проверка, что они подходят запросу, и привязки.
    pub fn begin_with_targets(
        &mut self,
        request: &DevelopRequest<'_>,
        targets: DevelopTargets,
    ) -> Result<DevelopmentStart, PhotoError> {
        let parts = self.parts_mut()?;
        let thumbnail = parts.thumbnail_plan_for(request)?;
        if let Some(mismatch) = targets.mismatch_with(request.crop.size, request.readback, thumbnail) {
            return Err(PhotoError::InvalidInput { what: mismatch });
        }
        parts.begin(request, targets)
    }

    /// Записывает следующую полосу в `command_buffer` (состояние записи, вне рендеринга). Все проверки — до
    /// первой команды: при ошибке в буфер ничего не записано и состояние не изменилось.
    ///
    /// Нет активной проявки — `OutOfOrder`. Все полосы записаны — [`SliceOutcome::Finished`] (буфер не тронут).
    pub fn record_next_slice(&mut self, command_buffer: vk::CommandBuffer) -> Result<SliceOutcome, PhotoError> {
        self.parts_mut()?.record_next_slice(command_buffer)
    }

    /// Сообщает проявителю, какой отправленной работой записана очередная полоса (сразу после
    /// `OneShotSubmitter::submit` с `record_next_slice`, вернувшим `Recorded`). Копии в буферы хоста (снимок для
    /// JPEG, миниатюра) записаны в ПОСЛЕДНЕМ шаге (отделке); последняя отметка и есть связь «буфер ↔ работа», по которой `finish`
    /// проверяет доказательство. Пропущенная отметка последней полосы — отказ `finish` (`SealRefused`).
    pub fn note_slice_submitted(&mut self, work: &SubmittedWork) -> Result<(), PhotoError> {
        self.parts_mut()?.note_slice_submitted(work)
    }

    /// Подтверждает: сабмит, куда записана очередная неподтверждённая полоса, завершён. Звать по разу на
    /// каждую записанную полосу, по порядку записи; `proof` — доказательство завершения именно этого сабмита
    /// (`OneShotSubmitter::poll → Completed`). Доказательство ПОСЛЕДНЕЙ полосы запечатывает буфер чтения снимка.
    pub fn slice_completed(&mut self, proof: &CompletedWork) -> Result<(), PhotoError> {
        self.parts_mut()?.slice_completed(proof)
    }

    /// Завершает проявку: все полосы записаны и подтверждены. Освобождает наборы дескрипторов и отдаёт снимок.
    pub fn finish(&mut self) -> Result<DevelopedPhoto, PhotoError> {
        self.parts_mut()?.finish()
    }

    /// Отменяет проявку (снимок отброшен), освобождая ресурсы. Если есть неподтверждённые полосы — `Busy`:
    /// сначала подтвердите fence-и (GPU ещё пишет в картинку).
    pub fn cancel(&mut self) -> Result<(), PhotoError> {
        self.parts_mut()?.cancel()
    }

    /// Есть ли активная проявка (между `begin` и `finish`/`cancel`).
    pub fn is_developing(&self) -> bool {
        self.parts.as_ref().is_some_and(|parts| parts.job.is_some())
    }

    /// Включает метки времени GPU по проходам (см. [`super::timing`]). Нельзя во время проявки (`Busy`): первый
    /// шаг уже записан без сброса меток. Повторный вызов ничего не меняет.
    pub fn enable_gpu_timing(&mut self) -> Result<(), PhotoError> {
        let parts = self.parts_mut()?;
        if parts.job.is_some() {
            return Err(PhotoError::Busy {
                what: "метки времени включаются между проявками",
            });
        }
        if parts.timer.is_none() {
            parts.timer = Some(PhotoGpuTimer::new(&parts.context)?);
        }
        Ok(())
    }

    /// Забирает метки последней проявки; не ждёт GPU. Звать после fence её сабмитов и ДО записи следующей проявки
    /// (она сбросит метки). Прибор выключен — `NothingRecorded`.
    pub fn collect_gpu_timing(&mut self) -> Result<PhotoGpuTimingCollect, PhotoError> {
        match self.parts_mut()?.timer.as_mut() {
            Some(timer) => Ok(timer.collect()?),
            None => Ok(PhotoGpuTimingCollect::NothingRecorded),
        }
    }

    /// Плоскости линейного RGB камеры ПОСЛЕДНЕЙ записанной полосы (диагностика и тесты паритета): плотные строки
    /// шириной области проявления, строк столько, сколько в области полосы. Содержимое определено после fence
    /// сабмита этой полосы и до записи следующей. Нет проявителя (уничтожается) — `None`.
    pub fn linear_rgb_planes(&self) -> Option<LinearRgbPlanes<'_>> {
        self.parts.as_ref().and_then(|parts| parts.planes.linear_rgb().ok())
    }

    /// Память плоскостей, байт (7 плоскостей f32 под область полосы): для отчётов и диагностики.
    pub fn plane_memory_bytes(&self) -> u64 {
        self.parts.as_ref().map_or(0, |parts| {
            let planes = parts.planes.extent();
            u64::from(planes.width) * u64::from(planes.height) * 4 * 7
        })
    }

    fn parts_mut(&mut self) -> Result<&mut DeveloperParts, PhotoError> {
        self.parts.as_deref_mut().ok_or(PhotoError::OutOfOrder {
            what: "проявитель уже уничтожается",
        })
    }
}

impl Drop for PhotoDeveloper {
    fn drop(&mut self) {
        let Some(parts) = self.parts.take() else { return };
        if parts.has_unconfirmed_slices() {
            tracing::error!(
                target: "fasticamera::isp",
                "проявитель снимка уничтожается с неподтверждёнными полосами: объекты Vulkan намеренно утекают"
            );
            std::mem::forget(parts);
        }
    }
}

/// Состояние и объекты проявителя. Порядок полей = порядок уничтожения: ресурсы проявки (на них ссылаются
/// наборы дескрипторов) → проходы → плоскости.
struct DeveloperParts {
    job: Option<Job>,
    /// Метки времени GPU; `None` — прибор выключен (по умолчанию), метки в буферы не пишутся.
    timer: Option<PhotoGpuTimer>,
    /// Пайплайн миниатюры; `None` — не создался (проявка идёт без миниатюры).
    thumbnail_pass: Option<ThumbnailPass>,
    output: OutputPasses,
    menon: Vec<(MenonPass, QualityPass)>,
    levels: QualityPass,
    planes: QualityPlanes,
    config: PhotoConfig,
    max_valid_width: u32,
    context: GpuContext,
}

/// Активная проявка.
struct Job {
    plan: DevelopmentPlan,
    raw: RawCapture,
    cfa: CfaCode,
    /// Модель основы тона проявки: по ней выбран вариант выходного прохода.
    tone: ToneBaseKind,
    /// Переворот пикселей картинки снимка (зеркало): уходит в push-константы выходного прохода каждой полосы.
    flip: PixelFlip,
    image: Arc<Rgba8StorageImage>,
    readback: Option<HostReadbackBuffer>,
    /// Миниатюра: записывается в последнюю полосу, печатается тем же доказательством.
    thumbnail: ThumbnailJob,
    /// Uniform-параметры кадра: на них ссылается набор дескрипторов, пока GPU не закончит.
    _parameters: HostBuffer,
    /// Основа тона, цвет вида и таблица вида проявки: на них тоже ссылается набор выхода.
    _style: FrameStyleBuffers,
    /// Карта виньетирования проявки (над полезной областью кадра): на неё тоже ссылается набор уровней.
    _lens_shading_map: LensShadingMapBuffer,
    /// Сколько полос записано (индекс следующей).
    recorded: usize,
    /// Сколько записанных полос ещё не подтверждено fence-ом.
    unconfirmed: usize,
    /// Доказательство завершения последней подтверждённой полосы. Копия в буфер чтения записана в ПОСЛЕДНЕЙ
    /// полосе, а полосы подтверждаются по порядку записи, поэтому к `finish` (все подтверждены) здесь лежит
    /// доказательство именно сабмита с копией.
    last_proof: Option<CompletedWork>,
}

impl DeveloperParts {
    /// План миниатюры запроса при конфиге проявителя.
    fn thumbnail_plan_for(&self, request: &DevelopRequest<'_>) -> Result<ThumbnailPlan, PhotoError> {
        self.config.thumbnail_plan(request.crop.size, request.rotation)
    }

    fn has_unconfirmed_slices(&self) -> bool {
        self.job.as_ref().is_some_and(|job| job.unconfirmed > 0)
    }

    fn begin(&mut self, request: &DevelopRequest<'_>, targets: DevelopTargets) -> Result<DevelopmentStart, PhotoError> {
        let plan = self.plan_for(request)?;
        let valid = request.raw.valid_area();
        let cfa = CfaCode::from_pattern(request.params.pattern);
        // Левый/верхний край адресации не нужен: области полос задаются push-константами; шаг строки — только
        // для порядка (шейдер уровней берёт ширину буфера захвата из push-констант).
        let source = SourceAddressing {
            left: 0,
            top: 0,
            row_stride_bytes: valid.width.saturating_mul(2),
        };
        self.begin_planned(request, targets, plan, cfa, source)
    }

    /// Проверка входа и план полос (без выделений и без изменения состояния).
    fn plan_for(&self, request: &DevelopRequest<'_>) -> Result<DevelopmentPlan, PhotoError> {
        if self.job.is_some() {
            return Err(PhotoError::Busy {
                what: "предыдущая проявка не завершена (finish или cancel)",
            });
        }
        check_supported(request.params)?;
        // Замороженный прежний выходной шейдер (`Runtime`, A/B-эталон) переворота не умеет и трогать его нельзя:
        // отказ до выделений, а не молчаливо незеркальный снимок.
        if request.flip != PixelFlip::None && self.config.tone_model_specialization == ToneModelSpecialization::Runtime
        {
            return Err(PhotoError::InvalidInput {
                what: "переворот снимка (зеркало) не поддержан замороженным путём ToneModelSpecialization::Runtime"
                    .to_owned(),
            });
        }
        // Карта виньетирования помещается в буфер проявки — отказ тот же `begin`/`check_request`, до выделений.
        check_lens_shading_step(
            &request.params.lens_shading,
            request.raw.size(),
            self.config.lens_shading_map,
        )?;
        // Таблица вида помещается в буфер проявки — тот же отказ до выделений.
        check_style_fits(request.params, self.config.look_lut)?;
        let valid = request.raw.valid_area();
        // Область снимка — в координатах буфера кадра; план считается в координатах полезной области.
        let crop_in_valid = PixelRect {
            left: request
                .crop
                .left
                .checked_sub(valid.left)
                .ok_or_else(|| crop_outside(request.crop, valid.left))?,
            top: request
                .crop
                .top
                .checked_sub(valid.top)
                .ok_or_else(|| crop_outside(request.crop, valid.top))?,
            size: request.crop.size,
        };
        let plan = plan_development(request.raw.size(), crop_in_valid, self.config.slice_rows)?;
        if plan.region_width > self.max_valid_width {
            return Err(PhotoError::InvalidInput {
                what: format!(
                    "ширина области проявления {} больше ширины, под которую выделены плоскости ({})",
                    plan.region_width, self.max_valid_width
                ),
            });
        }
        Ok(plan)
    }

    /// Начало проверенной проявки: uniform-параметры, привязки, задание.
    fn begin_planned(
        &mut self,
        request: &DevelopRequest<'_>,
        targets: DevelopTargets,
        plan: DevelopmentPlan,
        cfa: CfaCode,
        source: SourceAddressing,
    ) -> Result<DevelopmentStart, PhotoError> {
        let mut parameters = HostBuffer::new(
            &self.context,
            FRAME_PARAMETERS_BYTES,
            HostBufferUsage::UniformParameters,
        )?;
        // Выходной проход находит координаты пикселя в полезной области по началу области снимка (белый точки).
        let crop_origin = plan.crop_in_valid_area();
        let output_origin = OutputWindowOrigin {
            left: crop_origin.left,
            top: crop_origin.top,
        };
        parameters.write_bytes(0, &frame_parameter_bytes(request.params, source, output_origin))?;
        // Стиль проявки: основа тона, цвет вида и таблица. Таблица больше буфера — отказ `begin` до выделения
        // чего-либо ещё.
        let mut style = FrameStyleBuffers::new(&self.context, self.config.look_lut)?;
        style.prepare(request.params)?;
        // Карта лежит над ПОЛЕЗНОЙ областью кадра (размер — размер захваченного буфера), а полосы адресуют её
        // абсолютными координатами (смещение области полосы — push-константы). Карта больше буфера — отказ
        // `begin` до выделения чего-либо ещё.
        let mut lens_shading_map = LensShadingMapBuffer::new(&self.context, self.config.lens_shading_map)?;
        lens_shading_map.prepare(&request.params.lens_shading, request.raw.size())?;
        // Цели выделены заранее (`DevelopTargets`) и уже проверены на размер (`plan.crop_size == crop.size`).
        let DevelopTargets {
            image,
            readback,
            thumbnail,
        } = targets;
        let tone = ToneBaseKind::of(request.params);
        if let Err(error) = self.bind_job_resources(request.raw, &parameters, &style, &lens_shading_map, &image, tone) {
            // Ресурсы проявки (картинка, uniform) сейчас уничтожатся, а наборы могли запомнить их хэндлы: сброс
            // запомненного обязателен (см. `DescriptorRing::release_after_fence`). Наборы ни в одном
            // отправленном буфере не использовались, поэтому освободить их можно сразу.
            self.release_descriptor_slots()?;
            return Err(error);
        }

        let thumbnail = ThumbnailJob::begin(thumbnail, self.thumbnail_pass.as_mut(), &image, cfa);
        let start = DevelopmentStart {
            // Шагов записи: полосы вывода + один шаг отделки (миниатюра и копии, см. `finishing`).
            slice_count: plan.slices.len() + 1,
            image_size: plan.crop_size,
            widest_region: PixelSize::new(
                plan.region_width,
                plan.slices.iter().map(|slice| slice.region_rows).max().unwrap_or(0),
            ),
        };
        self.job = Some(Job {
            plan,
            raw: request.raw.clone(),
            cfa,
            tone,
            flip: request.flip,
            image,
            readback,
            thumbnail,
            _parameters: parameters,
            _style: style,
            _lens_shading_map: lens_shading_map,
            recorded: 0,
            unconfirmed: 0,
            last_proof: None,
        });
        Ok(start)
    }

    /// Привязывает ресурсы проявки к наборам уровней и выхода (плоскости Menon привязаны при создании).
    fn bind_job_resources(
        &mut self,
        raw: &RawCapture,
        parameters: &HostBuffer,
        style: &FrameStyleBuffers,
        lens_shading_map: &LensShadingMapBuffer,
        image: &Rgba8StorageImage,
        tone: ToneBaseKind,
    ) -> Result<(), PhotoError> {
        self.levels.bind(
            SLOT,
            &[
                BindingWrite {
                    binding: 0,
                    resource: raw.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: parameters.binding(),
                },
                BindingWrite {
                    binding: 2,
                    resource: self.planes.mosaic().read_write_binding(),
                },
                BindingWrite {
                    binding: 3,
                    resource: lens_shading_map.binding(),
                },
            ],
        )?;
        let uniforms = OutputUniforms {
            frame_parameters: parameters.binding(),
            style: style.bindings(),
            lens_shading_map: lens_shading_map.binding(),
        };
        let writes = output_binding_writes(self.planes.linear_rgb()?, uniforms, image.storage_binding());
        self.output.bind_for(tone, &writes)?;
        Ok(())
    }

    fn record_next_slice(&mut self, command_buffer: vk::CommandBuffer) -> Result<SliceOutcome, PhotoError> {
        let Some(job) = self.job.as_ref() else {
            return Err(PhotoError::OutOfOrder {
                what: "record_next_slice без активной проявки (begin)",
            });
        };
        let step_count = job.plan.slices.len() + 1;
        let Some(slice) = job.plan.slices.get(job.recorded).copied() else {
            if job.recorded >= step_count {
                return Ok(SliceOutcome::Finished);
            }
            // Полосы кончились, осталась отделка: миниатюра и копии отдельным шагом (14g, свой кадр видоискателя).
            finishing::record_finishing_step(
                &self.context,
                command_buffer,
                finishing::FinishingParts {
                    image: &job.image,
                    readback: job.readback.as_ref(),
                    thumbnail: &job.thumbnail,
                    thumbnail_pass: self.thumbnail_pass.as_ref(),
                    timer: &mut self.timer,
                },
            )?;
            return self.note_step_recorded();
        };
        let pushes = SlicePushes::new(&job.plan, &slice, job.cfa, job.raw.size().width, job.flip);
        self.check_slice(&pushes, job.tone)?;

        // --- Команды (все проверки пройдены) ---
        let step = SliceStep::new(job.recorded, job.plan.slices.len());
        if step.is_first {
            job.image.record_prepare_for_compute_write(command_buffer);
            if let Some(timer) = self.timer.as_mut() {
                timer.begin_development(command_buffer)?;
            }
        }
        // Начало полосы: прошлые полосы (в том числе в прошлых сабмитах) и захват закончили писать плоскости.
        record_compute_pass_dependency(&self.context, command_buffer);
        if step.is_sample {
            PhotoGpuTimer::mark_if_enabled(&mut self.timer, command_buffer, PhotoGpuPoint::BeforeSample)?;
        }
        self.levels.record(command_buffer, SLOT, &pushes.levels)?;
        if step.is_sample {
            PhotoGpuTimer::mark_if_enabled(&mut self.timer, command_buffer, PhotoGpuPoint::Levels)?;
        }
        for (menon_pass, pass) in &self.menon {
            record_compute_pass_dependency(&self.context, command_buffer);
            pass.record(command_buffer, SLOT, &pushes.geometry)?;
            if step.is_sample {
                PhotoGpuTimer::mark_if_enabled(&mut self.timer, command_buffer, PhotoGpuPoint::Demosaic(*menon_pass))?;
            }
        }
        record_compute_pass_dependency(&self.context, command_buffer);
        self.output.record_for(job.tone, command_buffer, &pushes.output)?;
        if step.is_sample {
            PhotoGpuTimer::mark_if_enabled(&mut self.timer, command_buffer, PhotoGpuPoint::Output)?;
        }
        if step.is_last {
            PhotoGpuTimer::mark_if_enabled(&mut self.timer, command_buffer, PhotoGpuPoint::AfterSample)?;
        }
        self.note_step_recorded()
    }

    /// Шаг записан в командный буфер: учёт (индекс следующего, ждущие fence) и сколько шагов осталось.
    fn note_step_recorded(&mut self) -> Result<SliceOutcome, PhotoError> {
        let Some(job) = self.job.as_mut() else {
            return Err(PhotoError::OutOfOrder {
                what: "проявка пропала во время записи полосы",
            });
        };
        job.recorded += 1;
        job.unconfirmed += 1;
        Ok(SliceOutcome::Recorded {
            remaining: job.plan.slices.len() + 1 - job.recorded,
        })
    }

    /// Проверки dispatch всех проходов полосы без записи команд.
    fn check_slice(&self, pushes: &SlicePushes, tone: ToneBaseKind) -> Result<(), PhotoError> {
        self.levels.check(SLOT, &pushes.levels)?;
        for (_, pass) in &self.menon {
            pass.check(SLOT, &pushes.geometry)?;
        }
        self.output.check_for(tone, &pushes.output)?;
        Ok(())
    }

    fn note_slice_submitted(&mut self, work: &SubmittedWork) -> Result<(), PhotoError> {
        let Some(job) = self.job.as_mut() else {
            return Err(PhotoError::OutOfOrder {
                what: "note_slice_submitted без активной проявки",
            });
        };
        if let Some(readback) = job.readback.as_mut() {
            readback.mark_written_by(work);
        }
        job.thumbnail.mark_written_by(work);
        Ok(())
    }

    fn slice_completed(&mut self, proof: &CompletedWork) -> Result<(), PhotoError> {
        let Some(job) = self.job.as_mut() else {
            return Err(PhotoError::OutOfOrder {
                what: "slice_completed без активной проявки",
            });
        };
        if job.unconfirmed == 0 {
            return Err(PhotoError::OutOfOrder {
                what: "slice_completed: нет записанной полосы, ждущей подтверждения",
            });
        }
        job.unconfirmed -= 1;
        job.last_proof = Some(proof.clone());
        Ok(())
    }

    fn finish(&mut self) -> Result<DevelopedPhoto, PhotoError> {
        let Some(job) = self.job.as_ref() else {
            return Err(PhotoError::OutOfOrder {
                what: "finish без активной проявки",
            });
        };
        if job.recorded < job.plan.slices.len() + 1 {
            return Err(PhotoError::OutOfOrder {
                what: "finish: записаны не все полосы",
            });
        }
        if job.unconfirmed > 0 {
            return Err(PhotoError::OutOfOrder {
                what: "finish: есть полосы без подтверждения fence-ом",
            });
        }
        self.release_descriptor_slots()?;
        let Some(job) = self.job.take() else {
            return Err(PhotoError::OutOfOrder {
                what: "проявка пропала при завершении",
            });
        };
        let size = job.plan.crop_size;
        let thumbnail = job.thumbnail.seal(job.last_proof.as_ref());
        let host_rgba8 = match job.readback {
            Some(readback) => {
                // Копия записана в последней полосе, её завершение подтверждено (unconfirmed == 0) доказательством.
                let Some(proof) = job.last_proof.as_ref() else {
                    return Err(PhotoError::OutOfOrder {
                        what: "finish: нет доказательства завершения последней полосы",
                    });
                };
                let pixels = Arc::new(GpuPixels::new(seal_or_leak(readback, proof)?));
                Some(
                    Rgba8Image::new(size, pixels).map_err(|mismatch| PhotoError::InvalidInput {
                        what: mismatch.to_string(),
                    })?,
                )
            }
            None => None,
        };
        Ok(DevelopedPhoto {
            image: job.image,
            size,
            host_rgba8,
            thumbnail,
        })
    }

    fn cancel(&mut self) -> Result<(), PhotoError> {
        match &self.job {
            None => Ok(()),
            Some(job) if job.unconfirmed > 0 => Err(PhotoError::Busy {
                what: "есть полосы без подтверждения fence-ом: GPU ещё пишет в картинку снимка",
            }),
            Some(_) => {
                self.release_descriptor_slots()?;
                self.job = None;
                Ok(())
            }
        }
    }

    /// Fence всех сабмитов проявки подтверждены: наборы уровней и выхода можно привязывать к новым ресурсам.
    fn release_descriptor_slots(&self) -> Result<(), PhotoError> {
        self.levels.release_slot_after_fence(SLOT)?;
        self.output.release_slot_after_fence()?;
        if let Some(pass) = &self.thumbnail_pass {
            pass.release_slot_after_fence()?;
        }
        for (_, pass) in &self.menon {
            pass.release_slot_after_fence(SLOT)?;
        }
        Ok(())
    }
}
