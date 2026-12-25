use super::*;

#[test]
fn winetricks_verb_maps_catalog_spellings() {
    assert_eq!(winetricks_verb("vcredist2019"), "vcrun2019");
    assert_eq!(winetricks_verb("cnc-ddraw"), "cnc_ddraw");
    assert_eq!(winetricks_verb("arialb32"), "arial");
    assert_eq!(winetricks_verb("d3dcompiler_47"), "d3dcompiler_47");
    match get_dep_steps("vcredist2019").first().map(|s| &s.action) {
        Some(DepStepAction::RunWinetricks { verb }) => assert_eq!(verb, "vcrun2019"),
        other => panic!("unexpected step: {}", other.is_some()),
    }
}
