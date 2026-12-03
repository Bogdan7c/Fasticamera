//! Тесты параллельной сборки шейдеров в `shader_tools.rs`:
//! 1) бит-в-бит совпадение SPIR-V и порядка констант в `shader_blobs.rs` при 1 и 8 воркерах;
//! 2) честная ошибка при битом шейдере без записи неполного `shader_blobs.rs`;
//! 3) пустой каталог шейдеров собирается без ошибок.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение сообщает о провале"
)]

#[allow(dead_code, reason = "общий модуль build.rs: в этом тесте используется часть API")]
#[path = "../build_support/shader_tools.rs"]
mod shader_tools;

use std::path::{Path, PathBuf};
use std::{env, fs};

struct TempDir(PathBuf);

impl TempDir {
    fn new(suffix: &str) -> Self {
        let path = env::temp_dir().join(format!("fasticamera-shader-par-{}-{suffix}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo_toolchain_env() -> shader_tools::ToolchainEnvironment {
    let gradle = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/gradle.properties");
    shader_tools::read_environment(Some(&gradle))
}

#[test]
fn parallel_compilation_matches_sequential_bytes_and_order_bit_for_bit() {
    let root = TempDir::new("determinism");
    let shaders = root.path().join("shaders");
    let out_seq = root.path().join("out_seq");
    let out_par = root.path().join("out_par");
    for dir in [&shaders, &out_seq, &out_par] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(
        shaders.join("common_math.glsl"),
        "float add_bias(float x, float b) { return x + b; }\n",
    )
    .unwrap();

    // Намеренно разные имена (проверяем сортировку и независимость от порядка завершения потоков).
    let names = [
        "zeta.comp",
        "alpha.comp",
        "mu.comp",
        "beta.comp",
        "theta.comp",
        "gamma.comp",
        "delta.comp",
        "omega.comp",
    ];
    for (idx, name) in names.iter().enumerate() {
        let src = format!(
            "#version 450\n\
             #extension GL_GOOGLE_include_directive : require\n\
             layout(local_size_x = 1) in;\n\
             #include \"common_math.glsl\"\n\
             layout(set = 0, binding = 0) buffer Out {{ float value; }} out_buf;\n\
             void main() {{ out_buf.value = add_bias(float(gl_GlobalInvocationID.x), {idx}.0); }}\n"
        );
        fs::write(shaders.join(name), src).unwrap();
    }

    let env = repo_toolchain_env();
    shader_tools::compile_shader_directory_with_workers(&shaders, &[], &out_seq, &env, 1).unwrap();
    shader_tools::compile_shader_directory_with_workers(&shaders, &[], &out_par, &env, 8).unwrap();

    let blobs_seq = fs::read_to_string(out_seq.join(shader_tools::BLOBS_FILE_NAME)).unwrap();
    let blobs_par = fs::read_to_string(out_par.join(shader_tools::BLOBS_FILE_NAME)).unwrap();
    let seq_norm = blobs_seq.replace(&out_seq.display().to_string(), "<OUT>");
    let par_norm = blobs_par.replace(&out_par.display().to_string(), "<OUT>");
    assert_eq!(seq_norm, par_norm, "порядок или текст shader_blobs.rs разошлись");

    for name in names {
        let spv_name = format!("{name}.spv");
        let bytes_seq = fs::read(out_seq.join(&spv_name)).unwrap();
        let bytes_par = fs::read(out_par.join(&spv_name)).unwrap();
        assert!(!bytes_seq.is_empty(), "пустой SPIR-V у {name}");
        assert_eq!(bytes_seq, bytes_par, "SPIR-V разошёлся для {name}");
    }
}

#[test]
fn parallel_compilation_fails_with_shader_name_and_does_not_write_blobs_on_error() {
    let root = TempDir::new("error");
    let shaders = root.path().join("shaders");
    let out = root.path().join("out");
    fs::create_dir_all(&shaders).unwrap();
    fs::create_dir_all(&out).unwrap();

    for name in ["a_good.comp", "c_good.comp", "d_good.comp"] {
        fs::write(
            shaders.join(name),
            "#version 450\nlayout(local_size_x = 1) in;\nvoid main() {}\n",
        )
        .unwrap();
    }
    fs::write(
        shaders.join("b_broken.comp"),
        "#version 450\nlayout(local_size_x = 1) in;\nvoid main() { unknown_symbol(); }\n",
    )
    .unwrap();

    let env = repo_toolchain_env();
    let err = shader_tools::compile_shader_directory_with_workers(&shaders, &[], &out, &env, 4)
        .expect_err("сломанный шейдер обязан завалить сборку");
    assert!(err.contains("b_broken.comp"), "{err}");
    assert!(
        !out.join(shader_tools::BLOBS_FILE_NAME).exists(),
        "при ошибке shader_blobs.rs не должен появляться"
    );
}

#[test]
fn worker_count_caps_cpu_budget_and_handles_empty() {
    assert_eq!(shader_tools::shader_worker_count(16, 0), 0);
    assert_eq!(shader_tools::shader_worker_count(16, 94), 12);
    assert_eq!(shader_tools::shader_worker_count(16, 5), 5);
    assert_eq!(shader_tools::shader_worker_count(2, 10), 2);
    assert_eq!(shader_tools::shader_worker_count(0, 10), 1);
}

#[test]
fn empty_shader_directory_writes_header_only_blobs() {
    let root = TempDir::new("empty");
    let shaders = root.path().join("shaders");
    let out = root.path().join("out");
    fs::create_dir_all(&shaders).unwrap();
    fs::create_dir_all(&out).unwrap();

    let env = repo_toolchain_env();
    shader_tools::compile_shader_directory_with_workers(&shaders, &[], &out, &env, 4).unwrap();
    let blobs = fs::read_to_string(out.join(shader_tools::BLOBS_FILE_NAME)).unwrap();
    assert!(!blobs.contains("pub const "), "{blobs}");
}
