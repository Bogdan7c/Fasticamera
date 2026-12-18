//! Safety-модуль: поток одного датчика на своём `ALooper` (NDK `android/sensor.h`, `looper.h`).
//!
//! Поток готовит `ALooper`, создаёт очередь событий датчика, включает его с нужным периодом
//! и забирает пачки показаний, пока его не остановят. JNI здесь нет — датчики идут мимо Java
//! (задел V3 README: «без JNI на горячем пути»).
//!
//! Датчик выбирается по типу платформы по умолчанию (`ASensorManager_getDefaultSensor`) или, для датчиков
//! производителя, по строковому типу из списка датчиков (`ASensorManager_getSensorList`,
//! `ASensor_getStringType`). Что платформа сообщила о датчике, возвращается вместе с запуском
//! ([`SensorThread::platform_info`]).
//!
//! Остановка: [`SensorThread`] в `Drop` ставит флаг, будит looper (`ALooper_wake`) и ждёт
//! поток. Чтобы `ALooper_wake` никогда не попал в уже освобождённый looper, ручка держит
//! на него собственную ссылку (`ALooper_acquire`) и отпускает её только после `join`.

use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ndk_sys::{
    ALOOPER_PREPARE_ALLOW_NON_CALLBACKS, ALooper, ALooper_acquire, ALooper_pollOnce, ALooper_prepare, ALooper_release,
    ALooper_wake, ASensor, ASensor_getFifoMaxEventCount, ASensor_getFifoReservedEventCount, ASensor_getHandle,
    ASensor_getMinDelay, ASensor_getName, ASensor_getReportingMode, ASensor_getResolution, ASensor_getStringType,
    ASensor_getType, ASensor_getVendor, ASensor_isWakeUpSensor, ASensorEvent, ASensorEventQueue,
    ASensorEventQueue_disableSensor, ASensorEventQueue_enableSensor, ASensorEventQueue_getEvents,
    ASensorEventQueue_registerSensor, ASensorManager, ASensorManager_createEventQueue,
    ASensorManager_destroyEventQueue, ASensorManager_getDefaultSensor, ASensorManager_getInstanceForPackage,
    ASensorManager_getSensorList,
};
use shell_contract::motion::SensorSourceError;
use shell_contract::raw_sensor::{PlatformValue, RAW_SENSOR_MAX_VALUES, SensorPlatformInfo, SensorReportingMode};

use crate::sensor_choice::{SensorCandidate, pick_by_string_type};

/// Идентификатор нашей очереди в `ALooper_pollOnce` (любое неотрицательное число).
const SENSOR_LOOPER_IDENT: c_int = 1;
/// Сколько показаний забирать за один вызов `getEvents`.
const EVENTS_PER_BATCH: usize = 32;
/// Страховочный таймаут ожидания looper: флаг остановки проверяется хотя бы так часто,
/// даже если `ALooper_wake` по какой-то причине не дошёл.
const POLL_TIMEOUT: Duration = Duration::from_millis(250);
/// `maxBatchReportLatencyUs = 0`: потоковая доставка без пакетирования в FIFO датчика.
const STREAMING_BATCH_LATENCY_US: i64 = 0;

/// Какой датчик искать у платформы.
#[derive(Debug, Clone)]
pub enum SensorSelector {
    /// Датчик платформы по умолчанию для типа `ASENSOR_TYPE_*`.
    DefaultOfType(c_int),
    /// Датчик производителя по строковому типу (`ASensor_getStringType`) из списка датчиков.
    VendorStringType(CString),
}

/// Как включить датчик.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorDelivery {
    /// С периодом (`ASensorEventQueue_registerSensor`, пакетирования в FIFO нет).
    Periodic(Duration),
    /// На частоте платформы по умолчанию (`ASensorEventQueue_enableSensor`): датчики «по изменению».
    PlatformDefaultRate,
}

/// Что запускать.
#[derive(Debug, Clone)]
pub struct SensorThreadSpec {
    /// Имя датчика для логов и ошибок.
    pub sensor_name: &'static str,
    pub selector: SensorSelector,
    pub delivery: SensorDelivery,
    /// Имя пакета приложения для `ASensorManager_getInstanceForPackage`.
    pub package_name: CString,
    /// Имя потока (видно в systrace и в отчётах паник).
    pub thread_name: String,
}

/// Указатель на looper, который можно передать в другой поток для `ALooper_wake`.
pub(super) struct LooperHandle(NonNull<ALooper>);

// SAFETY: ALooper — объект со счётчиком ссылок; ALooper_wake и ALooper_release документированы
// как вызываемые с любого потока. Ручка держит собственную ссылку (acquire) до своего Drop.
unsafe impl Send for LooperHandle {}

impl LooperHandle {
    /// Берёт собственную ссылку на looper потока (`ALooper_acquire`); отпустится в `Drop`.
    /// Общий для потоков датчиков и vsync: оба будятся снаружи через [`Self::wake`].
    pub(super) fn acquire(looper: NonNull<ALooper>) -> Self {
        // SAFETY: looper получен от ALooper_prepare/forThread и действителен; ссылка парная к release в Drop.
        unsafe { ALooper_acquire(looper.as_ptr()) };
        Self(looper)
    }

    /// Будит looper (`ALooper_wake`): `pollOnce` вернётся, поток проверит флаг остановки.
    pub(super) fn wake(&self) {
        // SAFETY: ручка держит ссылку на looper, объект жив.
        unsafe { ALooper_wake(self.0.as_ptr()) };
    }
}

impl Drop for LooperHandle {
    fn drop(&mut self) {
        // SAFETY: ссылка взята ALooper_acquire в потоке датчика и отпускается один раз.
        unsafe { ALooper_release(self.0.as_ptr()) };
    }
}

/// Работающий поток датчика. Уничтожение останавливает датчик и поток.
pub struct SensorThread {
    stop_requested: Arc<AtomicBool>,
    looper: Option<LooperHandle>,
    worker: Option<JoinHandle<()>>,
    sensor_name: &'static str,
    platform_info: SensorPlatformInfo,
}

impl SensorThread {
    /// Что платформа сообщила о включённом датчике (читается один раз при запуске).
    pub fn platform_info(&self) -> &SensorPlatformInfo {
        &self.platform_info
    }
}

impl Drop for SensorThread {
    fn drop(&mut self) {
        self.stop_requested.store(true, Ordering::Release);
        if let Some(looper) = &self.looper {
            // SAFETY: ручка держит ссылку на looper, объект жив.
            unsafe { ALooper_wake(looper.0.as_ptr()) };
        }
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!(target: "fasticamera::shell", sensor = self.sensor_name, "поток датчика завершился паникой");
        }
        // Ссылку на looper отпускаем только после join (порядок полей не важен: явный take).
        drop(self.looper.take());
    }
}

/// Запускает поток датчика; `on_event` вызывается в нём для каждого показания.
/// Возвращается только после того, как датчик включён или запуск провалился.
pub fn start_sensor_thread(
    spec: SensorThreadSpec,
    on_event: impl FnMut(&ASensorEvent) + Send + 'static,
) -> Result<SensorThread, SensorSourceError> {
    let stop_requested = Arc::new(AtomicBool::new(false));
    let (startup_sender, startup_receiver) = sync_channel(1);
    let worker_stop = Arc::clone(&stop_requested);
    let sensor_name = spec.sensor_name;
    let worker = thread::Builder::new()
        .name(spec.thread_name.clone())
        .spawn(move || {
            run_sensor_thread(&spec, &worker_stop, on_event, |startup| {
                // Если запускающий уже не ждёт (невозможно: он ждёт recv), отчёт просто не нужен.
                let _ = startup_sender.send(startup);
            });
        })
        .map_err(|error| SensorSourceError::PlatformFailure {
            sensor: sensor_name,
            reason: format!("поток не создан: {error}"),
        })?;
    let startup = startup_receiver.recv().map_err(|_| SensorSourceError::PlatformFailure {
        sensor: sensor_name,
        reason: "поток датчика завершился до отчёта о запуске".to_owned(),
    });
    match startup.and_then(|result| result) {
        Ok((looper, platform_info)) => Ok(SensorThread {
            stop_requested,
            looper: Some(looper),
            worker: Some(worker),
            sensor_name,
            platform_info,
        }),
        Err(error) => {
            // Поток уже вышел (запуск не удался) — дожидаемся, чтобы не оставлять висящих.
            let _ = worker.join();
            Err(error)
        }
    }
}

/// Открытая очередь событий датчика; закрывается в `Drop` (выключить датчик, уничтожить очередь).
struct OpenSensorQueue {
    manager: NonNull<ASensorManager>,
    queue: NonNull<ASensorEventQueue>,
    sensor: NonNull<ndk_sys::ASensor>,
}

impl Drop for OpenSensorQueue {
    fn drop(&mut self) {
        // SAFETY: очередь и датчик получены от этого manager в этом же потоке и ещё не уничтожены.
        unsafe {
            ASensorEventQueue_disableSensor(self.queue.as_ptr(), self.sensor.as_ptr());
            ASensorManager_destroyEventQueue(self.manager.as_ptr(), self.queue.as_ptr());
        }
    }
}

type StartupResult = Result<(LooperHandle, SensorPlatformInfo), SensorSourceError>;

fn run_sensor_thread(
    spec: &SensorThreadSpec,
    stop_requested: &AtomicBool,
    mut on_event: impl FnMut(&ASensorEvent),
    report_startup: impl FnOnce(StartupResult),
) {
    let opened = open_sensor_queue(spec);
    let (open_queue, looper, platform_info) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            report_startup(Err(error));
            return;
        }
    };
    report_startup(Ok((looper, platform_info)));
    let mut batch: [ASensorEvent; EVENTS_PER_BATCH] = std::array::from_fn(|_| zeroed_event());
    let timeout_ms = c_int::try_from(POLL_TIMEOUT.as_millis()).unwrap_or(c_int::MAX);
    while !stop_requested.load(Ordering::Acquire) {
        // SAFETY: looper этого потока подготовлен в open_sensor_queue; выходные указатели не нужны.
        let ident = unsafe { ALooper_pollOnce(timeout_ms, null_mut(), null_mut(), null_mut()) };
        if ident != SENSOR_LOOPER_IDENT {
            // Таймаут, пробуждение для остановки или ошибка looper: проверяем флаг и ждём снова.
            continue;
        }
        loop {
            // SAFETY: буфер из EVENTS_PER_BATCH элементов; getEvents пишет не больше count.
            let received =
                unsafe { ASensorEventQueue_getEvents(open_queue.queue.as_ptr(), batch.as_mut_ptr(), batch.len()) };
            let Ok(count) = usize::try_from(received) else {
                break; // Отрицательное значение — ошибка очереди; ждём следующего пробуждения.
            };
            if count == 0 {
                break;
            }
            batch[..count].iter().for_each(&mut on_event);
        }
    }
    drop(open_queue);
}

fn open_sensor_queue(
    spec: &SensorThreadSpec,
) -> Result<(OpenSensorQueue, LooperHandle, SensorPlatformInfo), SensorSourceError> {
    let failure = |reason: String| SensorSourceError::PlatformFailure {
        sensor: spec.sensor_name,
        reason,
    };
    // SAFETY: готовим looper текущего (нового) потока; ALLOW_NON_CALLBACKS — мы опрашиваем
    // очередь по идентификатору, без колбэков.
    let looper = unsafe { ALooper_prepare(ALOOPER_PREPARE_ALLOW_NON_CALLBACKS as c_int) };
    let looper = NonNull::new(looper).ok_or_else(|| failure("ALooper_prepare вернул null".to_owned()))?;
    // SAFETY: looper действителен; лишняя ссылка — для ручки остановки (см. документацию модуля).
    unsafe { ALooper_acquire(looper.as_ptr()) };
    let looper_handle = LooperHandle(looper);
    // SAFETY: package_name — корректная C-строка, живёт весь вызов.
    let manager = unsafe { ASensorManager_getInstanceForPackage(spec.package_name.as_ptr()) };
    let manager = NonNull::new(manager).ok_or_else(|| failure("ASensorManager недоступен".to_owned()))?;
    let sensor = find_sensor(manager, &spec.selector).ok_or(SensorSourceError::SensorAbsent {
        sensor: spec.sensor_name,
    })?;
    let platform_info = read_platform_info(sensor);
    // SAFETY: manager и looper действительны; колбэка нет, данные не передаём.
    let queue = unsafe {
        ASensorManager_createEventQueue(manager.as_ptr(), looper.as_ptr(), SENSOR_LOOPER_IDENT, None, null_mut())
    };
    let queue = NonNull::new(queue).ok_or_else(|| failure("ASensorManager_createEventQueue вернул null".to_owned()))?;
    let open_queue = OpenSensorQueue { manager, queue, sensor };
    let (status, call_description) = enable_sensor(queue, sensor, spec.delivery);
    if status != 0 {
        // open_queue закроет очередь в Drop.
        return Err(failure(format!("{call_description} вернул {status}")));
    }
    Ok((open_queue, looper_handle, platform_info))
}

/// Включает датчик в очереди; возвращает код платформы и описание вызова для сообщения об ошибке.
fn enable_sensor(
    queue: NonNull<ASensorEventQueue>,
    sensor: NonNull<ASensor>,
    delivery: SensorDelivery,
) -> (c_int, String) {
    match delivery {
        SensorDelivery::Periodic(sampling_period) => {
            let period_us = i32::try_from(sampling_period.as_micros()).unwrap_or(i32::MAX);
            // SAFETY: очередь и датчик действительны и принадлежат одному manager.
            let status = unsafe {
                ASensorEventQueue_registerSensor(queue.as_ptr(), sensor.as_ptr(), period_us, STREAMING_BATCH_LATENCY_US)
            };
            (status, format!("ASensorEventQueue_registerSensor({period_us} мкс)"))
        }
        SensorDelivery::PlatformDefaultRate => {
            // SAFETY: очередь и датчик действительны и принадлежат одному manager.
            let status = unsafe { ASensorEventQueue_enableSensor(queue.as_ptr(), sensor.as_ptr()) };
            (status, "ASensorEventQueue_enableSensor".to_owned())
        }
    }
}

/// Ищет датчик у платформы по выбору; `None` — такого датчика нет.
fn find_sensor(manager: NonNull<ASensorManager>, selector: &SensorSelector) -> Option<NonNull<ASensor>> {
    match selector {
        SensorSelector::DefaultOfType(sensor_type) => {
            // SAFETY: manager действителен; тип датчика — константа ASENSOR_TYPE_*.
            let sensor = unsafe { ASensorManager_getDefaultSensor(manager.as_ptr(), *sensor_type) };
            NonNull::new(sensor.cast_mut())
        }
        SensorSelector::VendorStringType(wanted) => find_sensor_by_string_type(manager, wanted),
    }
}

/// Обходит список датчиков платформы и выбирает по строковому типу (правило — `sensor_choice`).
fn find_sensor_by_string_type(manager: NonNull<ASensorManager>, wanted: &CStr) -> Option<NonNull<ASensor>> {
    let mut list: ndk_sys::ASensorList = std::ptr::null();
    // SAFETY: manager действителен; список принадлежит manager и живёт, пока жив manager (NDK, sensor.h).
    let count = unsafe { ASensorManager_getSensorList(manager.as_ptr(), &mut list) };
    let count = usize::try_from(count).ok().filter(|_| !list.is_null())?;
    // SAFETY: getSensorList вернул list из count элементов-указателей на датчики.
    let sensors: &[ndk_sys::ASensorRef] = unsafe { std::slice::from_raw_parts(list, count) };
    let candidates: Vec<SensorCandidate> = sensors
        .iter()
        .map(|sensor| SensorCandidate {
            // SAFETY: указатель из списка действителен, пока жив manager.
            string_type: unsafe { owned_text(ASensor_getStringType(*sensor)) },
            // SAFETY: то же.
            is_wake_up: unsafe { ASensor_isWakeUpSensor(*sensor) },
        })
        .collect();
    let index = pick_by_string_type(&candidates, &wanted.to_string_lossy())?;
    NonNull::new(sensors[index].cast_mut())
}

/// Читает всё, что платформа сообщает о датчике, без пересчёта. Версии, максимального диапазона и
/// максимальной задержки в NDK нет — они помечены как недоступные.
fn read_platform_info(sensor: NonNull<ASensor>) -> SensorPlatformInfo {
    let sensor = sensor.as_ptr().cast_const();
    // SAFETY: sensor действителен (получен от manager этого потока); вызовы только читают свойства,
    // строки принадлежат платформе и копируются сразу.
    unsafe {
        SensorPlatformInfo {
            name: owned_text(ASensor_getName(sensor)),
            vendor: owned_text(ASensor_getVendor(sensor)),
            type_code: ASensor_getType(sensor),
            string_type: owned_text(ASensor_getStringType(sensor)),
            handle: Some(ASensor_getHandle(sensor)),
            is_wake_up: ASensor_isWakeUpSensor(sensor),
            version: PlatformValue::NotExposedByNdk,
            resolution: ASensor_getResolution(sensor),
            max_range: PlatformValue::NotExposedByNdk,
            min_delay_us: ASensor_getMinDelay(sensor),
            max_delay_us: PlatformValue::NotExposedByNdk,
            reporting_mode: SensorReportingMode::from_platform_code(ASensor_getReportingMode(sensor)),
            fifo_max_events: ASensor_getFifoMaxEventCount(sensor),
            fifo_reserved_events: ASensor_getFifoReservedEventCount(sensor),
        }
    }
}

/// Копирует C-строку платформы (`null` — пустая строка).
///
/// # Safety
/// `text` — `null` или указатель на строку с нулём в конце, действительную на время вызова.
unsafe fn owned_text(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: по условию функции строка действительна и завершена нулём.
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
}

fn zeroed_event() -> ASensorEvent {
    // SAFETY: ASensorEvent — POD-структура C (числа и объединения чисел); нули — допустимое значение.
    unsafe { std::mem::zeroed() }
}

/// Первые три компоненты показания (`data[0..3]`: вектор датчика по осям x, y, z).
pub fn event_vector(event: &ASensorEvent) -> [f32; 3] {
    // SAFETY: для гироскопа и акселерометра объединение хранит вектор из float в data[0..3]
    // (NDK sensor.h: union { float data[16]; ASensorVector vector; ... }).
    let data = unsafe { event.__bindgen_anon_1.__bindgen_anon_1.data };
    [data[0], data[1], data[2]]
}

/// Все 16 значений события «как есть». В NDK длина вектора не сообщается, поэтому сколько из них
/// осмысленно, знает вызывающий (по виду датчика); у датчиков производителя пишутся все.
pub fn event_values(event: &ASensorEvent) -> [f32; RAW_SENSOR_MAX_VALUES] {
    // SAFETY: объединение события хранит float data[16] (NDK sensor.h: union { float data[16]; ... });
    // для всех датчиков событие — 16 чисел, часть которых датчик не использует.
    unsafe { event.__bindgen_anon_1.__bindgen_anon_1.data }
}
