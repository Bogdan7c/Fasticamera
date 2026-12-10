//! Реализация [`SafStorageService`] через `dev.fasticamera.SafStorageBridge`.

use jni::objects::JValue;
use jni::{jni_sig, jni_str};
use shell_contract::commands::CommandOutcome;
use shell_contract::saf_storage::{
    PersistedSafTree, SafDirectoryProbe, SafPickAcceptance, SafPickRequest, SafStorageService, SafVolumeExpectation,
};

use super::platform_calls::PlatformCall;
use super::services::AndroidShellServices;
use super::still_jni::{call_platform, saf_storage_object};
use crate::saf_storage_wire::{parse_persisted_saf_trees, parse_saf_directory_probe};

impl SafStorageService for AndroidShellServices {
    /// Без условий приёма: любая папка.
    fn request_directory_tree(&self, request: &SafPickRequest) -> CommandOutcome {
        self.request_directory_tree_accepting(request, &SafPickAcceptance::any_directory())
    }

    fn request_directory_tree_accepting(
        &self,
        request: &SafPickRequest,
        acceptance: &SafPickAcceptance,
    ) -> CommandOutcome {
        if self.runtime().attached_platform().is_none() {
            return CommandOutcome::NotAttached;
        }
        self.runtime().calls().enqueue(PlatformCall::RequestSafDirectoryTree {
            request: request.clone(),
            acceptance: acceptance.clone(),
        })
    }

    fn inspect_directory_tree(&self, tree_uri: &str, expectation: SafVolumeExpectation) -> SafDirectoryProbe {
        let expect_usb = matches!(expectation, SafVolumeExpectation::RemovableUsb);
        let outcome = call_platform(self.runtime(), |env, platform| {
            let bridge = saf_storage_object(env, platform)?;
            let juri = env.new_string(tree_uri)?;
            let res = env
                .call_method(
                    &bridge,
                    jni_str!("inspectDirectoryTreeJson"),
                    jni_sig!("(Ljava/lang/String;Z)Ljava/lang/String;"),
                    &[JValue::Object(&juri), JValue::Bool(expect_usb)],
                )?
                .l()?;
            env.cast_local::<jni::objects::JString>(res)?.try_to_string(env)
        });
        match outcome {
            Ok(json) => parse_saf_directory_probe(&json),
            Err(err) => SafDirectoryProbe::Unavailable {
                reason: format!("{err:?}"),
            },
        }
    }

    fn list_persisted_trees(&self) -> Vec<PersistedSafTree> {
        let outcome = call_platform(self.runtime(), |env, platform| {
            let bridge = saf_storage_object(env, platform)?;
            let res = env
                .call_method(
                    &bridge,
                    jni_str!("listPersistedTreesJson"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            env.cast_local::<jni::objects::JString>(res)?.try_to_string(env)
        });
        outcome.map(|json| parse_persisted_saf_trees(&json)).unwrap_or_default()
    }

    /// Ставит отпускание права в очередь команд платформы (как запрос пикера): вызывающий — поток рендера,
    /// блокироваться на JNI он не должен. Отказ платформы придёт событием `PlatformCommandFailed(ReleaseSafGrant)`.
    fn release_persisted_grant(&self, tree_uri: &str) -> CommandOutcome {
        if self.runtime().attached_platform().is_none() {
            return CommandOutcome::NotAttached;
        }
        self.runtime().calls().enqueue(PlatformCall::ReleaseSafGrant {
            tree_uri: tree_uri.to_owned(),
        })
    }
}
