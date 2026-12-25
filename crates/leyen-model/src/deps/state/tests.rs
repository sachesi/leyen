use super::*;
use std::collections::BTreeMap;

#[test]
fn missing_version_field_parses_as_one() {
    let state: PrefixDependencyState = toml::from_str("").unwrap();
    assert_eq!(state.version, 1);
}

#[test]
fn finds_reverse_dependency_links() {
    let state = PrefixDependencyState {
        version: DEP_STATE_VERSION,
        installed: BTreeMap::from([
            (
                "base".to_string(),
                InstalledDependency {
                    dependencies: Vec::new(),
                    ..InstalledDependency::default()
                },
            ),
            (
                "child".to_string(),
                InstalledDependency {
                    dependencies: vec!["base".to_string()],
                    ..InstalledDependency::default()
                },
            ),
        ]),
    };

    assert_eq!(
        find_installed_dependents(&state, "base"),
        vec!["child".to_string()]
    );
}

#[test]
fn a_provided_font_installed_again_keeps_its_provider() {
    let stub = InstalledDependency::default();
    let reinstalled = InstalledDependency {
        touched_existing_files: true,
        ..InstalledDependency::default()
    };
    let state = PrefixDependencyState {
        version: DEP_STATE_VERSION,
        installed: BTreeMap::from([
            ("allfonts".to_string(), InstalledDependency::default()),
            ("arial32".to_string(), reinstalled),
            ("tahoma32".to_string(), stub),
        ]),
    };

    assert_eq!(
        find_installed_dependents(&state, "allfonts"),
        vec!["arial32".to_string()]
    );
}

#[test]
fn merge_unique_strings_deduplicates_and_sorts() {
    let existing = vec!["b".to_string(), "a".to_string(), "b".to_string()];
    let additional = vec!["c".to_string(), "a".to_string()];
    assert_eq!(
        merge_unique_strings(&existing, &additional),
        vec!["a".to_string(), "b".to_string(), "c".to_string()]
    );
    assert!(merge_unique_strings(&[], &[]).is_empty());
}
