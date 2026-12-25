use std::time::Duration;

use leyen_model::runtime::{get_umu_dir, remove_umu_runtimes};
use leyen_model::tools::mangohud_available;
use leyen_model::tr;
use meridian_toolkit::prelude::*;
use meridian_toolkit::subscription;

use crate::daemon::{self, off_loop};
use crate::dependencies::{Dep, Dependencies};
use crate::desktop::{create_game_desktop_entry, remove_game_desktop_entry};
use crate::error::WindowError;
use crate::form::{Field, FolderEdit, choose, edit_folders};
use crate::game_form::GameSave;
use crate::group_form::GroupSave;
use crate::library;
use crate::logs::{Logs, Pull};
use crate::preferences::Preferences;
use crate::running;
use crate::tools::{self, Tool};

use super::{Asked, Leyen, Message, Screen};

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
                    Err(err) => self.toast(err.to_string()),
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
            Message::StopProgram(unit) => self.spawn(async move {
                Message::Told(
                    daemon::stop_prefix_program(&unit)
                        .await
                        .err()
                        .map(|err| err.to_string()),
                )
            }),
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
                self.toast(reason.to_string());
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
            Message::Chosen(_, Err(reason)) => self.toast(reason.to_string()),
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
                                .map_err(|err| WindowError::MenuEntryCreateFailed(err.to_string()))
                        } else {
                            remove_game_desktop_entry(game.leyen_id.clone())
                                .await
                                .map(|_| tr!("removed-from-menu"))
                                .map_err(|err| WindowError::MenuEntryRemoveFailed(err.to_string()))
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
                    Ok(message) => self.toast(message),
                    Err(err) => self.toast(err.to_string()),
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
                self.toast(reason.to_string());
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
                Some(Err(reason)) => self.toast(reason.to_string()),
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
            Message::PreferencesSubpageOpened(Err(reason)) => self.toast(reason.to_string()),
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
            let view = logs.view();
            windows.push(
                ExtraWindow::new("logs", tr!("window-title-logs"), move |cx| view.body(cx))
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
