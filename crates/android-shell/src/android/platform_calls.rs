//! Поток команд Rust → Kotlin (`dev.fasticamera.ShellPlatform`).
//!
//! Команды (вибрация, запрос разрешения, галерея, «не гасить экран») принимаются из любого
//! потока Rust без ожидания: они кладутся в ограниченную очередь, а выполняет их один поток,
//! навсегда подключённый к JVM. Так рендер и экран камеры никогда не ждут binder-вызовы
//! вибромотора (инвариант 4 README). Переполнение очереди — `Backpressure` со счётчиком.
//!
//! Kotlin-методы не принимают решений: вибромотор вызывается сразу, а операции с окном и
//! Activity Kotlin сам переносит на главный поток и при отказе сообщает
//! `ShellBridge.nativePlatformCommandFailed(код, причина)`.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread;

use jni::objects::{JObject, JValue};
use jni::{Env, JavaVM, jni_sig, jni_str};
use shell_contract::commands::{CommandOutcome, PlatformCommand, PlatformCommandFailure, ScreenWake};
use shell_contract::operator_prompt::OperatorPrompt;
use shell_contract::saf_storage::{SafPickAcceptance, SafPickRequest, SafVolumeExpectation};
use shell_contract::text_input::TextRequest;
use shell_contract::video_recorder::ForegroundMicUsage;

use super::runtime::ShellRuntime;
use crate::command_codes::prompt_kind_code;
use crate::haptic_plan::HapticRealization;
use crate::text_input_wire::encode_text_request;

/// Ёмкость локального кадра JNI на одну команду (массивы волны + строки исключения).
const LOCAL_FRAME_CAPACITY: usize = 16;

/// Команда платформе.
#[derive(Debug, Clone, PartialEq)]
pub enum PlatformCall {
    RequestCameraPermission,
    PlayHaptic(HapticRealization),
    OpenSystemGallery,
    SetKeepScreenOn(ScreenWake),
    ShowOperatorPrompt(OperatorPrompt),
    ClearOperatorPrompt,
    /// Звук затвора снимка (`ShellPlatform.playShutterSound`).
    PlayShutterSound,
    /// Диалог ввода текста (`ShellPlatform.requestText`).
    RequestText(TextRequest),
    /// Запрос разрешения микрофона (только проба 06a, `ShellPlatform.requestAudioPermission`).
    RequestAudioPermission,
    /// Звук старта видеозаписи (`ShellPlatform.playVideoStartSound`).
    PlayVideoStartSound,
    /// Звук окончания видеозаписи (`ShellPlatform.playVideoStopSound`).
    PlayVideoStopSound,
    /// Запуск `VideoRecordingForegroundService`.
    StartVideoForegroundService(ForegroundMicUsage),
    /// Остановка `VideoRecordingForegroundService`.
    StopVideoForegroundService,
    /// Выбор папки / USB OTG через системный SAF пикер (`ShellPlatform.requestSafDirectoryTree`).
    RequestSafDirectoryTree {
        request: SafPickRequest,
        /// Условия приёма выбранного каталога: исполняет `SafStorageBridge.kt` до постоянного разрешения.
        acceptance: SafPickAcceptance,
    },
    /// Отпустить постоянное право SAF на каталог (`ShellPlatform.releaseSafGrant`). Строка, а не разобранный URI:
    /// право нужно отпустить и у адреса, который экран не смог разобрать.
    ReleaseSafGrant {
        tree_uri: String,
    },
}

impl PlatformCall {
    fn command(&self) -> PlatformCommand {
        match self {
            PlatformCall::RequestCameraPermission => PlatformCommand::RequestCameraPermission,
            PlatformCall::PlayHaptic(_) => PlatformCommand::PlayHaptic,
            PlatformCall::OpenSystemGallery => PlatformCommand::OpenSystemGallery,
            PlatformCall::SetKeepScreenOn(_) => PlatformCommand::KeepScreenOn,
            PlatformCall::ShowOperatorPrompt(_) => PlatformCommand::ShowOperatorPrompt,
            PlatformCall::ClearOperatorPrompt => PlatformCommand::ClearOperatorPrompt,
            PlatformCall::PlayShutterSound => PlatformCommand::PlayShutterSound,
            PlatformCall::RequestText(_) => PlatformCommand::RequestTextInput,
            PlatformCall::RequestAudioPermission => PlatformCommand::RequestAudioPermission,
            PlatformCall::PlayVideoStartSound => PlatformCommand::PlayVideoStartSound,
            PlatformCall::PlayVideoStopSound => PlatformCommand::PlayVideoStopSound,
            PlatformCall::StartVideoForegroundService(_) => PlatformCommand::StartVideoForegroundService,
            PlatformCall::StopVideoForegroundService => PlatformCommand::StopVideoForegroundService,
            PlatformCall::RequestSafDirectoryTree { .. } => PlatformCommand::RequestSafDirectoryTree,
            PlatformCall::ReleaseSafGrant { .. } => PlatformCommand::ReleaseSafGrant,
        }
    }
}

/// Отправляющая сторона очереди команд.
#[derive(Debug, Clone)]
pub struct PlatformCallSender {
    channel: SyncSender<PlatformCall>,
}

impl PlatformCallSender {
    /// Ставит команду в очередь, не блокируясь.
    pub fn enqueue(&self, call: PlatformCall) -> CommandOutcome {
        match self.channel.try_send(call) {
            Ok(()) => CommandOutcome::Queued,
            Err(TrySendError::Full(call)) => {
                tracing::warn!(target: "fasticamera::shell", command = ?call.command(), "очередь команд полна, команда отброшена");
                CommandOutcome::Backpressure
            }
            // Поток команд не запустился или упал — выполнять некому.
            Err(TrySendError::Disconnected(_)) => CommandOutcome::NotAttached,
        }
    }
}

/// Создаёт очередь команд; поток запускается отдельно, когда готова оболочка.
pub fn platform_call_channel(capacity: usize) -> (PlatformCallSender, Receiver<PlatformCall>) {
    let (channel, receiver) = sync_channel(capacity);
    (PlatformCallSender { channel }, receiver)
}

/// Запускает поток команд (на весь процесс).
pub fn start_platform_call_thread(
    vm: JavaVM,
    runtime: Arc<ShellRuntime>,
    calls: Receiver<PlatformCall>,
) -> std::io::Result<()> {
    thread::Builder::new()
        .name("fasticamera-platform".to_owned())
        .spawn(move || {
            // attach_current_thread — постоянное подключение (отключится само при выходе потока).
            let outcome = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
                for call in calls.iter() {
                    execute_call(env, &runtime, call);
                }
                Ok(())
            });
            if let Err(error) = outcome {
                tracing::error!(target: "fasticamera::shell", %error, "поток команд не подключился к JVM");
            }
        })
        .map(|_detached| ())
}

fn execute_call(env: &mut Env<'_>, runtime: &ShellRuntime, call: PlatformCall) {
    let command = call.command();
    let Some(platform) = runtime.attached_platform() else {
        // Activity ушла между постановкой и выполнением — выполнять некому, это не отказ платформы.
        tracing::debug!(target: "fasticamera::shell", ?command, "команда пропущена: Activity не подключена");
        return;
    };
    let result = env.with_local_frame(LOCAL_FRAME_CAPACITY, |env| -> jni::errors::Result<()> {
        invoke(env, platform.object(), &call)
    });
    if let Err(error) = result {
        let reason = describe_failure(env, &error);
        runtime.report_platform_failure(PlatformCommandFailure { command, reason });
    }
}

/// Вызов Kotlin-метода, соответствующего команде.
fn invoke(env: &mut Env<'_>, platform: &JObject<'_>, call: &PlatformCall) -> jni::errors::Result<()> {
    match call {
        PlatformCall::RequestCameraPermission => {
            env.call_method(platform, jni_str!("requestCameraPermission"), jni_sig!("()V"), &[])?;
        }
        PlatformCall::OpenSystemGallery => {
            env.call_method(platform, jni_str!("openSystemGallery"), jni_sig!("()V"), &[])?;
        }
        PlatformCall::SetKeepScreenOn(wake) => {
            let keep_on = matches!(wake, ScreenWake::KeepOn);
            env.call_method(
                platform,
                jni_str!("setKeepScreenOn"),
                jni_sig!("(Z)V"),
                &[JValue::Bool(keep_on)],
            )?;
        }
        PlatformCall::PlayHaptic(realization) => play_haptic(env, platform, realization)?,
        PlatformCall::ShowOperatorPrompt(prompt) => show_operator_prompt(env, platform, prompt)?,
        PlatformCall::ClearOperatorPrompt => {
            env.call_method(platform, jni_str!("clearOperatorPrompt"), jni_sig!("()V"), &[])?;
        }
        PlatformCall::PlayShutterSound => {
            env.call_method(platform, jni_str!("playShutterSound"), jni_sig!("()V"), &[])?;
        }
        PlatformCall::RequestText(request) => request_text(env, platform, request)?,
        PlatformCall::RequestAudioPermission => {
            env.call_method(platform, jni_str!("requestAudioPermission"), jni_sig!("()V"), &[])?;
        }
        PlatformCall::PlayVideoStartSound => {
            env.call_method(platform, jni_str!("playVideoStartSound"), jni_sig!("()V"), &[])?;
        }
        PlatformCall::PlayVideoStopSound => {
            env.call_method(platform, jni_str!("playVideoStopSound"), jni_sig!("()V"), &[])?;
        }
        PlatformCall::StartVideoForegroundService(mic) => {
            let include_mic = matches!(mic, ForegroundMicUsage::CameraAndMicrophone);
            env.call_method(
                platform,
                jni_str!("startVideoForegroundService"),
                jni_sig!("(Z)V"),
                &[JValue::Bool(include_mic)],
            )?;
        }
        PlatformCall::StopVideoForegroundService => {
            env.call_method(platform, jni_str!("stopVideoForegroundService"), jni_sig!("()V"), &[])?;
        }
        PlatformCall::RequestSafDirectoryTree { request, acceptance } => {
            request_saf_directory_tree(env, platform, request, acceptance)?
        }
        PlatformCall::ReleaseSafGrant { tree_uri } => release_saf_grant(env, platform, tree_uri)?,
    }
    Ok(())
}

/// `ShellPlatform.showOperatorPrompt(headline: String, detail: String, kind: Int)`: тексты уходят в Java
/// строками JNI (`new_string` кодирует Rust UTF-8 в modified UTF-8 JVM), вид — числом по таблице кодов.
fn show_operator_prompt(env: &mut Env<'_>, platform: &JObject<'_>, prompt: &OperatorPrompt) -> jni::errors::Result<()> {
    let headline = env.new_string(prompt.headline())?;
    let detail = env.new_string(prompt.detail())?;
    env.call_method(
        platform,
        jni_str!("showOperatorPrompt"),
        jni_sig!("(Ljava/lang/String;Ljava/lang/String;I)V"),
        &[
            JValue::Object(&headline),
            JValue::Object(&detail),
            JValue::Int(prompt_kind_code(prompt.kind())),
        ],
    )?;
    Ok(())
}

/// `ShellPlatform.requestText(id: Long, purpose: Int, initialText: String, maxChars: Int)`: номер запроса уходит
/// теми же 64 битами, назначение — числом по таблице кодов, начальный текст — строкой JNI.
fn request_text(env: &mut Env<'_>, platform: &JObject<'_>, request: &TextRequest) -> jni::errors::Result<()> {
    let wire = encode_text_request(request);
    let initial_text = env.new_string(&wire.initial_text)?;
    env.call_method(
        platform,
        jni_str!("requestText"),
        jni_sig!("(JILjava/lang/String;I)V"),
        &[
            JValue::Long(wire.id),
            JValue::Int(wire.purpose_code),
            JValue::Object(&initial_text),
            JValue::Int(wire.max_chars),
        ],
    )?;
    Ok(())
}

fn play_haptic(env: &mut Env<'_>, platform: &JObject<'_>, realization: &HapticRealization) -> jni::errors::Result<()> {
    match realization {
        HapticRealization::Primitive { primitive, scale } => {
            env.call_method(
                platform,
                jni_str!("playPrimitive"),
                jni_sig!("(IF)V"),
                &[JValue::Int(primitive.android_code()), JValue::Float(*scale)],
            )?;
        }
        HapticRealization::PredefinedEffect(effect) => {
            env.call_method(
                platform,
                jni_str!("playPredefinedEffect"),
                jni_sig!("(I)V"),
                &[JValue::Int(effect.android_code())],
            )?;
        }
        HapticRealization::Waveform(steps) => {
            let timings: Vec<i64> = steps.iter().map(|step| i64::from(step.duration_ms)).collect();
            let amplitudes: Vec<i32> = steps.iter().map(|step| i32::from(step.amplitude)).collect();
            let timings_array = env.new_long_array(timings.len())?;
            timings_array.set_region(env, 0, &timings)?;
            let amplitudes_array = env.new_int_array(amplitudes.len())?;
            amplitudes_array.set_region(env, 0, &amplitudes)?;
            env.call_method(
                platform,
                jni_str!("playWaveform"),
                jni_sig!("([J[I)V"),
                &[JValue::Object(&timings_array), JValue::Object(&amplitudes_array)],
            )?;
        }
    }
    Ok(())
}

/// `ShellPlatform.requestSafDirectoryTree(id: Long, initialTreeUri: String?, expectRemovableUsb: Boolean)`.
///
/// Условия приёма сведены к одному флагу «нужен съёмный USB»: уборки постоянных прав на стороне Kotlin больше нет,
/// лишние права отпускает Rust точечно командой [`PlatformCall::ReleaseSafGrant`].
fn request_saf_directory_tree(
    env: &mut Env<'_>,
    platform: &JObject<'_>,
    request: &SafPickRequest,
    acceptance: &SafPickAcceptance,
) -> jni::errors::Result<()> {
    let initial = optional_jstring(env, request.initial_tree_uri.as_deref())?;
    let expect_removable_usb = matches!(acceptance.volume, SafVolumeExpectation::RemovableUsb);
    env.call_method(
        platform,
        jni_str!("requestSafDirectoryTree"),
        jni_sig!("(JLjava/lang/String;Z)V"),
        &[
            JValue::Long(request.id.0 as i64),
            JValue::Object(&initial),
            JValue::Bool(expect_removable_usb),
        ],
    )?;
    Ok(())
}

/// `ShellPlatform.releaseSafGrant(treeUri: String)`: отпускает постоянное право ровно этого каталога.
fn release_saf_grant(env: &mut Env<'_>, platform: &JObject<'_>, tree_uri: &str) -> jni::errors::Result<()> {
    let tree = env.new_string(tree_uri)?;
    env.call_method(
        platform,
        jni_str!("releaseSafGrant"),
        jni_sig!("(Ljava/lang/String;)V"),
        &[JValue::Object(&tree)],
    )?;
    Ok(())
}

/// Необязательная строка для JNI: `None` → Java `null`.
fn optional_jstring<'local>(env: &mut Env<'local>, text: Option<&str>) -> jni::errors::Result<JObject<'local>> {
    match text {
        Some(text) => Ok(env.new_string(text)?.into()),
        None => Ok(JObject::null()),
    }
}

/// Текст отказа: для исключения Java — его описание (исключение при этом снимается),
/// иначе — текст ошибки JNI.
pub(super) fn describe_failure(env: &mut Env<'_>, error: &jni::errors::Error) -> String {
    if env.exception_check() {
        // exception_catch снимает исключение и превращает его в ошибку с текстом.
        return match env.exception_catch() {
            Err(caught) => caught.to_string(),
            Ok(()) => error.to_string(),
        };
    }
    error.to_string()
}
