use super::*;

const GPU_ONLY_USAGE: u64 = tags::USAGE_GPU_SAMPLED_IMAGE;
const GPU_AND_CPU_USAGE: u64 = tags::USAGE_GPU_SAMPLED_IMAGE | tags::USAGE_CPU_READ_RARELY;

#[test]
fn usage_follows_config_and_probe_for_every_combination() {
    // (настройка, проба взведена) -> ожидаемый usage.
    let cases = [
        (RawReaderCpuAccess::GpuOnly, false, GPU_ONLY_USAGE),
        (RawReaderCpuAccess::GpuOnly, true, GPU_AND_CPU_USAGE),
        (RawReaderCpuAccess::GpuAndCpuRead, false, GPU_AND_CPU_USAGE),
        (RawReaderCpuAccess::GpuAndCpuRead, true, GPU_AND_CPU_USAGE),
    ];
    for (cpu_access, probe_armed, expected) in cases {
        assert_eq!(
            reader_usage(cpu_access, probe_armed),
            expected,
            "{cpu_access:?}, проба взведена: {probe_armed}"
        );
    }
}

#[test]
fn default_is_gpu_only_so_ordinary_builds_never_ask_for_cpu_access() {
    assert_eq!(RawReaderCpuAccess::default(), RawReaderCpuAccess::GpuOnly);
}

#[test]
fn serde_names_are_snake_case_and_unknown_name_is_rejected() {
    let gpu_only: RawReaderCpuAccess = serde_json::from_str(r#""gpu_only""#).expect("gpu_only");
    let with_cpu: RawReaderCpuAccess = serde_json::from_str(r#""gpu_and_cpu_read""#).expect("gpu_and_cpu_read");
    assert_eq!(gpu_only, RawReaderCpuAccess::GpuOnly);
    assert_eq!(with_cpu, RawReaderCpuAccess::GpuAndCpuRead);
    assert!(serde_json::from_str::<RawReaderCpuAccess>(r#""cpu_only""#).is_err());
}
