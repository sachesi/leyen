//! The app: the library and the pages pushed over it, the preferences, the log
//! and running games windows, and what the daemon tells of them.

use std::collections::HashSet;
use std::time::Duration;

use leyen_ipc::{PrefixProgram, RunningGameSnapshot, RuntimeReadiness};
use leyen_model::library::generate_unique_leyen_id;
use leyen_model::models::LibraryItem;
use leyen_model::runtime::{get_umu_dir, remove_umu_runtimes};
use leyen_model::tools::mangohud_available;
use leyen_model::tr;
use meridian_toolkit::prelude::*;
use meridian_toolkit::subscription;

use crate::daemon::{self, DaemonEvent, off_loop};
use crate::dependencies::{self, Dep, Dependencies, Work};
use crate::desktop::{
    create_game_desktop_entry, desktop_entry_exists, remove_game_desktop_entries,
    remove_game_desktop_entry,
};
use crate::form::{Edit, Field, FolderEdit, choose, edit_folders};
use crate::game_form::{GameForm, GameSave};
use crate::group_form::{GroupForm, GroupSave};
use crate::icons::{clear_game_icon, clear_group_icon, game_icon_file, group_icon_file};
use crate::library::{self, Running, Shelf};
use crate::logs::{Log, Logs, Pull};
use crate::preferences::{Preferences, Preferred};
use crate::running;
use crate::tools::{self, Tool, ToolTarget};

/// Fixed logical size of the main window.
pub const MAIN_WINDOW_SIZE: (u32, u32) = (540, 640);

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
    Loaded(Result<Shelf, String>, Vec<RunningGameSnapshot>),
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
    Back,
    PopTo(usize),
    DiscardConfirmed,
    AddGame,
    AddGroup,
    EditGame(String),
    EditGroup(String),
    Opened(Result<Box<Screen>, String>),
    Edit(Edit),
    Folder(FolderEdit),
    Browse(Field),
    Chosen(Field, Result<Option<String>, String>),
    Save,
    Saved(Result<String, String>),
    MenuEntry(bool),
    MenuEntrySet(bool, Result<String, String>),
    Delete(String),
    DeleteConfirmed(String),
    Deleted(Result<String, String>),
    Refused(Asked),
    Dismissed,
    Tool(Tool),
    Told(Option<String>),
    Dep(Dep),
    ShowPreferences,
    PreferencesOpened(Box<Preferences>),
    PreferencesSubpageOpened(Result<Box<Dependencies>, String>),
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
                    .ok_or_else(|| tr!("internal-background-task-failed")),
                Err(err) => Err(err),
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
    fn tool_target(&self) -> Option<Result<ToolTarget, String>> {
        if let Some(prefs) = &self.preferences {
            return Some(Ok(prefs.tool_target()));
        }
        match self.screens.last() {
            Some(Screen::Game(form)) => Some(form.tool_target()),
            Some(Screen::GroupForm(form)) => Some(form.tool_target()),
            _ => None,
        }
    }

    fn handle_work(&mut self, work: Work) {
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
                    self.handle_work(work);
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
            DaemonEvent::LogsAppended(_) => {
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
                    Err(reason) => reason,
                }
            } else {
                match daemon::launch_game(&game.leyen_id).await {
                    Ok(()) => tr!("launching-game", title = &game.title),
                    Err(reason) => reason,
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
                Err(reason) => Some(reason),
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
                    Err(err) => return Message::Opened(Err(err)),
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
async fn delete_item(item_id: String) -> Result<String, String> {
    let mut items = daemon::load_library().await?;
    let game = leyen_model::library::remove_game(&mut items, &item_id);
    let group = match game {
        Some(_) => None,
        None => leyen_model::library::remove_group(&mut items, &item_id),
    };
    if game.is_none() && group.is_none() {
        return Err(tr!("game-not-found"));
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
                notice = Some(tr!("failed-remove-menu-entry", error = &err));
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
                notice = Some(tr!("failed-remove-a-menu-entry", error = &err));
            }
            group.title
        }
        (None, None) => return Err(tr!("game-not-found")),
    };
    Ok(match notice {
        Some(notice) => tr!("item-removed-notice", name = &title, notice = &notice),
        None => tr!("item-removed", name = &title),
    })
}

impl App for Leyen {
    type Message = Message;

    #[expect(
        clippy::too_many_lines,
        reason = "one arm a message, as the window has them"
    )]
    fn update(&mut self, message: Message) {
        match message {
            Message::Show => self.hidden = false,
            Message::CloseRequested => {
                if self.running.is_empty() {
                    self.sender.quit();
                } else {
                    // While a game runs the window only hides, and closes once
                    // the last game ends.
                    self.hidden = true;
                }
            }
            Message::Loaded(shelf, running) => {
                self.refreshing = false;
                match shelf {
                    Ok(shelf) => {
                        self.shelf = shelf;
                        self.loaded = true;
                        self.set_running(running);
                        if self.shelf.items.is_empty() {
                            self.search_open = false;
                            self.search.clear();
                        }
                        // A group deleted elsewhere while its page was open.
                        let shelf = &self.shelf;
                        self.screens.retain(|screen| match screen {
                            Screen::Group(id) => shelf.group(id).is_some(),
                            _ => true,
                        });
                        if let Some(logs) = &mut self.logs
                            && logs.sync_library(&self.shelf.items)
                        {
                            logs.request(Pull::Full, &self.sender);
                        }
                    }
                    Err(err) => self.toast(err),
                }
                if std::mem::take(&mut self.refresh_pending) {
                    self.refresh();
                }
            }
            Message::Daemon(event) => {
                self.heard(event);
            }
            Message::Runtime(runtime) => {
                if runtime.is_some() {
                    self.runtime = runtime;
                }
            }
            Message::Search(text) => self.search = text,
            Message::ToggleSearch => {
                if !self.shelf.items.is_empty() {
                    if self.search_open {
                        self.search_open = false;
                        self.search.clear();
                    } else {
                        self.search_open = true;
                        self.sender.focus(library::SEARCH);
                    }
                }
            }
            Message::FocusSearch => {
                if !self.shelf.items.is_empty()
                    && self
                        .screens
                        .iter()
                        .all(|screen| matches!(screen, Screen::Group(_)))
                {
                    self.screens.clear();
                    self.search_open = true;
                    self.sender.focus(library::SEARCH);
                }
            }
            Message::ClearSearch => {
                self.search.clear();
                self.search_open = false;
            }
            Message::Tick => {}
            Message::Play(game_id) => self.play(&game_id),
            Message::Stop(leyen_id) => self.stop(leyen_id),
            Message::Played(leyen_id, message) => {
                self.in_flight.remove(&leyen_id);
                if let Some(message) = message {
                    self.toast(message);
                }
            }
            Message::StopProgram(unit) => {
                self.spawn(
                    async move { Message::Told(daemon::stop_prefix_program(&unit).await.err()) },
                )
            }
            Message::OpenGroup(id) => {
                if self.open_group().as_ref() != Some(&id) {
                    self.screens.push(Screen::Group(id));
                }
            }
            Message::OpenFolder(path) => {
                if !path.trim().is_empty() {
                    self.sender.open_file(path);
                }
            }
            Message::Back => {
                if self.top_form_dirty() {
                    self.asked = Some(Asked::Discard);
                } else {
                    self.screens.pop();
                }
            }
            Message::PopTo(remaining) => {
                if self.asked.is_some() || self.preferences.is_some() {
                    return;
                }
                let target = remaining.saturating_sub(1);
                if target < self.screens.len() {
                    if self.top_form_dirty() {
                        self.asked = Some(Asked::Discard);
                    } else {
                        self.screens.truncate(target);
                    }
                }
            }
            Message::DiscardConfirmed => {
                self.asked = None;
                self.screens.pop();
            }
            Message::AddGame => self.open_game_form(None),
            Message::AddGroup => self.open_group_form(None),
            Message::EditGame(id) => self.open_game_form(Some(id)),
            Message::EditGroup(id) => self.open_group_form(Some(id)),
            Message::Opened(Ok(screen)) => self.screens.push(*screen),
            Message::Opened(Err(reason)) | Message::Saved(Err(reason)) => {
                if let Some(Screen::Game(form)) = self.screens.last_mut() {
                    form.saving = false;
                } else if let Some(Screen::GroupForm(form)) = self.screens.last_mut() {
                    form.saving = false;
                }
                self.toast(reason);
            }
            Message::Edit(edit) => match self.screens.last_mut() {
                Some(Screen::Game(form)) => form.update(edit),
                Some(Screen::GroupForm(form)) => form.update(edit),
                _ => {}
            },
            Message::Folder(edit) => {
                if let Some(prefs) = &mut self.preferences {
                    edit_folders(prefs.folders_mut(), edit);
                } else {
                    match self.screens.last_mut() {
                        Some(Screen::Game(form)) => edit_folders(&mut form.folders, edit),
                        Some(Screen::GroupForm(form)) => edit_folders(&mut form.folders, edit),
                        _ => {}
                    }
                }
            }
            Message::Browse(field) => {
                self.spawn(async move { Message::Chosen(field, choose(field).await) });
            }
            Message::Chosen(field, Ok(Some(path))) => {
                if field == Field::SharedFolder {
                    self.update(Message::Folder(FolderEdit::Add(path)));
                } else if let Some(prefs) = &mut self.preferences {
                    prefs.chosen(field, path);
                } else {
                    match self.screens.last_mut() {
                        Some(Screen::Game(form)) => form.chosen(field, path),
                        Some(Screen::GroupForm(form)) => form.chosen(field, path),
                        _ => {}
                    }
                }
            }
            Message::Chosen(_, Ok(None)) => {}
            Message::Chosen(_, Err(reason)) => self.toast(reason),
            Message::Save => match self.screens.last_mut() {
                Some(Screen::Game(form)) if !form.saving => {
                    if form.mark_save_attempted() {
                        form.saving = true;
                        let save = GameSave::of(form);
                        self.spawn(async move { Message::Saved(save.write().await) });
                    }
                }
                Some(Screen::GroupForm(form)) if !form.saving => {
                    if form.mark_save_attempted() {
                        form.saving = true;
                        let save = GroupSave::of(form);
                        self.spawn(async move { Message::Saved(save.write().await) });
                    }
                }
                _ => {}
            },
            Message::Saved(Ok(message)) => {
                let saving = match self.screens.last() {
                    Some(Screen::Game(form)) => form.saving,
                    Some(Screen::GroupForm(form)) => form.saving,
                    _ => false,
                };
                if saving {
                    self.screens.pop();
                }
                self.refresh();
                self.toast(message);
            }
            Message::MenuEntry(on) => {
                if let Some(Screen::Game(form)) = self.screens.last()
                    && let Some(game) = form.original.clone()
                {
                    let group = form.selected_group_ref().cloned();
                    self.spawn(async move {
                        let result = if on {
                            create_game_desktop_entry(game, group)
                                .await
                                .map(|_| tr!("added-to-menu"))
                                .map_err(|err| tr!("failed-create-menu-entry", error = &err))
                        } else {
                            remove_game_desktop_entry(game.leyen_id.clone())
                                .await
                                .map(|_| tr!("removed-from-menu"))
                                .map_err(|err| tr!("failed-remove-menu-entry", error = &err))
                        };
                        Message::MenuEntrySet(on, result)
                    });
                }
            }
            Message::MenuEntrySet(on, result) => {
                if result.is_ok()
                    && let Some(Screen::Game(form)) = self.screens.last_mut()
                {
                    form.menu_entry = Some(on);
                }
                match result {
                    Ok(message) | Err(message) => self.toast(message),
                }
            }
            Message::Delete(id) => self.ask_delete(id),
            Message::DeleteConfirmed(id) => {
                self.asked = None;
                self.delete(id);
            }
            Message::Deleted(Ok(message)) => {
                // The form of what was deleted goes with it.
                if matches!(
                    self.screens.last(),
                    Some(Screen::Game(_) | Screen::GroupForm(_))
                ) {
                    self.screens.pop();
                }
                self.refresh();
                self.toast(message);
            }
            Message::Deleted(Err(reason)) => {
                self.toast(reason);
                self.refresh();
            }
            Message::Refused(asked) => self.asked = Some(asked),
            Message::Dismissed => self.asked = None,
            Message::Tool(tool) => match self.tool_target() {
                Some(Ok(target)) => match tool {
                    Tool::Winecfg | Tool::Regedit => self.spawn(async move {
                        Message::Told(Some(tools::run_wine_tool(tool, target).await))
                    }),
                    Tool::Run => {
                        self.spawn(async move { Message::Told(tools::pick_and_run(target).await) });
                    }
                    Tool::Dependencies => {
                        if self.preferences.is_some() {
                            self.spawn(async move {
                                Message::PreferencesSubpageOpened(
                                    Dependencies::open(target.prefix, target.proton)
                                        .await
                                        .map(Box::new),
                                )
                            });
                        } else {
                            self.spawn(async move {
                                let page = Dependencies::open(target.prefix, target.proton).await;
                                Message::Opened(
                                    page.map(|page| Box::new(Screen::Dependencies(Box::new(page)))),
                                )
                            });
                        }
                    }
                },
                Some(Err(reason)) => self.toast(reason),
                None => {}
            },
            Message::Told(message) => {
                if let Some(message) = message {
                    self.toast(message);
                }
            }
            Message::Dep(dep) => {
                if let Some(work) = self.dependencies_mut().and_then(|page| page.update(dep)) {
                    self.handle_work(work);
                }
            }
            Message::ShowPreferences => self.spawn(async {
                let settings = daemon::load_settings().await;
                let mangohud = off_loop(mangohud_available).await.unwrap_or(false);
                Message::PreferencesOpened(Box::new(Preferences::new(settings, mangohud)))
            }),
            Message::PreferencesOpened(prefs) => {
                self.preferences = Some(*prefs);
            }
            Message::PreferencesSubpageOpened(Ok(deps)) => {
                if let Some(prefs) = &mut self.preferences {
                    prefs.dependencies = Some(deps);
                }
            }
            Message::PreferencesSubpageOpened(Err(reason)) => self.toast(reason),
            Message::ClosePreferencesSubpage => {
                if let Some(prefs) = &mut self.preferences {
                    prefs.dependencies = None;
                }
            }
            Message::Preferred(preferred) => {
                if let Some(prefs) = &mut self.preferences {
                    prefs.update(preferred);
                }
            }
            Message::ClosePreferences => {
                if let Some(prefs) = self.preferences.take() {
                    let settings = prefs.settings();
                    // Settings are the window's to write; the daemon re-reads
                    // them, the log levels too, when told to.
                    self.spawn(async move {
                        daemon::save_settings(settings).await;
                        Message::Told(None)
                    });
                }
            }
            Message::ResetRuntime => {
                if self.running.is_empty() {
                    self.asked = Some(Asked::ResetRuntime);
                } else {
                    self.toast(tr!("close-games-before-reset"));
                }
            }
            Message::ResetConfirmed => {
                self.asked = None;
                self.spawn(async {
                    // Checked again: a game can be started from its menu entry
                    // meanwhile.
                    if !daemon::running_games_snapshot().await.is_empty() {
                        return Message::Told(Some(tr!("close-games-before-reset")));
                    }
                    let result = off_loop(|| remove_umu_runtimes(&get_umu_dir()))
                        .await
                        .unwrap_or_else(|| Err(std::io::Error::other("background task failed")));
                    Message::Told(Some(match result {
                        Ok(0) => tr!("no-umu-runtime-to-reset"),
                        Ok(_) => tr!("umu-runtime-reset"),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            tr!("no-umu-runtime-to-reset")
                        }
                        Err(err) => tr!("failed-reset-umu-runtime", error = err.to_string()),
                    }))
                });
            }
            Message::ShowLogs(game_id) => {
                match &mut self.logs {
                    Some(logs) => {
                        if game_id.is_some() {
                            logs.select(game_id.as_deref());
                        }
                    }
                    None => {
                        self.logs = Some(Logs::new(&self.shelf.items, game_id.as_deref()));
                    }
                }
                if let Some(logs) = &mut self.logs {
                    logs.request(Pull::Full, &self.sender);
                }
            }
            Message::Log(log) => {
                if let Some(logs) = &mut self.logs {
                    logs.update(log, &self.sender);
                }
            }
            Message::CloseLogs => self.logs = None,
            Message::ShowRunning => {
                self.running_shown = true;
                self.fetch_running();
            }
            Message::RunningFetched(running, programs) => {
                self.set_running(running);
                self.programs = programs;
            }
            Message::CloseRunning => self.running_shown = false,
        }
    }

    fn update_changed(&mut self, message: Message) -> bool {
        match message {
            Message::Runtime(None) | Message::Chosen(_, Ok(None)) | Message::Told(None) => false,
            Message::Runtime(Some(runtime)) => {
                let next = Some(runtime);
                let changed = self.runtime != next;
                self.runtime = next;
                changed
            }
            Message::Daemon(event) => self.heard(event),
            Message::Log(log) => self
                .logs
                .as_mut()
                .is_some_and(|logs| logs.update(log, &self.sender)),
            Message::Told(Some(message)) => {
                self.toast(message);
                false
            }
            Message::ShowPreferences
            | Message::AddGame
            | Message::AddGroup
            | Message::EditGame(_)
            | Message::EditGroup(_)
            | Message::Browse(_)
            | Message::OpenFolder(_) => {
                self.update(message);
                false
            }
            other => {
                self.update(other);
                true
            }
        }
    }

    fn body(&self, cx: &Context) -> Body<Message> {
        let narrow = cx.narrow();
        let banner = self.runtime.and_then(|runtime| {
            library::runtime_banner(runtime.umu_ready, runtime.winetricks_ready)
        });
        let mut pages = Vec::with_capacity(1 + self.screens.len());
        pages.push(library::library_page(
            &self.shelf,
            self.loaded,
            self.search_open,
            &self.search,
            &self.running,
            banner,
        ));
        for screen in &self.screens {
            let page = match screen {
                Screen::Group(id) => match self.shelf.group(id) {
                    Some(group) => library::group_page(&self.shelf, group, &self.running),
                    None => Page::new(empty()),
                },
                Screen::Game(form) => form.page(narrow),
                Screen::GroupForm(form) => form.page(narrow),
                Screen::Dependencies(page) => page.page(),
            };
            pages.push(page);
        }
        let asked = self.asked_alert();
        let preferences = self.preferences.as_ref().map(Preferences::dialog);
        let dep_confirm = self
            .active_dependencies()
            .and_then(Dependencies::confirm_alert);
        let running_label = if self.running.is_empty() {
            tr!("running-games")
        } else {
            tr!("running-games-count", count = self.running.len())
        };
        let mut body = Body::pages(pages, Message::PopTo)
            .menu(vec![
                vec![
                    MenuItem::new(running_label, Message::ShowRunning),
                    MenuItem::new(tr!("logs"), Message::ShowLogs(None)),
                ],
                vec![MenuItem::new(tr!("preferences"), Message::ShowPreferences)],
            ])
            .shortcuts(self.shortcut_sections())
            .shortcut("<Control>comma", Message::ShowPreferences)
            .shortcut("<Control>r", Message::ShowRunning)
            .shortcut("<Control>l", Message::ShowLogs(None))
            .on_close(Message::CloseRequested)
            .over(preferences)
            .over(dep_confirm)
            .over(asked);
        if self.on_form() {
            body = body.shortcut("<Control>s", Message::Save);
        } else if self.on_library_or_group() {
            if !self.shelf.items.is_empty() {
                body = body.shortcut("<Control>f", Message::FocusSearch);
            }
            body = body
                .shortcut("<Control>n", Message::AddGame)
                .shortcut("<Control><Shift>n", Message::AddGroup);
        }
        if self.screens.is_empty()
            && self.search_open
            && self.asked.is_none()
            && self.preferences.is_none()
        {
            body.shortcut("Escape", Message::ClearSearch)
        } else {
            body
        }
    }

    fn windows(&self) -> Vec<ExtraWindow<Message>> {
        // Secondary windows stay resizable so long log lines and prefix paths can expand.
        let mut windows = Vec::new();
        if let Some(logs) = &self.logs {
            let body = logs.body();
            windows.push(
                ExtraWindow::new("logs", tr!("window-title-logs"), move |_| body)
                    .size(820, 440)
                    .min_size(360, 294)
                    .window_menu(false),
            );
        }
        if self.running_shown {
            let body = running::body(&self.shelf, &self.running, &self.programs);
            windows.push(
                ExtraWindow::new("running", tr!("window-title-running"), move |_| body)
                    .size(560, 420)
                    .min_size(360, 294)
                    .window_menu(false),
            );
        }
        windows
    }

    fn subscriptions(&self, cx: &Context) -> Vec<Subscription<Message>> {
        let mut listed = vec![subscription::stream((), |()| daemon::events()).map(Message::Daemon)];
        // Advances the running times while a game runs.
        if !self.running.is_empty() && !cx.suspended() {
            listed.push(subscription::every(Duration::from_secs(1)).map(|_| Message::Tick));
        }
        let dep_job_running =
            self.preferences
                .as_ref()
                .and_then(|prefs| prefs.dependencies.as_deref())
                .is_some_and(|page| page.job.is_some())
                || self.screens.iter().any(
                    |screen| matches!(screen, Screen::Dependencies(page) if page.job.is_some()),
                );
        if dep_job_running {
            listed.push(
                subscription::every(Duration::from_secs(60)).map(|_| Message::Dep(Dep::Check)),
            );
        }
        listed
    }

    fn shows(&self) -> bool {
        !self.hidden
    }
}

#[cfg(test)]
mod tests {
    use leyen_model::models::{Game, GameGroup, GlobalSettings};
    use meridian_toolkit::Role;
    use meridian_toolkit::testing::AppDriver;

    use super::*;

    fn game(id: &str, title: &str) -> Game {
        Game {
            id: id.to_string(),
            leyen_id: format!("L{id}"),
            title: title.to_string(),
            ..Game::default()
        }
    }

    fn shelf() -> Shelf {
        Shelf {
            items: vec![
                LibraryItem::Game(game("a", "Alpha")),
                LibraryItem::Group(GameGroup {
                    id: "g".to_string(),
                    title: "Valve".to_string(),
                    games: vec![game("h", "Half-Life"), game("p", "Portal")],
                    ..GameGroup::default()
                }),
            ],
            icons: HashSet::new(),
        }
    }

    fn running(game_id: &str) -> RunningGameSnapshot {
        RunningGameSnapshot {
            game_id: game_id.to_string(),
            leyen_id: format!("L{game_id}"),
            pid: 42,
            started_at_epoch_seconds: 0,
            tracked_pid_count: 1,
        }
    }

    /// The window with the library read, nothing asked of a daemon or the disk.
    fn window(running: Vec<RunningGameSnapshot>) -> AppDriver<Leyen> {
        let mut window = AppDriver::new(Leyen::idle);
        window.send(Message::Loaded(Ok(shelf()), running));
        window
    }

    #[test]
    fn a_group_opens_on_a_page_of_its_games_and_back_leaves_it() {
        let mut window = window(Vec::new());
        assert!(window.shows("Valve"));
        assert!(window.shows("Alpha"));
        assert!(!window.shows("Portal"));
        window.press("Valve");
        assert!(window.shows("Half-Life"));
        assert!(window.shows("Portal"));
        assert_eq!(window.with(|app| app.screens.len()), 1);
        window.press("Back");
        assert!(window.with(|app| app.screens.is_empty()));
        assert!(!window.shows("Portal"));
        assert!(window.shows("Alpha"));
    }

    #[test]
    fn search_opens_on_demand_finds_grouped_games_and_clears() {
        let mut window = window(Vec::new());
        assert!(!window.shows("Search games…"));
        window.press("Search Games");
        assert!(window.shows("Search games…"));
        window.type_into("Search games…", "portal");
        assert!(window.shows("Portal"));
        assert!(!window.shows("Alpha"));
        window.type_into("Search games…", "nothing like it");
        assert!(window.shows("No Results"));
        window.press("Clear Search");
        assert!(!window.shows("Search games…"));
        assert!(window.shows("Alpha"));
    }

    #[test]
    fn a_running_game_shows_it_and_cannot_be_deleted() {
        let mut window = window(vec![running("a")]);
        assert!(window.shows("Running"));
        assert!(window.shows("Stop Game"));
        window.send(Message::Delete("a".to_string()));
        assert!(window.shows("“Alpha” Is Running"));
        window.press("OK");
        assert!(!window.shows("“Alpha” Is Running"));
    }

    #[test]
    fn deleting_a_game_asks_first() {
        let mut window = window(Vec::new());
        window.send(Message::Delete("a".to_string()));
        assert!(window.shows("Delete “Alpha”?"));
        window.press("Cancel");
        assert!(!window.shows("Delete “Alpha”?"));
        assert!(window.shows("Alpha"));
    }

    #[test]
    fn a_custom_prefix_is_suggested_from_the_title_and_unsaved_back_asks_to_discard() {
        let mut window = window(Vec::new());
        let settings = GlobalSettings {
            default_prefix_path: "/prefixes/default".to_string(),
            available_proton_versions: vec!["Default".to_string()],
            ..GlobalSettings::default()
        };
        let form = GameForm::adding(settings, None, Vec::new(), "ABCDEFGH".to_string(), false);
        window.send(Message::Opened(Ok(Box::new(Screen::Game(Box::new(form))))));
        assert!(window.shows("Add Game"));
        window.press("Game Identifiers");
        assert!(window.shows("ABCDEFGH"));
        window.type_into("Title", "Half-Life");
        window.press_as(Role::Switch, "Custom Prefix");
        assert_eq!(
            window.value_of("Prefix Path").as_deref(),
            Some("/prefixes/half-life")
        );
        window.press("Back");
        assert!(window.shows("Discard Changes?"));
        window.press("Keep Editing");
        assert!(!window.shows("Discard Changes?"));
        assert!(window.shows("Add Game"));
        window.press("Cancel");
        window.press("Discard");
        assert!(window.with(|app| app.screens.is_empty()));
        assert!(window.shows("Alpha"));
    }

    #[test]
    fn preferences_tabs_search_and_secondary_windows_open_and_close() {
        let mut window = window(Vec::new());
        let settings = GlobalSettings {
            default_prefix_path: "/prefixes/default".to_string(),
            available_proton_versions: vec!["Default".to_string()],
            ..GlobalSettings::default()
        };
        window.send(Message::PreferencesOpened(Box::new(Preferences::new(
            settings, false,
        ))));
        assert!(window.shows("Preferences"));
        assert!(window.shows("Manage Dependencies"));
        window.send(Message::PreferencesSubpageOpened(Ok(Box::new(
            Dependencies::empty_for_test("/prefixes/default"),
        ))));
        assert!(window.shows("Search dependencies…"));
        window.press("Back");
        assert!(!window.shows("Search dependencies…"));
        assert!(window.shows("Preferences"));
        window.press("Sandbox");
        assert!(window.shows("Default Sandbox"));
        window.type_into("Search", "Repair");
        assert!(window.shows("Repair Runtime"));
        assert!(!window.shows("Default Prefix Path"));
        window.send(Message::ClosePreferences);
        assert!(!window.shows("Preferences"));

        assert_eq!(window.window_count(), 1);
        window.send(Message::ShowRunning);
        assert_eq!(window.window_count(), 2);
        assert!(window.shows("No Running Games"));
        window.send(Message::CloseRunning);
        assert_eq!(window.window_count(), 1);
    }

    #[test]
    fn closing_while_a_game_runs_hides_the_window_instead_of_quitting() {
        let mut window = window(vec![running("a")]);
        assert!(!window.closed());
        window.send(Message::CloseRequested);
        assert!(window.with(|app| app.hidden));
        assert!(window.closed());
        window.send(Message::Show);
        assert!(!window.closed());
    }

    #[test]
    fn secondary_windows_reopen_under_stable_keys() {
        let mut window = window(Vec::new());
        window.send(Message::ShowRunning);
        assert_eq!(window.window_count(), 2);
        window.send(Message::ShowLogs(None));
        assert_eq!(window.window_count(), 3);
        window.send(Message::CloseLogs);
        assert_eq!(window.window_count(), 2);
        window.send(Message::ShowLogs(None));
        assert_eq!(window.window_count(), 3);
        window.send(Message::CloseRunning);
        assert_eq!(window.window_count(), 2);
        window.send(Message::ShowRunning);
        assert_eq!(window.window_count(), 3);
    }

    #[test]
    fn shortcut_sections_place_preferences_in_general_and_scope_search() {
        let mut window = AppDriver::new(Leyen::idle);
        window.send(Message::Loaded(Ok(Shelf::default()), Vec::new()));
        let empty_sections = window.with(Leyen::shortcut_sections);
        assert!(empty_sections.iter().any(|s| {
            s.title == "General" && s.shortcuts.iter().any(|(label, _)| label == "Preferences")
        }));
        assert!(
            !empty_sections
                .iter()
                .flat_map(|s| &s.shortcuts)
                .any(|(label, _)| label == "Search Games")
        );

        window.send(Message::Loaded(Ok(shelf()), Vec::new()));
        let loaded_sections = window.with(Leyen::shortcut_sections);
        assert!(loaded_sections.iter().any(|s| s.title == "Library"
            && s.shortcuts.iter().any(|(label, _)| label == "Search Games")));

        let form = GameForm::adding(
            GlobalSettings::default(),
            None,
            Vec::new(),
            "ABCDEFGH".to_string(),
            false,
        );
        window.send(Message::Opened(Ok(Box::new(Screen::Game(Box::new(form))))));
        let form_sections = window.with(Leyen::shortcut_sections);
        assert!(
            form_sections
                .iter()
                .any(|s| s.title == "Form" && s.shortcuts.iter().any(|(label, _)| label == "Save"))
        );
        assert!(
            !form_sections
                .iter()
                .flat_map(|s| &s.shortcuts)
                .any(|(label, _)| label == "Search Games")
        );
    }

    #[test]
    fn logs_copy_writes_visible_lines_to_clipboard() {
        let mut window = window(Vec::new());
        window.send(Message::ShowLogs(None));
        window.send(Message::Log(Log::Pulled {
            full: true,
            next: 2,
            entries: vec![
                leyen_ipc::LogEntry {
                    timestamp: "2026-12-11T16:40:31Z".to_string(),
                    game_id: String::new(),
                    line: "[INFO] first".to_string(),
                },
                leyen_ipc::LogEntry {
                    timestamp: "2026-12-11T16:40:32Z".to_string(),
                    game_id: String::new(),
                    line: "[INFO] second".to_string(),
                },
            ],
        }));
        window.send(Message::Log(Log::Copy));
        assert_eq!(
            window.clipboard_text(),
            Some("[16:40:31] [INFO] first\n[16:40:32] [INFO] second")
        );
    }

    #[test]
    fn narrow_library_keeps_rows_visible_with_pinned_search() {
        let mut window = window(Vec::new());
        window.resize(360.0, 640.0);
        assert!(window.shows("Alpha"));
        assert!(window.shows("Valve"));
        window.press("Search Games");
        assert!(window.shows("Search games…"));
        assert!(window.shows("Alpha"));
        window.type_into("Search games…", "portal");
        assert!(window.shows("Portal"));
    }

    #[test]
    fn locked_main_window_renders_all_views_cleanly() {
        let mut window = AppDriver::with_size(
            MAIN_WINDOW_SIZE.0 as f32,
            MAIN_WINDOW_SIZE.1 as f32,
            Leyen::idle,
        );
        window.send(Message::Loaded(Ok(shelf()), vec![running("a")]));
        window.send(Message::Runtime(Some(RuntimeReadiness {
            umu_ready: false,
            winetricks_ready: true,
        })));

        // Library view with banner, running game, group, and header controls.
        assert!(window.shows("Alpha"));
        assert!(window.shows("Valve"));
        assert!(window.shows("Search Games"));
        assert!(window.shows("Add Group"));
        assert!(window.shows("Add Game"));
        window.press("Search Games");
        assert!(window.shows("Search games…"));
        window.press("Search Games");

        // Group view.
        window.press("Valve");
        assert!(window.shows("Half-Life"));
        assert!(window.shows("Portal"));
        assert!(window.shows("Edit Group"));
        window.press("Back");

        // Game form (narrow layout uses the header back button alongside Add).
        let settings = GlobalSettings {
            default_prefix_path: "/prefixes/default".to_string(),
            available_proton_versions: vec!["Default".to_string()],
            ..GlobalSettings::default()
        };
        let game_form = GameForm::adding(
            settings.clone(),
            None,
            Vec::new(),
            "ABCDEFGH".to_string(),
            true,
        );
        window.send(Message::Opened(Ok(Box::new(Screen::Game(Box::new(
            game_form,
        ))))));
        assert!(window.shows("Add Game"));
        assert!(!window.shows("Cancel"));
        assert!(window.shows("Network Access"));
        assert!(window.shows("Allowed"));
        assert!(window.shows("Blocked"));
        assert!(window.shows("Extra Folders"));
        window.press("Back");

        // Group form (narrow layout uses the header back button alongside Add).
        let group_form = GroupForm::adding(settings.clone());
        window.send(Message::Opened(Ok(Box::new(Screen::GroupForm(Box::new(
            group_form,
        ))))));
        assert!(window.shows("Add Group"));
        assert!(!window.shows("Cancel"));
        assert!(window.shows("Group Defaults"));
        assert!(window.shows("Network Access"));
        window.press("Back");

        // Standalone Manage Dependencies page.
        window.send(Message::Opened(Ok(Box::new(Screen::Dependencies(
            Box::new(Dependencies::empty_for_test("/prefixes/default")),
        )))));
        assert!(window.shows("Manage Dependencies"));
        assert!(window.shows("Search dependencies…"));
        window.press("Back");

        // Preferences dialog (all tabs + Manage Dependencies subpage).
        window.send(Message::PreferencesOpened(Box::new(Preferences::new(
            settings, true,
        ))));
        assert!(window.shows("Preferences"));
        assert!(window.shows("Default Prefix Path"));
        assert!(window.shows("Manage Dependencies"));
        window.press("Games");
        assert!(window.shows("New Game Defaults"));
        window.press("Sandbox");
        assert!(window.shows("Default Sandbox"));
        window.press("Logging");
        assert!(window.shows("Log Verbosity"));
        window.send(Message::PreferencesSubpageOpened(Ok(Box::new(
            Dependencies::empty_for_test("/prefixes/default"),
        ))));
        assert!(window.shows("Search dependencies…"));
        window.press("Back");
        window.press("Close");
        assert!(!window.shows("Preferences"));
    }

    #[test]
    fn logs_filter_choices_refresh_when_library_changes() {
        let mut window = window(Vec::new());
        window.send(Message::ShowLogs(Some("a".to_string())));
        assert_eq!(
            window.with(|app| app
                .logs
                .as_ref()
                .and_then(Logs::selected_game)
                .map(str::to_owned)),
            Some("a".to_string())
        );

        // Library updates with a renamed game and a second standalone game; selection stays on "a".
        let mut updated = shelf();
        updated.items.push(LibraryItem::Game(game("z", "Zelda")));
        if let LibraryItem::Game(alpha) = &mut updated.items[0] {
            alpha.title = "Alpha Remastered".to_string();
        }
        window.send(Message::Loaded(Ok(updated), Vec::new()));
        assert_eq!(
            window.with(|app| app
                .logs
                .as_ref()
                .and_then(Logs::selected_game)
                .map(str::to_owned)),
            Some("a".to_string())
        );
        assert!(window.with(|app| {
            app.logs.as_ref().is_some_and(|logs| {
                logs.has_choice_label("Alpha Remastered") && logs.has_choice_label("Zelda")
            })
        }));

        // Deleting the selected game resets the filter to All Logs.
        let mut removed = shelf();
        removed.items.remove(0);
        window.send(Message::Loaded(Ok(removed), Vec::new()));
        assert_eq!(
            window.with(|app| app
                .logs
                .as_ref()
                .and_then(Logs::selected_game)
                .map(str::to_owned)),
            None
        );
    }

    #[test]
    fn page_shortcuts_do_not_trigger_behind_modal_overlays() {
        let mut window = window(Vec::new());
        window.send(Message::Delete("a".to_string()));
        assert!(window.shows("Delete “Alpha”?"));

        window.shortcut("<Control>f");
        assert!(!window.with(|app| app.search_open));

        window.press("Cancel");
        window.shortcut("<Control>f");
        assert!(window.with(|app| app.search_open));
    }

    #[test]
    fn background_daemon_signals_do_not_trigger_idle_redraws() {
        let driver = window(Vec::new());
        let mut app = Leyen::idle(driver.sender());
        assert!(!app.update_changed(Message::Daemon(DaemonEvent::LogsAppended(42))));
        assert!(!app.update_changed(Message::Daemon(DaemonEvent::PrefixProgramsChanged(vec![]))));
        assert!(
            app.update_changed(Message::Daemon(DaemonEvent::RuntimeStatus {
                umu_ready: true,
                winetricks_ready: true,
            }))
        );
        assert!(
            !app.update_changed(Message::Daemon(DaemonEvent::RuntimeStatus {
                umu_ready: true,
                winetricks_ready: true,
            }))
        );
    }
}
