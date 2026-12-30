//! The app: the library and the pages pushed over it, the preferences, the log
//! and running games windows, and what the daemon tells of them.

mod handlers;
mod menu_bar;

use std::collections::HashSet;

use leyen_ipc::{PrefixProgram, RunningGameSnapshot, RuntimeReadiness};
use leyen_model::library::generate_unique_leyen_id;
use leyen_model::models::LibraryItem;
use leyen_model::tools::mangohud_available;
use leyen_model::tr;
use meridian_toolkit::prelude::*;

use crate::daemon::{self, DaemonEvent, off_loop};
use crate::dependencies::{self, Dep, Dependencies, Work};
use crate::desktop::{
    desktop_entry_exists, remove_game_desktop_entries, remove_game_desktop_entry,
};
use crate::error::WindowError;
use crate::form::{Edit, Field, FolderEdit};
use crate::game_form::GameForm;
use crate::group_form::GroupForm;
use crate::icons::{clear_game_icon, clear_group_icon, game_icon_file, group_icon_file};
use crate::library::{Running, Shelf};
use crate::logs::{Log, Logs, Pull};
use crate::preferences::{Preferences, Preferred};
use crate::tools::{Tool, ToolTarget};

/// Default logical size of the main window.
pub const MAIN_WINDOW_SIZE: (u32, u32) = (529, 640);
/// Minimum logical size of the main window.
pub const MAIN_WINDOW_MIN_SIZE: (u32, u32) = (360, 480);
/// Maximum logical size of the main window; capping both axes below typical
/// display bounds also disables maximization.
pub const MAIN_WINDOW_MAX_SIZE: (u32, u32) = (529, 894);

/// A page pushed over the library.
#[derive(Clone, Debug)]
pub enum Screen {
    Group(String),
    Game(Box<GameForm>),
    GroupForm(Box<GroupForm>),
    Dependencies(Box<Dependencies>),
}

/// An alert over the window.
#[derive(Clone, Debug)]
pub enum Asked {
    /// Something that cannot be done now, and why.
    Refused {
        heading: String,
        body: String,
    },
    Delete {
        id: String,
        heading: String,
        body: String,
    },
    Discard,
    ResetRuntime,
}

#[derive(Clone, Debug)]
pub enum Message {
    Show,
    CloseRequested,
    Loaded(Result<Shelf, WindowError>, Vec<RunningGameSnapshot>),
    Daemon(DaemonEvent),
    Runtime(Option<RuntimeReadiness>),
    Search(String),
    ToggleSearch,
    FocusSearch,
    ClearSearch,
    Tick,
    Play(String),
    Stop(String),
    Played(String, Option<String>),
    StopProgram(String),
    OpenGroup(String),
    OpenFolder(String),
    PopTo(usize),
    DiscardConfirmed,
    AddGame,
    AddGroup,
    EditGame(String),
    EditGroup(String),
    Opened(Result<Box<Screen>, WindowError>),
    Edit(Edit),
    Folder(FolderEdit),
    Browse(Field),
    Chosen(Field, Result<Option<String>, WindowError>),
    Save,
    Saved(Result<String, WindowError>),
    MenuEntry(bool),
    MenuEntrySet(bool, Result<String, WindowError>),
    Delete(String),
    DeleteConfirmed(String),
    Deleted(Result<String, WindowError>),
    Refused(Asked),
    Dismissed,
    Tool(Tool),
    Told(Option<String>),
    Dep(Dep),
    ShowPreferences,
    PreferencesOpened(Box<Preferences>),
    PreferencesSubpageOpened(Result<Box<Dependencies>, WindowError>),
    ClosePreferencesSubpage,
    Preferred(Preferred),
    ClosePreferences,
    ResetRuntime,
    ResetConfirmed,
    ShowLogs(Option<String>),
    Log(Log),
    CloseLogs,
    ShowRunning,
    RunningFetched(Vec<RunningGameSnapshot>, Vec<PrefixProgram>),
    CloseRunning,
}

pub struct Leyen {
    sender: Sender<Message>,
    shelf: Shelf,
    loaded: bool,
    running: Running,
    /// Which games run, and since when, as last told: a change refreshes the
    /// library, whose playtimes it moves.
    sessions: Vec<(String, u64, u64)>,
    programs: Vec<PrefixProgram>,
    runtime: Option<RuntimeReadiness>,
    search_open: bool,
    search: String,
    screens: Vec<Screen>,
    asked: Option<Asked>,
    preferences: Option<Preferences>,
    logs: Option<Logs>,
    running_shown: bool,
    /// The main window hides while a game runs and closes with the last one.
    hidden: bool,
    refreshing: bool,
    refresh_pending: bool,
    /// Games with a launch or stop on its way, by Leyen ID, so a double click
    /// or a click in both windows sends one request.
    in_flight: HashSet<String>,
}

impl Leyen {
    pub fn new(sender: Sender<Message>) -> Self {
        let mut leyen = Self::idle(sender);
        leyen.refresh();
        leyen.pull_runtime_status();
        leyen
    }

    /// The window with nothing read yet and nothing asked of the daemon.
    fn idle(sender: Sender<Message>) -> Self {
        Self {
            sender,
            shelf: Shelf::default(),
            loaded: false,
            running: Running::new(),
            sessions: Vec::new(),
            programs: Vec::new(),
            runtime: None,
            search_open: false,
            search: String::new(),
            screens: Vec::new(),
            asked: None,
            preferences: None,
            logs: None,
            running_shown: false,
            hidden: false,
            refreshing: false,
            refresh_pending: false,
            in_flight: HashSet::new(),
        }
    }

    fn spawn(&self, work: impl Future<Output = Message> + 'static) {
        self.sender.spawn(work).detach();
    }

    fn on_form(&self) -> bool {
        matches!(
            self.screens.last(),
            Some(Screen::Game(_) | Screen::GroupForm(_))
        )
    }

    fn on_library_or_group(&self) -> bool {
        self.screens.is_empty() || matches!(self.screens.last(), Some(Screen::Group(_)))
    }

    fn shortcut_sections(&self) -> Vec<ShortcutSection> {
        let mut sections = vec![ShortcutSection {
            title: tr!("section-general"),
            shortcuts: vec![(tr!("preferences"), vec!["<Control>comma".to_owned()])],
        }];
        if self.on_form() {
            sections.push(ShortcutSection {
                title: tr!("section-form"),
                shortcuts: vec![(tr!("save"), vec!["<Control>s".to_owned()])],
            });
        } else if self.on_library_or_group() {
            let mut library = Vec::new();
            if !self.shelf.items.is_empty() {
                library.push((tr!("search-games"), vec!["<Control>f".to_owned()]));
                if self.screens.is_empty() {
                    library.push((tr!("clear-search"), vec!["Escape".to_owned()]));
                }
            }
            library.push((tr!("add-game"), vec!["<Control>n".to_owned()]));
            library.push((tr!("add-group"), vec!["<Control><Shift>n".to_owned()]));
            sections.push(ShortcutSection {
                title: tr!("section-library"),
                shortcuts: library,
            });
        }
        sections.push(ShortcutSection {
            title: tr!("section-windows"),
            shortcuts: vec![
                (tr!("running-games"), vec!["<Control>r".to_owned()]),
                (tr!("logs"), vec!["<Control>l".to_owned()]),
            ],
        });
        sections
    }

    fn asked_alert(&self) -> Option<View<Message>> {
        self.asked.as_ref().map(|asked| match asked {
            Asked::Refused { heading, body } => alert(heading.clone())
                .body(body.clone())
                .answer(tr!("ok"), Answer::Suggested, Message::Dismissed)
                .escape(Message::Dismissed)
                .into(),
            Asked::Delete { id, heading, body } => alert(heading.clone())
                .body(body.clone())
                .answer(tr!("cancel"), Answer::Plain, Message::Dismissed)
                .answer(
                    tr!("delete"),
                    Answer::Destructive,
                    Message::DeleteConfirmed(id.clone()),
                )
                .escape(Message::Dismissed)
                .into(),
            Asked::Discard => alert(tr!("discard-changes-heading"))
                .body(tr!("discard-changes-body"))
                .answer(tr!("keep-editing"), Answer::Plain, Message::Dismissed)
                .answer(
                    tr!("discard"),
                    Answer::Destructive,
                    Message::DiscardConfirmed,
                )
                .escape(Message::Dismissed)
                .into(),
            Asked::ResetRuntime => alert(tr!("reset-runtime-heading"))
                .body(tr!("reset-runtime-body"))
                .answer(tr!("cancel"), Answer::Plain, Message::Dismissed)
                .answer(tr!("reset"), Answer::Destructive, Message::ResetConfirmed)
                .escape(Message::Dismissed)
                .into(),
        })
    }

    fn toast(&self, text: impl Into<String>) {
        self.sender.toast(text);
    }

    /// Reloads the library and the running games; refreshes asked for meanwhile
    /// collapse into one more.
    fn refresh(&mut self) {
        if self.refreshing {
            self.refresh_pending = true;
            return;
        }
        self.refreshing = true;
        self.spawn(async {
            let (items, running) =
                futures_util::join!(daemon::load_library(), daemon::running_games_snapshot());
            let shelf = match items {
                Ok(items) => off_loop(move || shelved(items))
                    .await
                    .ok_or(WindowError::BackgroundTaskFailed),
                Err(err) => Err(err.into()),
            };
            Message::Loaded(shelf, running)
        });
    }

    fn pull_runtime_status(&self) {
        self.spawn(async { Message::Runtime(daemon::get_runtime_status().await) });
    }

    fn set_running(&mut self, sessions: Vec<RunningGameSnapshot>) -> bool {
        let identity = daemon::sessions_identity(&sessions);
        let changed = identity != self.sessions;
        self.sessions = identity;
        self.running = sessions
            .into_iter()
            .map(|snapshot| (snapshot.game_id.clone(), snapshot))
            .collect();
        changed
    }

    fn active_dependencies(&self) -> Option<&Dependencies> {
        if let Some(deps) = self
            .preferences
            .as_ref()
            .and_then(|prefs| prefs.dependencies.as_deref())
        {
            return Some(deps);
        }
        self.screens.iter().rev().find_map(|screen| match screen {
            Screen::Dependencies(page) => Some(page.as_ref()),
            _ => None,
        })
    }

    fn dependencies_mut(&mut self) -> Option<&mut Dependencies> {
        if let Some(deps) = self
            .preferences
            .as_mut()
            .and_then(|prefs| prefs.dependencies.as_deref_mut())
        {
            return Some(deps);
        }
        self.screens
            .iter_mut()
            .rev()
            .find_map(|screen| match screen {
                Screen::Dependencies(page) => Some(page.as_mut()),
                _ => None,
            })
    }

    /// The group whose page is on top, which a game added there joins.
    fn open_group(&self) -> Option<String> {
        match self.screens.last() {
            Some(Screen::Group(id)) => Some(id.clone()),
            _ => None,
        }
    }

    /// Whether the top screen is a form with unsaved changes.
    fn top_form_dirty(&self) -> bool {
        match self.screens.last() {
            Some(Screen::Game(form)) => form.is_dirty(),
            Some(Screen::GroupForm(form)) => form.is_dirty(),
            _ => false,
        }
    }

    /// Where the tools act: the preferences' default prefix while they show,
    /// else the prefix of the form on top.
    fn tool_target(&self) -> Option<Result<ToolTarget, WindowError>> {
        if let Some(prefs) = &self.preferences {
            return Some(Ok(prefs.tool_target()));
        }
        match self.screens.last() {
            Some(Screen::Game(form)) => Some(form.tool_target()),
            Some(Screen::GroupForm(form)) => Some(form.tool_target()),
            _ => None,
        }
    }

    pub(super) fn dispatch_dep_work(&mut self, work: Work) {
        match work {
            Work::Toast(text) => self.toast(text),
            Work::Start {
                prefix,
                proton,
                dep_id,
                install,
            } => self.spawn(async move {
                let started = if install {
                    daemon::install_dep(&prefix, dep_id, &proton).await
                } else {
                    daemon::uninstall_dep(&prefix, dep_id, &proton).await
                };
                Message::Dep(Dep::Started(started))
            }),
            Work::Cancel(job) => self.spawn(async move {
                daemon::cancel_dep(&job).await;
                Message::Told(None)
            }),
            Work::Detail(prefix, dep_id) => self.spawn(async move {
                let detail = dependencies::removal_detail(prefix, dep_id).await;
                Message::Dep(Dep::ConfirmRemove(dep_id, detail))
            }),
            Work::Finished(prefix, message) => {
                self.toast(message);
                self.spawn(async move {
                    Message::Dep(Dep::Read(dependencies::read_installed(prefix).await))
                });
            }
        }
    }

    fn heard(&mut self, event: DaemonEvent) -> bool {
        let dep_changed = match self.dependencies_mut().map(|page| page.heard(&event)) {
            Some((changed, work)) => {
                if let Some(work) = work {
                    self.dispatch_dep_work(work);
                }
                changed
            }
            None => false,
        };
        let ui_changed = match event {
            DaemonEvent::SessionsChanged(sessions) => {
                let changed = self.set_running(sessions);
                if self.hidden && self.running.is_empty() {
                    // Hidden while a game ran: close with the last one.
                    self.sender.quit();
                } else if changed {
                    self.refresh();
                }
                changed
            }
            DaemonEvent::LibraryChanged => {
                self.refresh();
                false
            }
            DaemonEvent::DaemonRestarted => {
                // A fresh daemon has lost the readiness it cached.
                self.pull_runtime_status();
                self.refresh();
                if let Some(logs) = &mut self.logs {
                    logs.request(Pull::Full, &self.sender);
                }
                if self.running_shown {
                    self.fetch_running();
                }
                false
            }
            DaemonEvent::LogsAppended => {
                if let Some(logs) = &mut self.logs {
                    logs.request(Pull::Incremental, &self.sender);
                }
                false
            }
            DaemonEvent::PrefixProgramsChanged(programs) => {
                let changed = self.programs != programs;
                self.programs = programs;
                changed && self.running_shown
            }
            DaemonEvent::RuntimeStatus {
                umu_ready,
                winetricks_ready,
            } => {
                let next = Some(RuntimeReadiness {
                    umu_ready,
                    winetricks_ready,
                });
                let changed = self.runtime != next;
                self.runtime = next;
                changed
            }
            DaemonEvent::Error(message) => {
                self.toast(message);
                false
            }
            DaemonEvent::DepProgress { .. } | DaemonEvent::DepFinished { .. } => false,
        };
        dep_changed || ui_changed
    }

    fn fetch_running(&self) {
        self.spawn(async {
            let (running, programs) =
                futures_util::join!(daemon::running_games_snapshot(), daemon::prefix_programs());
            Message::RunningFetched(running, programs)
        });
    }

    fn play(&mut self, game_id: &str) {
        let Some((game, _)) = self.shelf.game(game_id) else {
            return;
        };
        if !self.in_flight.insert(game.leyen_id.clone()) {
            return;
        }
        self.spawn(async move {
            let running = daemon::running_games_snapshot()
                .await
                .iter()
                .any(|snapshot| snapshot.game_id == game.id);
            let message = if running {
                match daemon::stop_game(&game.leyen_id).await {
                    Ok(true) => tr!("stopping-game", title = &game.title),
                    Ok(false) => tr!("game-no-longer-running"),
                    Err(reason) => reason.to_string(),
                }
            } else {
                match daemon::launch_game(&game.leyen_id).await {
                    Ok(()) => tr!("launching-game", title = &game.title),
                    Err(reason) => reason.to_string(),
                }
            };
            Message::Played(game.leyen_id, Some(message))
        });
    }

    fn stop(&mut self, leyen_id: String) {
        if !self.in_flight.insert(leyen_id.clone()) {
            return;
        }
        self.spawn(async move {
            // Only what went wrong is told: the game leaving Running Games says
            // the rest.
            let message = match daemon::stop_game(&leyen_id).await {
                Ok(true) => None,
                Ok(false) => Some(tr!("game-no-longer-running")),
                Err(reason) => Some(reason.to_string()),
            };
            Message::Played(leyen_id, message)
        });
    }

    fn open_game_form(&self, game_id: Option<String>) {
        let editing = game_id.and_then(|id| self.shelf.game(&id));
        let group = self
            .open_group()
            .and_then(|id| self.shelf.group(&id).cloned());
        let available_groups: Vec<_> = self.shelf.groups().into_iter().cloned().collect();
        self.spawn(async move {
            let settings = daemon::load_settings().await;
            let mangohud = off_loop(mangohud_available).await.unwrap_or(false);
            let form = match editing {
                Some((game, group)) => {
                    let (id, leyen_id) = (game.id.clone(), game.leyen_id.clone());
                    let icon = off_loop(move || {
                        game_icon_file(&id).map(|path| path.to_string_lossy().into_owned())
                    })
                    .await
                    .flatten()
                    .unwrap_or_default();
                    let menu_entry = off_loop(move || desktop_entry_exists(&leyen_id))
                        .await
                        .unwrap_or(false);
                    GameForm::editing(
                        settings,
                        game,
                        group,
                        available_groups,
                        icon,
                        menu_entry,
                        mangohud,
                    )
                }
                None => match daemon::load_library().await {
                    Ok(library) => {
                        let group = group.and_then(|group| {
                            leyen_model::library::find_group(&library, &group.id).cloned()
                        });
                        let leyen_id = generate_unique_leyen_id(&library);
                        GameForm::adding(settings, group, available_groups, leyen_id, mangohud)
                    }
                    Err(err) => return Message::Opened(Err(err.into())),
                },
            };
            Message::Opened(Ok(Box::new(Screen::Game(Box::new(form)))))
        });
    }

    fn open_group_form(&self, group_id: Option<String>) {
        let editing = group_id.and_then(|id| self.shelf.group(&id).cloned());
        self.spawn(async move {
            let settings = daemon::load_settings().await;
            let form = match editing {
                Some(group) => {
                    let id = group.id.clone();
                    let icon = off_loop(move || {
                        group_icon_file(&id).map(|path| path.to_string_lossy().into_owned())
                    })
                    .await
                    .flatten()
                    .unwrap_or_default();
                    GroupForm::editing(settings, group, icon)
                }
                None => GroupForm::adding(settings),
            };
            Message::Opened(Ok(Box::new(Screen::GroupForm(Box::new(form)))))
        });
    }

    fn ask_delete(&mut self, item_id: String) {
        if let Some(refused) = refusal(&self.shelf, &item_id, &self.running) {
            self.asked = Some(refused);
            return;
        }
        let (title, body) = match (self.shelf.game(&item_id), self.shelf.group(&item_id)) {
            (Some((game, _)), _) => (game.title, tr!("delete-game-playtime")),
            (None, Some(group)) if !group.games.is_empty() => {
                let count = u32::try_from(group.games.len()).unwrap_or(u32::MAX);
                (
                    group.title.clone(),
                    tr!("delete-group-games-body", count = count),
                )
            }
            (None, Some(group)) => (group.title.clone(), String::new()),
            (None, None) => return,
        };
        let body = [body, tr!("cannot-be-undone")]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        self.asked = Some(Asked::Delete {
            heading: tr!("delete-item-heading", title = &title),
            body,
            id: item_id,
        });
    }

    fn delete(&self, item_id: String) {
        let shelf = self.shelf.clone();
        self.spawn(async move {
            // Checked again: the game can be started from its menu entry meanwhile.
            let running: Running = daemon::running_games_snapshot()
                .await
                .into_iter()
                .map(|snapshot| (snapshot.game_id.clone(), snapshot))
                .collect();
            if let Some(refused) = refusal(&shelf, &item_id, &running) {
                return Message::Refused(refused);
            }
            Message::Deleted(delete_item(item_id).await)
        });
    }
}

/// Refuses to delete a running game, or a group with one: once gone from the
/// library a game could no longer be stopped.
fn refusal(shelf: &Shelf, item_id: &str, running: &Running) -> Option<Asked> {
    if let Some((game, _)) = shelf.game(item_id) {
        return running.contains_key(&game.id).then(|| Asked::Refused {
            heading: tr!("game-is-running-heading", title = &game.title),
            body: tr!("stop-game-before-deleting"),
        });
    }
    let group = shelf.group(item_id)?;
    let count = group
        .games
        .iter()
        .filter(|game| running.contains_key(&game.id))
        .count();
    let count = u32::try_from(count).unwrap_or(u32::MAX);
    (count > 0).then(|| Asked::Refused {
        heading: tr!("group-running-heading", title = &group.title, count = count),
        body: tr!("group-running-stop-body", count = count),
    })
}

/// The library as read, with which of its games and groups have an icon file.
fn shelved(items: Vec<LibraryItem>) -> Shelf {
    let mut icons = HashSet::new();
    for item in &items {
        match item {
            LibraryItem::Game(game) => {
                if game_icon_file(&game.id).is_some() {
                    icons.insert(format!("game:{}", game.id));
                }
            }
            LibraryItem::Group(group) => {
                if group_icon_file(&group.id).is_some() {
                    icons.insert(format!("group:{}", group.id));
                }
                for game in &group.games {
                    if game_icon_file(&game.id).is_some() {
                        icons.insert(format!("game:{}", game.id));
                    }
                }
            }
        }
    }
    Shelf { items, icons }
}

/// Takes the game or group out of the library, then its icons and menu entries.
/// Returns what to tell, or why it failed.
async fn delete_item(item_id: String) -> Result<String, WindowError> {
    let mut items = daemon::load_library().await?;
    let game = leyen_model::library::remove_game(&mut items, &item_id);
    let group = match game {
        Some(_) => None,
        None => leyen_model::library::remove_group(&mut items, &item_id),
    };
    if game.is_none() && group.is_none() {
        return Err(WindowError::GameNotFound);
    }
    daemon::save_library(items).await?;

    // After the save: a refused save leaves the item, so its icon and menu entry
    // must stay too.
    let mut notice = None;
    let title = match (game, group) {
        (Some(game), _) => {
            let id = game.id.clone();
            let _ = off_loop(move || clear_game_icon(&id)).await;
            if let Err(err) = remove_game_desktop_entry(game.leyen_id.clone()).await {
                notice = Some(tr!("failed-remove-menu-entry", error = err.to_string()));
            }
            game.title
        }
        (None, Some(group)) => {
            let group_id = group.id.clone();
            let game_ids: Vec<String> = group.games.iter().map(|g| g.id.clone()).collect();
            let _ = off_loop(move || {
                clear_group_icon(&group_id);
                for id in &game_ids {
                    clear_game_icon(id);
                }
            })
            .await;
            let leyen_ids = group.games.iter().map(|g| g.leyen_id.clone()).collect();
            if let Err(err) = remove_game_desktop_entries(leyen_ids).await {
                notice = Some(tr!("failed-remove-a-menu-entry", error = err.to_string()));
            }
            group.title
        }
        (None, None) => return Err(WindowError::GameNotFound),
    };
    Ok(match notice {
        Some(notice) => tr!("item-removed-notice", name = &title, notice = &notice),
        None => tr!("item-removed", name = &title),
    })
}

#[cfg(test)]
mod tests;
