//! The library and the page of an open group: running games first, then groups,
//! then games, each by title, and a search that also finds the games inside
//! groups.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use leyen_ipc::RunningGameSnapshot;
use leyen_model::icons::{game_icon_path, group_icon_path};
use leyen_model::models::{Game, GameGroup, LibraryItem};
use leyen_model::tr;
use meridian_toolkit::prelude::*;

use crate::app::Message;
use crate::format;

/// How large a game's or a group's icon tile is in its row.
const ICON: f32 = 40.0;
/// How round the icon tile's corners are.
const ICON_RADIUS: f32 = 10.0;
/// The search field's key, for Ctrl+F to give it the keyboard.
pub const SEARCH: &str = "search";
/// Maximum width of a floating search pill over scrolled content.
const FLOATING_SEARCH_MAX_WIDTH: f32 = 420.0;

/// Configuration for [`floating_search_pill`].
pub struct FloatingSearch<'a> {
    pub text: &'a str,
    pub placeholder: String,
    pub field_key: &'static str,
    pub pill_key: &'static str,
    pub autofocus: bool,
    pub enabled: bool,
    pub on_escape: Option<Message>,
}

/// A search field built directly on a floating `Tier::Bar` glass pill (falling
/// back to a solid rimmed bar when App Glass is off), centered up to 420 px
/// wide over full-bleed scrolling page content.
pub fn floating_search_pill(
    spec: FloatingSearch<'_>,
    on_input: impl Fn(String) -> Message + 'static,
) -> View<Message> {
    let clear_size = meridian_toolkit::density_metrics().small_button;
    let has_text = spec.enabled && !spec.text.is_empty();
    let clear = has_text.then(|| {
        icon_button("edit-clear-symbolic", tr!("clear"))
            .on_toolbar()
            .focusable(false)
            .on_press(on_input(String::new()))
            .fade_scaled(Spring::QUICK, 0.75)
            .align(Align::End, Align::Center)
            .key("clear")
    });
    let field_right = if has_text { clear_size + 6.0 } else { 9.0 };
    let mut input = entry(spec.text)
        .placeholder(spec.placeholder)
        .role(Role::SearchInput)
        .on_input(on_input)
        .expand_width()
        .align(Align::Fill, Align::Center)
        .margin(Insets {
            left: 22.0,
            right: field_right,
            ..Insets::default()
        })
        .key(spec.field_key);
    if spec.autofocus {
        input = input.autofocus();
    }
    if !spec.enabled {
        input = input.enabled(false);
    }
    let content = overlay![
        icon("system-search-symbolic", 16.0)
            .opacity(meridian_toolkit::style::DIM)
            .align(Align::Start, Align::Center),
        input,
        ..clear,
    ];
    let mut bar = pill(
        content,
        Insets {
            left: 12.0,
            ..Insets::all(3.0)
        },
    )
    .expand_width()
    .clamp(FLOATING_SEARCH_MAX_WIDTH, FLOATING_SEARCH_MAX_WIDTH)
    .align(Align::Fill, Align::Center)
    .focus_within()
    .input_region()
    .key(spec.pill_key);
    if let Some(escape) = spec.on_escape {
        bar = bar.shortcut("Escape", escape);
    }
    if !spec.enabled {
        bar = bar.enabled(false);
    }
    // Full-width wrapper lets `Page::bottom_bar` expand across the page while
    // `clamp` centers the pill up to 420 px and shrinks cleanly on narrow widths.
    overlay![bar].expand_width().into()
}

/// Running games by the id of the game.
pub type Running = HashMap<String, RunningGameSnapshot>;

/// What a library shows, as the window last read it.
#[derive(Clone, Debug, Default)]
pub struct Shelf {
    pub items: Vec<LibraryItem>,
    /// Games and groups that have an icon file, by "game:<id>" and "group:<id>".
    pub icons: HashSet<String>,
}

impl Shelf {
    /// The game with this id and the group it is in.
    pub fn game(&self, game_id: &str) -> Option<(Game, Option<GameGroup>)> {
        self.items.iter().find_map(|item| match item {
            LibraryItem::Game(game) if game.id == game_id => Some((game.clone(), None)),
            LibraryItem::Group(group) => group
                .games
                .iter()
                .find(|game| game.id == game_id)
                .map(|game| (game.clone(), Some(group.clone()))),
            LibraryItem::Game(_) => None,
        })
    }

    pub fn group(&self, group_id: &str) -> Option<&GameGroup> {
        leyen_model::library::find_group(&self.items, group_id)
    }

    /// All groups sorted by title.
    pub fn groups(&self) -> Vec<&GameGroup> {
        let mut groups: Vec<&GameGroup> = self
            .items
            .iter()
            .filter_map(|item| match item {
                LibraryItem::Group(group) => Some(group),
                LibraryItem::Game(_) => None,
            })
            .collect();
        groups.sort_by(|left, right| title_order(&left.title, &right.title));
        groups
    }

    /// All currently running games (including those inside groups), sorted by title.
    fn running_games<'a>(&'a self, running: &Running) -> Vec<(&'a Game, Option<&'a str>)> {
        let mut games = Vec::new();
        for item in &self.items {
            match item {
                LibraryItem::Game(game) if running.contains_key(&game.id) => {
                    games.push((game, None));
                }
                LibraryItem::Group(group) => {
                    for game in &group.games {
                        if running.contains_key(&game.id) {
                            games.push((game, Some(group.title.as_str())));
                        }
                    }
                }
                LibraryItem::Game(_) => {}
            }
        }
        games.sort_by(|(left, _), (right, _)| title_order(&left.title, &right.title));
        games
    }

    /// Standalone games not currently running, sorted by title.
    fn idle_games<'a>(&'a self, running: &Running) -> Vec<&'a Game> {
        let mut games: Vec<&Game> = self
            .items
            .iter()
            .filter_map(|item| match item {
                LibraryItem::Game(game) if !running.contains_key(&game.id) => Some(game),
                _ => None,
            })
            .collect();
        games.sort_by(|left, right| title_order(&left.title, &right.title));
        games
    }

    /// Games matching `query`, including games inside groups (carrying their group title).
    pub fn search_games<'a>(
        &'a self,
        query: &str,
        running: &Running,
    ) -> Vec<(&'a Game, Option<&'a str>)> {
        let query = query.trim().to_lowercase();
        let mut found = Vec::new();
        for item in &self.items {
            match item {
                LibraryItem::Game(game) => {
                    if query.is_empty() || game.title.to_lowercase().contains(&query) {
                        found.push((game, None));
                    }
                }
                LibraryItem::Group(group) => {
                    let group_matches = group.title.to_lowercase().contains(&query);
                    for game in &group.games {
                        if group_matches || game.title.to_lowercase().contains(&query) {
                            found.push((game, Some(group.title.as_str())));
                        }
                    }
                }
            }
        }
        found.sort_by(|(left, _), (right, _)| {
            running
                .contains_key(&right.id)
                .cmp(&running.contains_key(&left.id))
                .then_with(|| title_order(&left.title, &right.title))
        });
        found
    }
}

/// A group's games: running ones first, then by title.
pub fn group_order<'a>(group: &'a GameGroup, running: &Running) -> Vec<&'a Game> {
    let mut games: Vec<&Game> = group.games.iter().collect();
    games.sort_by(|left, right| {
        running
            .contains_key(&right.id)
            .cmp(&running.contains_key(&left.id))
            .then_with(|| title_order(&left.title, &right.title))
    });
    games
}

fn title_order(left: &str, right: &str) -> Ordering {
    left.to_lowercase().cmp(&right.to_lowercase())
}

/// A game's or a group's icon: its picture once it has one, or a centered
/// symbolic glyph inside a soft rounded tile so every row shares the same visual weight.
pub fn library_icon(path: std::path::PathBuf, has_file: bool, fallback: &str) -> View<Message> {
    if has_file {
        picture(path)
            .radius(ICON_RADIUS)
            .min_size(ICON, ICON)
            .max_width(ICON)
            .hidden_from_access()
    } else {
        overlay![
            icon(fallback, 20.0)
                .opacity(meridian_toolkit::style::DIM)
                .align(Align::Center, Align::Center)
        ]
        .min_size(ICON, ICON)
        .max_width(ICON)
        .radius(ICON_RADIUS)
        .background(Paint::Foreground(0.06))
        .hidden_from_access()
        .into()
    }
}

/// What a game's row says under its title.
fn game_status(
    game: &Game,
    group_title: Option<&str>,
    running: Option<&RunningGameSnapshot>,
) -> String {
    let mut parts = Vec::new();
    if let Some(group_title) = group_title {
        parts.push(group_title.to_string());
    }
    if let Some(playtime) = format::playtime(game.playtime_seconds) {
        parts.push(playtime);
    }
    if let Some(snapshot) = running {
        parts.push(format::running_for(snapshot.started_at_epoch_seconds));
    } else if let Some(last) = format::last_played(game.last_played_epoch_seconds) {
        parts.push(last);
    } else if parts.is_empty() || (group_title.is_some() && parts.len() == 1) {
        parts.push(tr!("never-played"));
    }
    parts.join(" · ")
}

fn game_context_menu(game_id: String, game_dir: String, is_running: bool) -> View<Message> {
    let play = if is_running {
        MenuItem::new(tr!("stop-game"), Message::Play(game_id.clone())).destructive()
    } else {
        MenuItem::new(tr!("launch-game"), Message::Play(game_id.clone()))
    };
    let primary = vec![
        play,
        MenuItem::new(tr!("edit-game"), Message::EditGame(game_id.clone())),
    ];
    let mut tools = vec![MenuItem::new(
        tr!("view-game-logs"),
        Message::ShowLogs(Some(game_id.clone())),
    )];
    if !game_dir.trim().is_empty() {
        tools.push(MenuItem::new(
            tr!("open-game-folder"),
            Message::OpenFolder(game_dir),
        ));
    }
    let danger = vec![
        MenuItem::new(tr!("delete-game"), Message::Delete(game_id))
            .destructive()
            .enabled(!is_running),
    ];
    menu([primary, tools, danger])
}

fn group_context_menu(group_id: String, prefix_path: String, has_running: bool) -> View<Message> {
    let mut primary = vec![
        MenuItem::new(tr!("open-group"), Message::OpenGroup(group_id.clone())),
        MenuItem::new(tr!("edit-group"), Message::EditGroup(group_id.clone())),
    ];
    if !prefix_path.trim().is_empty() {
        primary.push(MenuItem::new(
            tr!("open-prefix-folder"),
            Message::OpenFolder(prefix_path),
        ));
    }
    let danger = vec![
        MenuItem::new(tr!("delete-group"), Message::Delete(group_id))
            .destructive()
            .enabled(!has_running),
    ];
    menu([primary, danger])
}

pub fn game_row(
    shelf: &Shelf,
    game: &Game,
    group_title: Option<&str>,
    running: &Running,
) -> View<Message> {
    let snapshot = running.get(&game.id);
    let is_running = snapshot.is_some();
    let (play_icon, play_name) = if is_running {
        ("media-playback-stop-symbolic", tr!("stop-game"))
    } else {
        ("media-playback-start-symbolic", tr!("launch-game"))
    };
    let play = icon_button(play_icon, play_name).on_press(Message::Play(game.id.clone()));
    let play = if is_running {
        play.destructive()
    } else {
        play.flat()
    };
    let row = list_row(game.title.clone())
        .subtitle(game_status(game, group_title, snapshot))
        .ellipsize()
        .prefix(library_icon(
            game_icon_path(&game.id),
            shelf.icons.contains(&format!("game:{}", game.id)),
            "input-gaming-symbolic",
        ));
    let row = if is_running {
        row.suffix(badge(tr!("running"), BadgeKind::Accent))
    } else {
        row
    };
    let menu_id = game.id.clone();
    let menu_dir = game.game_dir.clone();
    row.suffix(
        icon_button("document-edit-symbolic", tr!("edit-game"))
            .flat()
            .on_press(Message::EditGame(game.id.clone())),
    )
    .suffix(play)
    .on_press(Message::Play(game.id.clone()))
    .context_menu(move || game_context_menu(menu_id.clone(), menu_dir.clone(), is_running))
    .key(("game", game.id.clone()))
    .into()
}

fn group_row(shelf: &Shelf, group: &GameGroup, running: &Running) -> View<Message> {
    let count = u32::try_from(group.games.len()).unwrap_or(u32::MAX);
    let started: Vec<u64> = group
        .games
        .iter()
        .filter_map(|game| running.get(&game.id))
        .map(|snapshot| snapshot.started_at_epoch_seconds)
        .collect();
    let subtitle = if group.games.is_empty() {
        tr!("no-games")
    } else {
        let mut parts = vec![tr!("games-count", count = count)];
        if let Some(first) = started.iter().min() {
            parts.push(format::running_for(*first));
        } else {
            let newest = group
                .games
                .iter()
                .map(|game| game.last_played_epoch_seconds)
                .max()
                .unwrap_or(0);
            if let Some(last) = format::last_played(newest) {
                parts.push(last);
            }
        }
        parts.join(" · ")
    };
    let has_running = !started.is_empty();
    let row = list_row(group.title.clone())
        .subtitle(subtitle)
        .ellipsize()
        .prefix(library_icon(
            group_icon_path(&group.id),
            shelf.icons.contains(&format!("group:{}", group.id)),
            "folder-symbolic",
        ));
    let row = if !has_running {
        row
    } else {
        let running_count = u32::try_from(started.len()).unwrap_or(u32::MAX);
        row.suffix(badge(
            tr!("group-running-badge", count = running_count),
            BadgeKind::Accent,
        ))
    };
    let menu_id = group.id.clone();
    let menu_prefix = group.defaults.prefix_path.clone();
    row.suffix(icon("go-next-symbolic", 16.0).hidden_from_access())
        .on_press(Message::OpenGroup(group.id.clone()))
        .context_menu(move || group_context_menu(menu_id.clone(), menu_prefix.clone(), has_running))
        .key(("group", group.id.clone()))
        .into()
}

/// The banner over the library while umu-launcher or winetricks downloads.
pub fn runtime_banner(umu_ready: bool, winetricks_ready: bool) -> Option<View<Message>> {
    let text = match (umu_ready, winetricks_ready) {
        (true, true) => return None,
        (false, false) => tr!("banner-downloading-both"),
        (false, true) => tr!("banner-downloading-umu"),
        (true, false) => tr!("banner-downloading-winetricks"),
    };
    Some(
        banner(text)
            .clamp(652.0, 652.0)
            .align(Align::Fill, Align::Center)
            .margin(Insets::xy(16.0, 6.0))
            .key("runtime-banner")
            .into(),
    )
}

/// The library's page: grouped sections (or a centered empty state), optional
/// pinned runtime banner, and a collapsible floating bottom search pill.
pub fn library_page(
    shelf: &Shelf,
    loaded: bool,
    search_open: bool,
    search: &str,
    running: &Running,
    banner: Option<View<Message>>,
) -> Page<Message> {
    let page = if !loaded {
        Page::new(column(Vec::<View<Message>>::new())).under_toolbar()
    } else if shelf.items.is_empty() {
        Page::new(
            empty_state("input-gaming-symbolic", tr!("empty-library-title"))
                .description(tr!("empty-library-description"))
                .action(tr!("add-game"), Message::AddGame),
        )
        .under_toolbar()
    } else if !search.trim().is_empty() {
        let matches = shelf.search_games(search, running);
        if matches.is_empty() {
            Page::new(
                empty_state("edit-find-symbolic", tr!("no-results-title"))
                    .description(tr!("no-results-library"))
                    .action(tr!("clear-search"), Message::ClearSearch),
            )
            .under_toolbar()
        } else {
            let rows: Vec<View<Message>> = matches
                .into_iter()
                .map(|(game, group_title)| game_row(shelf, game, group_title, running))
                .collect();
            Page::scrolled(sections([View::from(
                card_list(rows).animated().key("search-results"),
            )]))
        }
    } else {
        let running_games = shelf.running_games(running);
        let groups = shelf.groups();
        let idle_games = shelf.idle_games(running);
        let multiple_sections = usize::from(!running_games.is_empty())
            + usize::from(!groups.is_empty())
            + usize::from(!idle_games.is_empty())
            > 1;

        let mut parts: Vec<View<Message>> = Vec::new();
        if !running_games.is_empty() {
            let rows: Vec<View<Message>> = running_games
                .into_iter()
                .map(|(game, group_title)| game_row(shelf, game, group_title, running))
                .collect();
            parts.push(
                section(tr!("running"))
                    .content(card_list(rows).animated())
                    .key("sec-running")
                    .into(),
            );
        }
        if !groups.is_empty() {
            let rows: Vec<View<Message>> = groups
                .into_iter()
                .map(|group| group_row(shelf, group, running))
                .collect();
            let block: View<Message> = if multiple_sections {
                section(tr!("section-groups"))
                    .content(card_list(rows).animated())
                    .key("sec-groups")
                    .into()
            } else {
                card_list(rows).animated().key("sec-groups").into()
            };
            parts.push(block);
        }
        if !idle_games.is_empty() {
            let rows: Vec<View<Message>> = idle_games
                .into_iter()
                .map(|game| game_row(shelf, game, None, running))
                .collect();
            let block: View<Message> = if multiple_sections {
                section(tr!("section-games"))
                    .content(card_list(rows).animated())
                    .key("sec-games")
                    .into()
            } else {
                card_list(rows).animated().key("sec-games").into()
            };
            parts.push(block);
        }
        Page::scrolled(sections(parts))
    };

    let bottom_search = (search_open && !shelf.items.is_empty()).then(|| {
        floating_search_pill(
            FloatingSearch {
                text: search,
                placeholder: tr!("search-games-placeholder"),
                field_key: SEARCH,
                pill_key: "library-search-pill",
                autofocus: true,
                enabled: true,
                on_escape: None,
            },
            Message::Search,
        )
    });
    let page = page
        .key("library")
        .when_some(banner, Page::pinned)
        .when_some(bottom_search, Page::bottom_bar);
    let page = if !shelf.items.is_empty() {
        page.action(
            icon_button("system-search-symbolic", tr!("search-games"))
                .active(search_open)
                .on_press(Message::ToggleSearch),
        )
    } else {
        page
    };
    page.action(icon_button("folder-new-symbolic", tr!("add-group")).on_press(Message::AddGroup))
        .action(icon_button("list-add-symbolic", tr!("add-game")).on_press(Message::AddGame))
}

/// The page of an open group: its games, or a centered empty state.
pub fn group_page(shelf: &Shelf, group: &GameGroup, running: &Running) -> Page<Message> {
    let games = group_order(group, running);
    let count = u32::try_from(games.len()).unwrap_or(u32::MAX);
    let subtitle = if games.is_empty() {
        tr!("no-games")
    } else {
        tr!("games-count", count = count)
    };
    let page = if games.is_empty() {
        Page::new(
            empty_state("folder-symbolic", tr!("empty-group-title"))
                .description(tr!("empty-group-description"))
                .action(tr!("add-game"), Message::AddGame),
        )
    } else {
        Page::scrolled(sections([View::from(
            card_list(
                games
                    .into_iter()
                    .map(|game| game_row(shelf, game, None, running))
                    .collect::<Vec<_>>(),
            )
            .animated(),
        )]))
    };
    page.key(("group", group.id.clone()))
        .title(group.title.clone())
        .subtitle(subtitle)
        .action(
            icon_button("document-edit-symbolic", tr!("edit-group"))
                .on_press(Message::EditGroup(group.id.clone())),
        )
        .action(icon_button("list-add-symbolic", tr!("add-game")).on_press(Message::AddGame))
}

#[cfg(test)]
mod tests;
