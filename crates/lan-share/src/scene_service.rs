//! Служба сцен: список, файлы с докачкой, удаление.
//!
//! Маршруты (`GET`, если не сказано иное):
//! - `/v1/info` — кто мы и можно ли сейчас отдавать файлы;
//! - `/v1/scenes` — список сцен;
//! - `/v1/scenes/{id}/files/{name}` — файл целиком или отрезок (`Range`);
//! - `DELETE /v1/scenes/{id}` — удаление.
//!
//! Правило «идёт съёмка — тела файлов ждут» принадлежит этой службе (`RecordingGatedBody`),
//! а не серверу. Служба ничего не знает о путях и дисках: всё идёт через порт `SceneShelf`.

use std::sync::Arc;

use crate::body::BodySource;
use crate::error_code::ErrorCode;
use crate::file_body::FileBody;
use crate::names::is_plain_name;
use crate::protocol::{PROTOCOL_VERSION, SERVICE_NAME};
use crate::range::RangeOutcome;
use crate::recording_gate::RecordingGatedBody;
use crate::reply::{BodyLength, Reply};
use crate::request::{Method, Request};
use crate::scene_wire::{InfoBody, RemovedBody, SceneBody, ScenesBody};
use crate::service::LanService;
use crate::shelf::{SceneShelf, ShelfFile, ShelfReadiness};
use crate::shelf_errors::{list_error_reply, open_file_error_reply, remove_scene_error_reply, storage_failure_reply};
use crate::status::Status;

/// Кто мы: поля ответа `/v1/info`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareIdentity {
    /// Имя пакета приложения.
    pub package: String,
    /// Производитель и модель телефона.
    pub device: String,
}

/// Служба раздачи сцен.
pub struct SceneFilesService {
    shelf: Arc<dyn SceneShelf>,
    identity: ShareIdentity,
}

impl SceneFilesService {
    /// Служба над полкой `shelf`.
    pub fn new(shelf: Arc<dyn SceneShelf>, identity: ShareIdentity) -> Self {
        Self { shelf, identity }
    }

    fn info(&self) -> Reply {
        let scene_files = match self.shelf.readiness() {
            ShelfReadiness::Ready => "ready",
            ShelfReadiness::WaitingForRecording => "waiting_for_recording",
        };
        Reply::json(
            Status::Ok,
            &InfoBody {
                service: SERVICE_NAME,
                protocol: PROTOCOL_VERSION,
                package: &self.identity.package,
                device: &self.identity.device,
                scene_files,
            },
        )
    }

    fn scenes(&self) -> Reply {
        let mut scenes = match self.shelf.scenes() {
            Ok(scenes) => scenes,
            Err(error) => return list_error_reply(error),
        };
        // Порядок по id — часть протокола; не полагаемся на порядок обхода каталога.
        scenes.sort_by(|left, right| left.id.cmp(&right.id));
        let body = ScenesBody {
            scenes: scenes.into_iter().map(SceneBody::from_shelf).collect(),
        };
        Reply::json(Status::Ok, &body)
    }

    fn remove_scene(&self, scene: &str) -> Reply {
        if !is_plain_name(scene) {
            return Reply::error(ErrorCode::InvalidName, "недопустимое имя сцены");
        }
        match self.shelf.remove_scene(scene) {
            Ok(removed) => Reply::json(
                Status::Ok,
                &RemovedBody {
                    removed_bytes: removed.bytes,
                },
            ),
            Err(error) => remove_scene_error_reply(error),
        }
    }

    fn scene_file(&self, request: &Request, scene: &str, file: &str) -> Reply {
        if !is_plain_name(scene) || !is_plain_name(file) {
            return Reply::error(ErrorCode::InvalidName, "недопустимое имя сцены или файла");
        }
        let opened = match self.shelf.open_file(scene, file) {
            Ok(opened) => opened,
            Err(error) => return open_file_error_reply(error),
        };
        let total = opened.bytes;
        match request.range().resolve(total) {
            RangeOutcome::Whole => self.file_reply(Status::Ok, opened, 0, total, None),
            RangeOutcome::Partial { first, last } => {
                let content_range = format!("bytes {first}-{last}/{total}");
                self.file_reply(
                    Status::PartialContent,
                    opened,
                    first,
                    last - first + 1,
                    Some(content_range),
                )
            }
            RangeOutcome::NotSatisfiable => Reply::error(
                ErrorCode::RangeNotSatisfiable,
                "запрошенный отрезок за пределами файла или записан неподдерживаемым способом",
            )
            .with_header("Content-Range", &format!("bytes */{total}")),
        }
    }

    /// Ответ с телом-файлом: отрезок `length` байт со смещения `first`, под заслонкой «идёт съёмка».
    fn file_reply(
        &self,
        status: Status,
        opened: ShelfFile,
        first: u64,
        length: u64,
        content_range: Option<String>,
    ) -> Reply {
        let file_body = match FileBody::from_range(opened.file, first, length) {
            Ok(body) => body,
            Err(error) => return storage_failure_reply(&error),
        };
        let gated: Box<dyn BodySource> =
            Box::new(RecordingGatedBody::new(Arc::clone(&self.shelf), Box::new(file_body)));
        let mut reply = Reply::new(status, BodyLength::Exact(length), gated)
            .with_header("Content-Type", "application/octet-stream")
            .with_header("Accept-Ranges", "bytes");
        if let Some(value) = content_range {
            reply = reply.with_header("Content-Range", &value);
        }
        reply
    }
}

/// Ответ 405 с перечнем разрешённого.
fn method_not_allowed(allowed: &str) -> Reply {
    Reply::error(ErrorCode::MethodNotAllowed, "для этого пути метод не поддерживается").with_header("Allow", allowed)
}

impl LanService for SceneFilesService {
    fn respond(&self, request: &Request) -> Option<Reply> {
        let segments: Vec<&str> = request.segments().iter().map(String::as_str).collect();
        let is_get = request.method() == &Method::Get;
        let is_delete = request.method() == &Method::Delete;
        match segments.as_slice() {
            ["v1", "info"] => Some(if is_get { self.info() } else { method_not_allowed("GET") }),
            ["v1", "scenes"] => Some(if is_get {
                self.scenes()
            } else {
                method_not_allowed("GET")
            }),
            ["v1", "scenes", scene] => Some(if is_delete {
                self.remove_scene(scene)
            } else {
                method_not_allowed("DELETE")
            }),
            ["v1", "scenes", scene, "files", file] => Some(if is_get {
                self.scene_file(request, scene, file)
            } else {
                method_not_allowed("GET")
            }),
            _ => None,
        }
    }
}
