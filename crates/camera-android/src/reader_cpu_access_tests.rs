use super::*;

const GPU_ONLY_USAGE: u64 = tags::USAGE_GPU_SAMPLED_IMAGE;
const GPU_AND_CPU_USAGE: u64 = tags::USAGE_GPU_SAMPLED_IMAGE | tags::USAGE_CPU_READ_RARELY;

#[test]
fn usage_follows_the_stream_decision_and_the_probe_for_every_combination() {
    // (проба взведена, решение потока) -> ожидаемый usage.
    let cases = [
        (false, CpuRead::Disabled, GPU_ONLY_USAGE),
        (false, CpuRead::Enabled, GPU_AND_CPU_USAGE),
        (true, CpuRead::Disabled, GPU_AND_CPU_USAGE),
        (true, CpuRead::Enabled, GPU_AND_CPU_USAGE),
    ];
    for (probe_armed, decision, expected) in cases {
        assert_eq!(
            reader_usage_for_stream(probe_armed, decision),
            expected,
            "проба взведена: {probe_armed}, решение потока: {decision:?}"
        );
    }
}

#[test]
fn a_stream_that_does_not_ask_and_no_probe_keep_the_reader_gpu_only_as_before_the_scene_existed() {
    assert_eq!(
        reader_usage_for_stream(false, CpuRead::default()),
        GPU_ONLY_USAGE,
        "по умолчанию (тумблер выключен) reader — только GPU, ни флага, ни лишней памяти"
    );
}
