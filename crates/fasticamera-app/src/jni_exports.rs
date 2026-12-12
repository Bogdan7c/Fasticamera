//! Вход JNI библиотеки: `JNI_OnLoad` и методы `dev.fasticamera.NativeBridge`
//! (Kotlin: `android/app/.../NativeBridge.kt`).
//!
//! Все нативные методы регистрируются явно через `RegisterNatives` в `JNI_OnLoad`, без поиска
//! символов `Java_*` по имени в рантайме (требование сессии 02): и методы `NativeBridge`
//! (здесь), и методы оболочки `ShellBridge` (`android_shell::android::register_natives`).
//! Сигнатуры сверяет макрос `native_method!` при компиляции; ошибка регистрации — громкая:
//! `JNI_OnLoad` вернёт `JNI_ERR`, и `System.loadLibrary` бросит исключение.

use std::ffi::c_void;

use jni::errors::{LogErrorAndDefault, ThrowRuntimeExAndDefault};
use jni::objects::{JClass, JString};
use jni::sys::{JNI_ERR, JNI_VERSION_1_6, jint, jlong};
use jni::{Env, JavaVM, NativeMethod, jni_str, native_method};

use android_shell::package_name::PackageName;

use crate::app_directory::AppDirectory;

use crate::jni_boundary::run_guarded;
use crate::logging::{LogPriority, emit_unfiltered};
use crate::result_line::emit_result_line;
use crate::runtime::{InitReport, process_runtime};
use crate::scenario::{DispatchOutcome, dispatch};
use crate::shell_wiring;
use crate::video_recording::encoder_output_packets::{EncoderOutputWire, process_encoder_output_intake};
use crate::video_recording::system_mp4_packets::{SystemMp4PacketWire, process_intake};

const NATIVE_BRIDGE_CLASS: &jni::strings::JNIStr = jni_str!("dev/fasticamera/NativeBridge");

const NATIVE_BRIDGE_METHODS: &[NativeMethod] = &[
    native_method! {
        static fn initialize(config_json: JString, package_name: JString, app_directory: JString) -> JString,
        error_policy = ThrowRuntimeExAndDefault,
    },
    native_method! {
        static fn run_scenario(name: JString) -> JString,
        error_policy = ThrowRuntimeExAndDefault,
    },
    // Горячий путь потоков записи Kotlin: ошибка JNI здесь НЕ бросает исключение (оно попало бы в `catch` потока слива
    // и оборвало бы запись файла): журнал только наблюдает, политика лишь логирует и возвращает пустое значение.
    native_method! {
        static fn journal_muxer_packet(
            track_code: jint,
            raw_pts_us: jlong,
            file_pts_us: jlong,
            size_bytes: jint,
            key_frame: bool,
            outcome_code: jint,
            forced_step_us: jlong,
            lock_wait_ns: jlong,
            write_start_ns: jlong,
            write_ns: jlong,
            buffered_before_start: bool
        ),
        error_policy = LogErrorAndDefault,
    },
    // Слив кодера Kotlin, после `releaseOutputBuffer`; политика ошибок та же: журнал только наблюдает.
    native_method! {
        static fn journal_encoder_output(
            backend_code: jint,
            write_mode_code: jint,
            raw_pts_us: jlong,
            dequeued_ns: jlong,
            dequeue_wait_ns: jlong,
            busy_ns: jlong,
            release_ns: jlong,
            handoff_wait_ns: jlong,
            queue_depth: jint
        ),
        error_policy = LogErrorAndDefault,
    },
];

/// Точка входа JVM при `System.loadLibrary("fasticamera")`.
#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(vm: *mut jni::sys::JavaVM, _reserved: *mut c_void) -> jint {
    // SAFETY: указатель JavaVM передаёт сама JVM; он действителен всё время жизни процесса.
    // from_raw запоминает JavaVM как процессный singleton (нужен потокам оболочки).
    let vm = unsafe { JavaVM::from_raw(vm) };
    let registered = run_guarded(|| vm.attach_current_thread(register_all_natives));
    match registered {
        Ok(Ok(())) => JNI_VERSION_1_6,
        Ok(Err(error)) => {
            // Логирование ещё не установлено (оно ставится в initialize) — пишем мимо фильтра.
            emit_unfiltered(
                LogPriority::Fatal,
                format!("JNI_OnLoad: регистрация нативных методов не удалась: {error}"),
            );
            JNI_ERR
        }
        Err(panic) => {
            emit_unfiltered(LogPriority::Fatal, format!("JNI_OnLoad: паника: {}", panic.log_text()));
            JNI_ERR
        }
    }
}

fn register_all_natives(env: &mut Env<'_>) -> jni::errors::Result<()> {
    let class = env.find_class(NATIVE_BRIDGE_CLASS)?;
    // SAFETY: методы построены native_method!, сигнатуры сверены при компиляции с Rust-функциями
    // ниже; класс — тот, для которого они объявлены.
    unsafe { env.register_native_methods(&class, NATIVE_BRIDGE_METHODS)? };
    android_shell::android::register_natives(env)
}

/// `external fun initialize(configJson: String, packageName: String, appDirectory: String): String` — JSON
/// `InitReport`. Принимает конфиг, имя пакета процесса и папку приложения, ставит логирование, затем оболочку и
/// маршрутизатор событий. Имя пакета нужно оболочке для датчиков с первого кадра (решение 106), поэтому приходит
/// здесь, а не при подключении Activity. Папка приложения (`filesDir`) нужна хранилищу пресетов вида (решение 99)
/// ДО старта рендера: начальный вид действует с первого кадра.
fn initialize<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    config_json: JString<'local>,
    package_name: JString<'local>,
    app_directory: JString<'local>,
) -> jni::errors::Result<JString<'local>> {
    let config_json = config_json.try_to_string(env)?;
    let package_name = package_name.try_to_string(env)?;
    let app_directory = app_directory.try_to_string(env)?;
    let report = run_guarded(|| initialize_runtime_and_shell(&config_json, package_name, app_directory))
        .unwrap_or_else(|panic| InitReport::Failed {
            error: panic.log_text(),
        });
    // InitReport — enum из строк, сериализация не падает; запасной JSON — на невозможный сбой.
    let json = serde_json::to_string(&report)
        .unwrap_or_else(|_| r#"{"status":"failed","error":"init_report_serialization"}"#.to_owned());
    env.new_string(json)
}

fn initialize_runtime_and_shell(config_json: &str, package_name: String, app_directory: String) -> InitReport {
    let report = process_runtime().initialize(config_json);
    if matches!(report, InitReport::Failed { .. }) {
        return report;
    }
    let Some(config) = process_runtime().config() else {
        return InitReport::Failed {
            error: "конфиг не сохранён после успешного initialize".to_owned(),
        };
    };
    let package_name = match PackageName::new(package_name) {
        Ok(name) => name,
        Err(error) => {
            return InitReport::Failed {
                error: format!("имя пакета не годится: {error}"),
            };
        }
    };
    // Каталог проверяется различимой ошибкой, а не первой неудачной записью пресетов: его нет — запуск отвергнут.
    let app_directory = match AppDirectory::new(app_directory) {
        Ok(directory) => directory,
        Err(error) => {
            return InitReport::Failed {
                error: format!("папка приложения не годится: {error}"),
            };
        }
    };
    // Повторный initialize (новая Activity в том же процессе) не ставит оболочку второй раз.
    match shell_wiring::ensure_installed(config, package_name, &app_directory) {
        Ok(()) => report,
        Err(error) => InitReport::Failed {
            error: format!("оболочка не установлена: {error}"),
        },
    }
}

/// `external fun runScenario(name: String): String` — JSON итога (мгновенный сценарий) или
/// `{"status":"started"}` (наблюдающий: итог придёт строкой `FASTICAMERA_RESULT` позже).
fn run_scenario<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    name: JString<'local>,
) -> jni::errors::Result<JString<'local>> {
    let name = name.try_to_string(env)?;
    let json = match dispatch(&name, process_runtime().config(), shell_wiring::start_observing) {
        DispatchOutcome::Finished(report) => emit_result_line(&report),
        DispatchOutcome::Started { scenario } => {
            serde_json::json!({"scenario": scenario, "status": "started"}).to_string()
        }
    };
    env.new_string(json)
}

/// `external fun journalMuxerPacket(trackCode: Int, rawPtsUs: Long, filePtsUs: Long, sizeBytes: Int, keyFrame: Boolean,
/// outcomeCode: Int, forcedStepUs: Long, lockWaitNs: Long, writeStartNs: Long, writeNs: Long,
/// bufferedBeforeStart: Boolean)` — запись журнала о пакете системного MP4 (`backend = system_mp4`) и, если слой
/// «Speed & Encoder» включён, времена его записи в файл (`muxer_write`). Зовётся потоками записи Kotlin ВНЕ замка
/// записи, ~100 раз в секунду: без замков и аллокаций, паника не выходит за границу (`run_guarded`). Таблица кодов,
/// стражи «нет» и разбор — `video_recording::system_mp4_packets`.
#[expect(
    clippy::too_many_arguments,
    reason = "число параметров задано JNI-сигнатурой `NativeBridge.journalMuxerPacket` (11 чисел пакета + env + класс); \
              объединить их нельзя без объекта на каждый вызов"
)]
fn journal_muxer_packet<'local>(
    _env: &mut Env<'local>,
    _class: JClass<'local>,
    track_code: jint,
    raw_pts_us: jlong,
    file_pts_us: jlong,
    size_bytes: jint,
    key_frame: bool,
    outcome_code: jint,
    forced_step_us: jlong,
    lock_wait_ns: jlong,
    write_start_ns: jlong,
    write_ns: jlong,
    buffered_before_start: bool,
) -> jni::errors::Result<()> {
    let wire = SystemMp4PacketWire {
        track_code,
        raw_pts_us,
        file_pts_us,
        size_bytes,
        key_frame,
        outcome_code,
        forced_step_us,
        lock_wait_ns,
        write_start_ns,
        write_ns,
        buffered_before_start,
    };
    // Паника (её место уже записал хук паник) журнал только наблюдающий: запись файла она не должна задеть.
    if let Err(panic) = run_guarded(|| process_intake().deliver(process_runtime().journal_sink(), wire)) {
        emit_unfiltered(
            LogPriority::Error,
            format!("journalMuxerPacket: паника: {}", panic.log_text()),
        );
    }
    Ok(())
}

/// `external fun journalEncoderOutput(backendCode: Int, writeModeCode: Int, rawPtsUs: Long, dequeuedNs: Long,
/// dequeueWaitNs: Long, busyNs: Long, releaseNs: Long, handoffWaitNs: Long, queueDepth: Int)` — запись `encoder_output`
/// слоя «Speed & Encoder»: пакет выдан кодером. Зовётся потоком слива Kotlin ПОСЛЕ `releaseOutputBuffer` и только на
/// уровне журнала «пакеты и времена»; без замков и аллокаций, паника не выходит за границу. Коды, стражи и разбор —
/// `video_recording::encoder_output_packets`.
#[expect(
    clippy::too_many_arguments,
    reason = "число параметров задано JNI-сигнатурой `NativeBridge.journalEncoderOutput` (9 чисел пакета + env + класс); \
              объединить их нельзя без объекта на каждый вызов"
)]
fn journal_encoder_output<'local>(
    _env: &mut Env<'local>,
    _class: JClass<'local>,
    backend_code: jint,
    write_mode_code: jint,
    raw_pts_us: jlong,
    dequeued_ns: jlong,
    dequeue_wait_ns: jlong,
    busy_ns: jlong,
    release_ns: jlong,
    handoff_wait_ns: jlong,
    queue_depth: jint,
) -> jni::errors::Result<()> {
    let wire = EncoderOutputWire {
        backend_code,
        write_mode_code,
        raw_pts_us,
        dequeued_ns,
        dequeue_wait_ns,
        busy_ns,
        release_ns,
        handoff_wait_ns,
        queue_depth,
    };
    if let Err(panic) = run_guarded(|| process_encoder_output_intake().deliver(process_runtime().journal_sink(), wire))
    {
        emit_unfiltered(
            LogPriority::Error,
            format!("journalEncoderOutput: паника: {}", panic.log_text()),
        );
    }
    Ok(())
}
