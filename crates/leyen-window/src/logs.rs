//! The log window: what the daemon and the games print, live, for every game or
//! one of them. One pull from the daemon runs at a time, so a full rebuild and an
//! incremental append never overlap and the offset never runs backwards.

use std::collections::VecDeque;
use std::rc::Rc;

use leyen_ipc::LogEntry;
use leyen_model::models::LibraryItem;
use leyen_model::tr;
use meridian_toolkit::prelude::*;

use crate::app::Message;
use crate::daemon;

/// The daemon keeps a bounded ring; the window keeps as many lines at most, so a
/// chatty game cannot grow every later append.
const MAX_VIEW_LINES: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pull {
    Full,
    Incremental,
}

/// What the log window is told.
#[derive(Clone, Debug)]
pub enum Log {
    Filter(usize),
    Copy,
    Clear,
    Cleared,
    FollowLatest,
    Pulled {
        full: bool,
        next: u64,
        entries: Vec<LogEntry>,
    },
    Scrolled(ScrollBounds),
}

pub struct Logs {
    /// The games the log can be shown for, after "All Logs".
    choices: Vec<(Option<String>, String)>,
    selected: usize,
    lines: Rc<VecDeque<String>>,
    offset: u64,
    pulling: Option<Task>,
    queued: Option<Pull>,
    /// Whether new lines bring the end into sight.
    follow: bool,
    /// Last reported scroll offset, to distinguish user upward scrolls from appends.
    last_offset: f32,
    /// Bumped each time the log moves to its end by itself.
    generation: u64,
    clearing: Option<Task>,
}

impl Logs {
    /// The log of every game in `library`, shown for `game_id` when given.
    pub fn new(library: &[LibraryItem], game_id: Option<&str>) -> Self {
        let mut logs = Self {
            choices: build_choices(library),
            selected: 0,
            lines: Rc::new(VecDeque::new()),
            offset: 0,
            pulling: None,
            queued: None,
            follow: true,
            last_offset: 0.0,
            generation: 0,
            clearing: None,
        };
        logs.select(game_id);
        logs
    }

    /// Refreshes the game filter list after a library change, preserving the
    /// selected game if it still exists. Returns `true` when the selected game
    /// disappeared and fell back to "All Logs".
    pub fn sync_library(&mut self, library: &[LibraryItem]) -> bool {
        let previous = self.selected_game().map(str::to_owned);
        self.choices = build_choices(library);
        self.select(previous.as_deref());
        previous.is_some() && self.selected_game().is_none()
    }

    /// Shows the log of `game_id`, or of all of them.
    pub fn select(&mut self, game_id: Option<&str>) {
        self.selected = self
            .choices
            .iter()
            .position(|(id, _)| id.as_deref() == game_id)
            .unwrap_or(0);
    }

    pub fn selected_game(&self) -> Option<&str> {
        self.choices
            .get(self.selected)
            .and_then(|(id, _)| id.as_deref())
    }

    #[cfg(test)]
    pub fn has_choice_label(&self, label: &str) -> bool {
        self.choices.iter().any(|(_, text)| text == label)
    }

    /// Asks the daemon for lines: all of them, or those after the last pulled.
    /// A pull asked for while one runs waits, and a burst collapses into its
    /// strongest.
    pub fn request(&mut self, pull: Pull, sender: &Sender<Message>) {
        if self.pulling.is_some() {
            self.queued = Some(match (self.queued, pull) {
                (Some(Pull::Full), _) | (_, Pull::Full) => Pull::Full,
                _ => Pull::Incremental,
            });
            return;
        }
        let offset = self.offset;
        self.pulling = Some(sender.spawn(async move {
            let since = match pull {
                Pull::Full => 0,
                Pull::Incremental => offset,
            };
            let (mut next, mut entries) = daemon::get_logs(since).await;
            // An offset running backwards means the daemon restarted (its
            // counter is per instance): start over from its first line.
            let restart = pull == Pull::Incremental && next < offset;
            if restart {
                (next, entries) = daemon::get_logs(0).await;
            }
            Message::Log(Log::Pulled {
                full: restart || pull == Pull::Full,
                next,
                entries,
            })
        }));
    }

    /// Applies `log` and returns whether the rendered log view changed.
    pub fn update(&mut self, log: Log, sender: &Sender<Message>) -> bool {
        match log {
            Log::Filter(at) => {
                let changed = self.selected != at || !self.follow;
                self.selected = at;
                self.follow = true;
                self.request(Pull::Full, sender);
                changed
            }
            Log::Copy => {
                if !self.lines.is_empty() {
                    let joined: String = self
                        .lines
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join("\n");
                    sender.copy_text(joined);
                    sender.toast_on("logs", tr!("logs-copied"));
                }
                false
            }
            Log::Clear => {
                self.clearing = Some(sender.spawn(async {
                    daemon::clear_logs().await;
                    Message::Log(Log::Cleared)
                }));
                false
            }
            Log::Cleared => {
                self.clearing = None;
                let changed = !self.follow;
                self.follow = true;
                self.request(Pull::Full, sender);
                changed
            }
            Log::FollowLatest => {
                self.follow = true;
                self.generation += 1;
                true
            }
            Log::Pulled {
                full,
                next,
                entries,
            } => {
                self.pulling = None;
                let had_lines = !self.lines.is_empty();
                if full {
                    Rc::make_mut(&mut self.lines).clear();
                    self.last_offset = 0.0;
                }
                let appended = self.append(&entries);
                self.offset = next;
                if let Some(pull) = self.queued.take() {
                    self.request(pull, sender);
                }
                appended || (full && had_lines)
            }
            Log::Scrolled(bounds) => self.on_scrolled(bounds),
        }
    }

    pub fn on_scrolled(&mut self, bounds: ScrollBounds) -> bool {
        let was = self.follow;
        if bounds.at_end {
            self.follow = true;
        } else if bounds.offset < self.last_offset {
            self.follow = false;
        }
        self.last_offset = bounds.offset;
        self.follow != was
    }

    fn append(&mut self, entries: &[LogEntry]) -> bool {
        let filter = self.selected_game().map(str::to_owned);
        let mut added = false;
        for entry in entries
            .iter()
            .filter(|entry| filter.as_ref().is_none_or(|id| &entry.game_id == id))
        {
            // RFC3339 local timestamp → wall-clock "HH:MM:SS"; the date is noise
            // in a live log view.
            let time = entry.timestamp.get(11..19).unwrap_or(&entry.timestamp);
            let lines = Rc::make_mut(&mut self.lines);
            lines.push_back(format!("[{time}] {}", entry.line));
            if lines.len() > MAX_VIEW_LINES {
                lines.pop_front();
            }
            added = true;
        }
        if self.follow && added {
            self.generation += 1;
        }
        added
    }

    pub fn view(&self) -> LogsView {
        LogsView {
            labels: self
                .choices
                .iter()
                .map(|(_, label)| label.clone())
                .collect(),
            selected: self.selected,
            lines: Rc::clone(&self.lines),
            follow: self.follow,
            generation: self.generation,
        }
    }
}

pub struct LogsView {
    labels: Vec<String>,
    selected: usize,
    lines: Rc<VecDeque<String>>,
    follow: bool,
    generation: u64,
}

impl LogsView {
    pub fn body(&self, cx: &Context) -> Body<Message> {
        let filter = card_list([combo_row(
            tr!("section-game"),
            &self.labels,
            self.selected,
            |at| Message::Log(Log::Filter(at)),
        )])
        .margin(Insets {
            top: 4.0,
            right: 16.0,
            bottom: 8.0,
            left: 16.0,
        });
        let page = if self.lines.is_empty() {
            Page::scrolled(
                empty_state("utilities-terminal-symbolic", tr!("no-logs-title"))
                    .description(tr!("no-logs-description"))
                    .margin(Insets::all(16.0)),
            )
            .pinned(filter)
        } else {
            let lines = Rc::clone(&self.lines);
            let count = lines.len();
            let list = lazy_list(count, 20.0, move |at| {
                label(lines[at].clone())
                    .font(Font::MONOSPACE)
                    .wrap()
                    .selectable()
                    .align(Align::Start, Align::Start)
                    .margin(Insets {
                        top: 2.0,
                        right: 16.0,
                        bottom: 2.0,
                        left: 16.0,
                    })
            })
            .margin(Insets::y(8.0));
            let list = if self.follow {
                list.scroll_to(count.saturating_sub(1), self.generation)
            } else {
                list
            };
            let toolbar_h = meridian_toolkit::toolbar_height(cx.style().corner_scale);
            let scroller = scroll(Axis::Down, list)
                .scroll_insets(toolbar_h, cx.bottom_clearance())
                .pinned_header(filter)
                .on_scrolled_bounds(|bounds| Message::Log(Log::Scrolled(bounds)))
                .expand();
            Page::new(scroller).under_toolbar()
        };
        let page = page.title(tr!("logs"));
        let page = if !self.follow && !self.lines.is_empty() {
            page.action(
                icon_button("go-down-symbolic", tr!("follow-latest"))
                    .on_press(Message::Log(Log::FollowLatest)),
            )
        } else {
            page
        };
        let page = page
            .action(
                icon_button("edit-copy-symbolic", tr!("copy-logs"))
                    .enabled(!self.lines.is_empty())
                    .on_press(Message::Log(Log::Copy)),
            )
            .action(
                icon_button("edit-clear-symbolic", tr!("clear-logs"))
                    .enabled(!self.lines.is_empty())
                    .on_press(Message::Log(Log::Clear)),
            );
        Body::page(page).on_close(Message::CloseLogs)
    }
}

fn build_choices(library: &[LibraryItem]) -> Vec<(Option<String>, String)> {
    let mut choices = vec![(None, tr!("all-logs"))];
    for item in library {
        match item {
            LibraryItem::Game(game) => choices.push((Some(game.id.clone()), game.title.clone())),
            LibraryItem::Group(group) => {
                for game in &group.games {
                    choices.push((
                        Some(game.id.clone()),
                        format!("{}: {}", group.title, game.title),
                    ));
                }
            }
        }
    }
    choices
}
