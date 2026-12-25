use super::{game_icon_path, group_icon_path};

#[test]
fn managed_icon_paths_use_hicolor_app_directory() {
    let game_path = game_icon_path("game-1");
    let group_path = group_icon_path("group-1");
    let game_rendered = game_path.to_string_lossy();
    let group_rendered = group_path.to_string_lossy();

    assert!(game_rendered.contains(".local/share/icons/hicolor/256x256/apps"));
    assert!(group_rendered.contains(".local/share/icons/hicolor/256x256/apps"));
    assert!(game_rendered.ends_with("io.github.sachesi.leyen.game-game-1.png"));
    assert!(group_rendered.ends_with("io.github.sachesi.leyen.group-group-1.png"));
}
