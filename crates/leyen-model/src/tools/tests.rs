#[test]
fn empty_command_is_not_available() {
    assert!(!super::command_available(""));
}
