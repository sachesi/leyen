//! Global menu bar definition for the main window, published over
//! `meridian-app-menu-v1` and folded into the window menu when no panel host
//! is active.

use leyen_model::tr;
use meridian_toolkit::{MenuItem, TopMenu};

use super::{Leyen, Message, Screen};

pub(super) fn app_menu_preferences() -> MenuItem<Message> {
    MenuItem::new(tr!("preferences"), Message::ShowPreferences).shortcut("<Control>comma")
}

pub(super) fn build(app: &Leyen) -> Vec<TopMenu<Message>> {
    vec![library_menu(app), window_menu(app)]
}

fn running_label(app: &Leyen) -> String {
    if app.running.is_empty() {
        tr!("running-games")
    } else {
        tr!("running-games-count", count = app.running.len())
    }
}

fn window_items(app: &Leyen) -> Vec<MenuItem<Message>> {
    vec![
        MenuItem::new(running_label(app), Message::ShowRunning)
            .shortcut("<Control>r")
            .mnemonic('R'),
        MenuItem::new(tr!("logs"), Message::ShowLogs(None))
            .shortcut("<Control>l")
            .mnemonic('L'),
    ]
}

fn library_menu(app: &Leyen) -> TopMenu<Message> {
    let primary = match app.screens.last() {
        Some(Screen::Game(form)) => vec![
            MenuItem::new(tr!("save"), Message::Save)
                .shortcut("<Control>s")
                .mnemonic('S')
                .enabled(form.can_submit()),
        ],
        Some(Screen::GroupForm(form)) => vec![
            MenuItem::new(tr!("save"), Message::Save)
                .shortcut("<Control>s")
                .mnemonic('S')
                .enabled(form.can_submit()),
        ],
        screen => {
            let can_add = app.on_library_or_group();
            let mut items = vec![
                MenuItem::new(tr!("add-game"), Message::AddGame)
                    .shortcut("<Control>n")
                    .mnemonic('G')
                    .enabled(can_add),
                MenuItem::new(tr!("add-group"), Message::AddGroup)
                    .shortcut("<Control><Shift>n")
                    .mnemonic('R')
                    .enabled(can_add),
            ];
            if let Some(Screen::Group(id)) = screen {
                items.push(
                    MenuItem::new(tr!("edit-group"), Message::EditGroup(id.clone())).mnemonic('E'),
                );
            }
            items
        }
    };

    let can_search = !app.shelf.items.is_empty() && app.on_library_or_group();
    let search_active = app.screens.is_empty() && app.search_open;
    let search = vec![
        MenuItem::new(tr!("search-games"), Message::FocusSearch)
            .checked(search_active)
            .shortcut("<Control>f")
            .mnemonic('F')
            .enabled(can_search),
        MenuItem::new(tr!("clear-search"), Message::ClearSearch)
            .shortcut("Escape")
            .mnemonic('C')
            .enabled(search_active),
    ];

    TopMenu::new(tr!("section-library"), [primary, search]).mnemonic('L')
}

fn window_menu(app: &Leyen) -> TopMenu<Message> {
    TopMenu::new(tr!("menu-window"), [window_items(app)]).mnemonic('W')
}

#[cfg(test)]
mod tests;
