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

pub fn game_row(
    shelf: &Shelf,
    game: &Game,
    group_title: Option<&str>,
    running: &Running,
) -> View<Message> {
    let snapshot = running.get(&game.id);
    let (play_icon, play_name) = if snapshot.is_some() {
        ("media-playback-stop-symbolic", tr!("stop-game"))
    } else {
        ("media-playback-start-symbolic", tr!("launch-game"))
    };
    let play = icon_button(play_icon, play_name).on_press(Message::Play(game.id.clone()));
    let play = if snapshot.is_some() {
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
    let row = if snapshot.is_some() {
        row.suffix(badge(tr!("running"), BadgeKind::Accent))
    } else {
        row
    };
    row.suffix(
        icon_button("document-edit-symbolic", tr!("edit-game"))
            .flat()
            .on_press(Message::EditGame(game.id.clone())),
    )
    .suffix(play)
    .on_press(Message::Play(game.id.clone()))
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
    let row = list_row(group.title.clone())
        .subtitle(subtitle)
        .ellipsize()
        .prefix(library_icon(
            group_icon_path(&group.id),
            shelf.icons.contains(&format!("group:{}", group.id)),
            "folder-symbolic",
        ));
    let row = if started.is_empty() {
        row
    } else {
        let running_count = u32::try_from(started.len()).unwrap_or(u32::MAX);
        row.suffix(badge(
            tr!("group-running-badge", count = running_count),
            BadgeKind::Accent,
        ))
    };
    row.suffix(icon("go-next-symbolic", 16.0).hidden_from_access())
        .on_press(Message::OpenGroup(group.id.clone()))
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
    Some(banner(text).key("runtime-banner").into())
}

/// The library's page: optional collapsible search bar, then grouped sections,
/// or an empty state.
pub fn library_page(
    shelf: &Shelf,
    loaded: bool,
    search_open: bool,
    search: &str,
    running: &Running,
    banner: Option<View<Message>>,
) -> Page<Message> {
    let mut parts: Vec<View<Message>> = Vec::new();
    if let Some(banner) = banner {
        parts.push(banner);
    }
    if !loaded {
        parts.push(column(Vec::<View<Message>>::new()).into());
    } else if shelf.items.is_empty() {
        parts.push(
            empty_state("input-gaming-symbolic", tr!("empty-library-title"))
                .description(tr!("empty-library-description"))
                .action(tr!("add-game"), Message::AddGame)
                .into(),
        );
    } else if !search.trim().is_empty() {
        let matches = shelf.search_games(search, running);
        if matches.is_empty() {
            parts.push(
                empty_state("edit-find-symbolic", tr!("no-results-title"))
                    .description(tr!("no-results-library"))
                    .action(tr!("clear-search"), Message::ClearSearch)
                    .into(),
            );
        } else {
            let rows: Vec<View<Message>> = matches
                .into_iter()
                .map(|(game, group_title)| game_row(shelf, game, group_title, running))
                .collect();
            parts.push(card_list(rows).animated().key("search-results").into());
        }
    } else {
        let running_games = shelf.running_games(running);
        let groups = shelf.groups();
        let idle_games = shelf.idle_games(running);
        let multiple_sections = usize::from(!running_games.is_empty())
            + usize::from(!groups.is_empty())
            + usize::from(!idle_games.is_empty())
            > 1;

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
    }

    let pinned_search = search_bar(
        search_open && !shelf.items.is_empty(),
        search_entry(search, tr!("search-games-placeholder"), Message::Search)
            .autofocus()
            .key(SEARCH),
    );
    let page = Page::scrolled(sections(parts)).pinned(pinned_search);
    let page = if !shelf.items.is_empty() {
        page.action(
            icon_button("system-search-symbolic", tr!("search-games"))
                .on_press(Message::ToggleSearch),
        )
    } else {
        page
    };
    page.action(icon_button("folder-new-symbolic", tr!("add-group")).on_press(Message::AddGroup))
        .action(icon_button("list-add-symbolic", tr!("add-game")).on_press(Message::AddGame))
}

/// The page of an open group: its games, or an empty state.
pub fn group_page(shelf: &Shelf, group: &GameGroup, running: &Running) -> Page<Message> {
    let games = group_order(group, running);
    let count = u32::try_from(games.len()).unwrap_or(u32::MAX);
    let subtitle = if games.is_empty() {
        tr!("no-games")
    } else {
        tr!("games-count", count = count)
    };
    let shown: View<Message> = if games.is_empty() {
        empty_state("folder-symbolic", tr!("empty-group-title"))
            .description(tr!("empty-group-description"))
            .action(tr!("add-game"), Message::AddGame)
            .into()
    } else {
        card_list(
            games
                .into_iter()
                .map(|game| game_row(shelf, game, None, running))
                .collect::<Vec<_>>(),
        )
        .animated()
        .into()
    };
    Page::scrolled(sections([shown]))
        .title(group.title.clone())
        .subtitle(subtitle)
        .action(
            icon_button("document-edit-symbolic", tr!("edit-group"))
                .on_press(Message::EditGroup(group.id.clone())),
        )
        .action(icon_button("list-add-symbolic", tr!("add-game")).on_press(Message::AddGame))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: &str, title: &str) -> Game {
        Game {
            id: id.to_string(),
            title: title.to_string(),
            ..Game::default()
        }
    }

    fn shelf() -> Shelf {
        Shelf {
            items: vec![
                LibraryItem::Game(game("b", "beta")),
                LibraryItem::Group(GameGroup {
                    id: "g".to_string(),
                    title: "Valve".to_string(),
                    games: vec![game("h", "Half-Life"), game("p", "Portal")],
                    ..GameGroup::default()
                }),
                LibraryItem::Game(game("a", "Alpha")),
            ],
            icons: HashSet::new(),
        }
    }

    fn titles(found: &[(&Game, Option<&str>)]) -> Vec<String> {
        found.iter().map(|(game, _)| game.title.clone()).collect()
    }

    #[test]
    fn running_games_are_separated_from_idle_games() {
        let shelf = shelf();
        assert_eq!(
            shelf
                .idle_games(&Running::new())
                .iter()
                .map(|g| g.title.as_str())
                .collect::<Vec<_>>(),
            ["Alpha", "beta"]
        );
        let mut running = Running::new();
        running.insert(
            "b".to_string(),
            RunningGameSnapshot {
                game_id: "b".to_string(),
                leyen_id: String::new(),
                pid: 1,
                started_at_epoch_seconds: 0,
                tracked_pid_count: 1,
            },
        );
        assert_eq!(titles(&shelf.running_games(&running)), ["beta"]);
        assert_eq!(
            shelf
                .idle_games(&running)
                .iter()
                .map(|g| g.title.as_str())
                .collect::<Vec<_>>(),
            ["Alpha"]
        );
    }

    #[test]
    fn a_search_finds_games_inside_groups_and_by_the_group_title() {
        let shelf = shelf();
        let found = shelf.search_games("portal", &Running::new());
        assert_eq!(titles(&found), ["Portal"]);
        assert_eq!(found[0].1, Some("Valve"));
        assert_eq!(
            titles(&shelf.search_games("VALVE", &Running::new())),
            ["Half-Life", "Portal"]
        );
        assert!(shelf.search_games("nothing", &Running::new()).is_empty());
    }
}
