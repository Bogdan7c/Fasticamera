use super::*;

#[test]
fn default_config_is_valid() {
    let cfg = ViewfinderFrontPassConfig::default();
    assert_eq!(cfg.validate(), Ok(()));
    assert_eq!(cfg.workgroup_size, WorkgroupSizeConfig { x: 32, y: 4 });
}
