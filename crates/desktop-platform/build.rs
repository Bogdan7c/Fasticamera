//! Ревизия настольной сборки для заголовка «чёрного ящика»: по ней журнал прогона находит код, который его писал.
//! На телефоне ревизию передаёт `scripts/apk-build.sh`; настольную сборку запускают обычным `cargo`.

use std::process::Command;

fn main() {
    // Новый коммит или изменение индекса — повод спросить ревизию заново.
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/index");
    let revision = git_revision().unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=FASTICAMERA_DESKTOP_REVISION={revision}");
}

/// Короткий хеш `HEAD`, с пометкой `-dirty` при незакоммиченных правках; `None` — не репозиторий или нет git.
fn git_revision() -> Option<String> {
    let head = git(&["rev-parse", "--short=12", "HEAD"])?;
    let changes = git(&["status", "--porcelain", "--untracked-files=no"])?;
    let suffix = if changes.is_empty() { "" } else { "-dirty" };
    Some(format!("{head}{suffix}"))
}

fn git(arguments: &[&str]) -> Option<String> {
    let output = Command::new("git").args(arguments).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok().map(|text| text.trim().to_owned())
}
