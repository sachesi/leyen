//! The dependency manager of a prefix: winetricks components by category, the
//! installed ones first. A page pushed over the form that opened it. One
//! operation runs at a time; leaving the page does not stop it, and the page
//! follows it again when opened.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use leyen_ipc::DepJob;
use leyen_model::deps::{
    DEP_CATEGORY_ORDER, DEP_PROFILES, DepProfile, find_installed_dependents, get_dep_profile,
    get_installed_dep, read_prefix_dep_state_checked,
};
use leyen_model::paths::get_data_dir;
use leyen_model::tr;
use meridian_toolkit::prelude::*;

use crate::app::Message;
use crate::daemon::{self, DaemonEvent, off_loop};
use crate::error::{DaemonError, WindowError};
use crate::library::{FloatingSearch, floating_search_pill};

/// Search input key for Ctrl+F focus on the Dependencies page.
pub const SEARCH: &str = "deps-search";
/// Bottom scroll clearance for the floating search pill inside the Preferences
/// subpage (34 px pill + 12 px bottom inset + 12 px gap).
const SUBPAGE_SEARCH_CLEARANCE: f32 = 58.0;

/// Backstop for a job whose daemon dies without ever sending `DepFinished`,
/// `DaemonRestarted`, or `Error`: without this the row would spin forever.
/// Counted from the job's last progress, and longer than the daemon can go
/// without one: a download may retry for about 20 minutes, a command runs for
/// up to 10. A .NET install as a whole takes longer than any fixed limit.
pub const DEP_JOB_TIMEOUT: Duration = Duration::from_secs(25 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Install,
    Reinstall,
    Remove,
}

/// What the page is told.
#[derive(Clone, Debug)]
pub enum Dep {
    Search(String),
    Run(Operation, &'static str),
    Cancel,
    /// What the prefix has installed, read again.
    Read(Result<Installed, WindowError>),
    /// The daemon took the job, or said why not.
    Started(Result<String, DaemonError>),
    /// Removing `dep_id` was confirmed, with what removing it does.
    ConfirmRemove(&'static str, String),
    Confirmed,
    Dismissed,
    Check,
}

/// A component as the prefix has it.
#[derive(Clone, Debug, Default)]
pub struct Component {
    pub installed: bool,
    pub integrated: bool,
    /// The installed components that need it, which keep it from being removed.
    pub dependents: Vec<String>,
}

/// What the prefix has installed, by component id.
#[derive(Clone, Debug, Default)]
pub struct Installed {
    pub components: HashMap<&'static str, Component>,
    pub count: usize,
}

/// The operation running on the page's prefix.
#[derive(Clone, Debug)]
pub struct Job {
    pub id: Option<String>,
    pub dep_id: &'static str,
    pub operation: Operation,
    pub progress: String,
    pub canceling: bool,
    pub heard: Instant,
}

#[derive(Clone, Debug)]
pub struct Dependencies {
    pub prefix: String,
    proton: String,
    installed: Installed,
    search: String,
    pub job: Option<Job>,
    confirm: Option<(&'static str, String)>,
}

fn category_position(category: &str) -> usize {
    DEP_CATEGORY_ORDER
        .iter()
        .position(|candidate| *candidate == category)
        .unwrap_or(usize::MAX)
}

/// Reads what `prefix` has installed, off the loop.
pub async fn read_installed(prefix: String) -> Result<Installed, WindowError> {
    off_loop(move || {
        let state = read_prefix_dep_state_checked(&prefix).map_err(|e| {
            log::warn!("dependency state of the prefix cannot be read: {e}");
            WindowError::PrefixDepsDamaged
        })?;
        let components = DEP_PROFILES
            .iter()
            .map(|profile| {
                let info = state.installed.get(profile.id);
                let dependents = find_installed_dependents(&state, profile.id)
                    .into_iter()
                    .map(|dependent| {
                        get_dep_profile(&dependent)
                            .map(|profile| profile.name.to_string())
                            .unwrap_or(dependent)
                    })
                    .collect();
                (
                    profile.id,
                    Component {
                        installed: info.is_some(),
                        integrated: info.is_some_and(|info| info.is_prefix_integration()),
                        dependents,
                    },
                )
            })
            .collect();
        Ok(Installed {
            components,
            count: state.installed.len(),
        })
    })
    .await
    .unwrap_or(Err(WindowError::BackgroundTaskFailed))
}

impl Dependencies {
    /// The page for `prefix`, or why it cannot be opened now. An empty prefix means
    /// the default one.
    pub async fn open(prefix: String, proton: String) -> Result<Self, WindowError> {
        if !daemon::running_games_snapshot().await.is_empty() {
            return Err(WindowError::CloseGamesBeforeDeps);
        }
        let prefix = if prefix.trim().is_empty() {
            let default = daemon::load_settings().await.default_prefix_path;
            if default.is_empty() {
                get_data_dir()
                    .join("prefixes")
                    .join("default")
                    .to_string_lossy()
                    .into_owned()
            } else {
                default
            }
        } else {
            prefix
        };
        let running = running_job(&prefix).await;
        let installed = read_installed(prefix.clone()).await?;
        let mut page = Self {
            prefix,
            proton,
            installed,
            search: String::new(),
            job: None,
            confirm: None,
        };
        if let Some(job) = running
            && let Some(profile) = get_dep_profile(&job.dep_id)
        {
            let installed = page.component(profile.id).installed;
            let operation = match (job.install, installed) {
                (false, _) => Operation::Remove,
                (true, true) => Operation::Reinstall,
                (true, false) => Operation::Install,
            };
            // Its row may be anywhere in the list, and the search is locked while
            // a job runs: show it alone.
            page.search = profile.name.to_string();
            page.job = Some(Job {
                id: Some(job.job_id),
                dep_id: profile.id,
                operation,
                progress: String::new(),
                canceling: false,
                heard: Instant::now(),
            });
        }
        Ok(page)
    }

    #[cfg(test)]
    pub fn empty_for_test(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            proton: String::new(),
            installed: Installed::default(),
            search: String::new(),
            job: None,
            confirm: None,
        }
    }

    fn component(&self, id: &str) -> Component {
        self.installed
            .components
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    /// What the page does with `dep`: the work to start, if any.
    pub fn update(&mut self, dep: Dep) -> Option<Work> {
        match dep {
            Dep::Search(text) => self.search = text,
            Dep::Run(operation, dep_id) => {
                if self.job.is_some() {
                    return None;
                }
                if operation == Operation::Remove {
                    let dependents = self.component(dep_id).dependents;
                    if !dependents.is_empty() {
                        return Some(Work::Toast(tr!(
                            "required-by",
                            dependents = dependents.join(", ")
                        )));
                    }
                    return Some(Work::Detail(self.prefix.clone(), dep_id));
                }
                return Some(self.start(operation, dep_id));
            }
            Dep::ConfirmRemove(dep_id, detail) => self.confirm = Some((dep_id, detail)),
            Dep::Confirmed => {
                if let Some((dep_id, _)) = self.confirm.take() {
                    return Some(self.start(Operation::Remove, dep_id));
                }
            }
            Dep::Dismissed => self.confirm = None,
            Dep::Started(Ok(job_id)) => {
                if let Some(job) = &mut self.job {
                    job.id = Some(job_id);
                    job.heard = Instant::now();
                }
            }
            Dep::Started(Err(reason)) => return self.finish(false, Some(reason.to_string())),
            Dep::Cancel => {
                if let Some(job) = &mut self.job
                    && let Some(id) = job.id.clone()
                {
                    job.canceling = true;
                    return Some(Work::Cancel(id));
                }
            }
            Dep::Read(Ok(installed)) => self.installed = installed,
            Dep::Read(Err(reason)) => return Some(Work::Toast(reason.to_string())),
            Dep::Check => {
                if self
                    .job
                    .as_ref()
                    .is_some_and(|job| job.heard.elapsed() >= DEP_JOB_TIMEOUT)
                {
                    return self.finish(false, Some(tr!("daemon-timeout-deps")));
                }
            }
        }
        None
    }

    fn start(&mut self, operation: Operation, dep_id: &'static str) -> Work {
        self.job = Some(Job {
            id: None,
            dep_id,
            operation,
            progress: String::new(),
            canceling: false,
            heard: Instant::now(),
        });
        Work::Start {
            prefix: self.prefix.clone(),
            proton: self.proton.clone(),
            dep_id,
            install: operation != Operation::Remove,
        }
    }

    /// Follows the daemon's events for the job running. Returns whether the
    /// rendered dependencies state changed and any follow-up work to start.
    pub fn heard(&mut self, event: &DaemonEvent) -> (bool, Option<Work>) {
        let Some(job) = self.job.as_mut() else {
            return (false, None);
        };
        match event {
            DaemonEvent::DepProgress { job_id, msg } if job.id.as_ref() == Some(job_id) => {
                job.heard = Instant::now();
                let changed = job.progress != *msg;
                job.progress.clone_from(msg);
                (changed, None)
            }
            DaemonEvent::DepFinished {
                job_id,
                success,
                message,
            } if job.id.as_ref() == Some(job_id) => {
                let note = (!message.is_empty()).then(|| message.clone());
                (true, self.finish(*success, note))
            }
            DaemonEvent::DaemonRestarted => (
                true,
                self.finish(false, Some(tr!("daemon-restarted-outcome-unknown"))),
            ),
            DaemonEvent::Error(message) => (true, self.finish(false, Some(message.clone()))),
            _ => (false, None),
        }
    }

    /// Ends the job: what the prefix has is read again and the outcome told.
    fn finish(&mut self, success: bool, note: Option<String>) -> Option<Work> {
        let job = self.job.take()?;
        let name = get_dep_profile(job.dep_id).map_or(job.dep_id, |profile| profile.name);
        let message = match (job.operation, success, note) {
            (Operation::Install, true, Some(note)) => {
                tr!("dep-installed-notice", name = name, notice = &note)
            }
            (Operation::Install, true, None) => tr!("dep-installed", name = name),
            (Operation::Reinstall, true, Some(note)) => {
                tr!("dep-reinstalled-notice", name = name, notice = &note)
            }
            (Operation::Reinstall, true, None) => tr!("dep-reinstalled", name = name),
            (Operation::Remove, true, Some(note)) => {
                tr!("item-removed-notice", name = name, notice = &note)
            }
            (Operation::Remove, true, None) => tr!("item-removed", name = name),
            (_, false, Some(reason)) => reason,
            (Operation::Install, false, None) => tr!("installation-failed"),
            (Operation::Reinstall, false, None) => tr!("reinstall-failed"),
            (Operation::Remove, false, None) => tr!("removal-failed"),
        };
        Some(Work::Finished(self.prefix.clone(), message))
    }

    fn row(&self, profile: &'static DepProfile) -> View<Message> {
        let component = self.component(profile.id);
        let dep = |dep: Dep| Message::Dep(dep);
        let row = list_row(profile.name);
        let row = match &self.job {
            Some(job) if job.dep_id == profile.id => {
                let status = if job.canceling {
                    tr!("canceling")
                } else if !job.progress.is_empty() {
                    job.progress.clone()
                } else {
                    match job.operation {
                        Operation::Install => tr!("installing"),
                        Operation::Reinstall => tr!("reinstalling"),
                        Operation::Remove => tr!("removing"),
                    }
                };
                let row = row.subtitle(status).suffix(spinner().min_size(16.0, 16.0));
                if job.operation == Operation::Remove {
                    row
                } else {
                    row.suffix(
                        icon_button("process-stop-symbolic", tr!("cancel"))
                            .destructive()
                            .enabled(!job.canceling && job.id.is_some())
                            .on_press(dep(Dep::Cancel)),
                    )
                }
            }
            _ if component.installed => {
                let label = if component.integrated {
                    tr!("dep-badge-integrated")
                } else {
                    tr!("dep-badge-installed")
                };
                let busy = self.job.is_some();
                let remove_tip = if component.dependents.is_empty() {
                    tr!("remove-component")
                } else {
                    tr!("required-by", dependents = component.dependents.join(", "))
                };
                row.suffix(badge(label, BadgeKind::Success))
                    .suffix(
                        icon_button("view-refresh-symbolic", tr!("reinstall"))
                            .flat()
                            .enabled(!busy)
                            .on_press(dep(Dep::Run(Operation::Reinstall, profile.id))),
                    )
                    .suffix(
                        icon_button("user-trash-symbolic", remove_tip)
                            .flat()
                            .enabled(!busy)
                            .on_press(dep(Dep::Run(Operation::Remove, profile.id))),
                    )
            }
            _ => row.suffix(
                button(tr!("install"))
                    .enabled(self.job.is_none())
                    .on_press(dep(Dep::Run(Operation::Install, profile.id))),
            ),
        };
        row.key(profile.id).into()
    }

    #[cfg(test)]
    pub fn has_search(&self) -> bool {
        !self.search.is_empty()
    }

    pub fn subtitle(&self) -> String {
        if self.installed.count == 0 {
            tr!("no-components-installed")
        } else {
            let count = u32::try_from(self.installed.count).unwrap_or(u32::MAX);
            tr!("components-installed-count", count = count)
        }
    }

    fn search_pill(&self, pill_key: &'static str) -> View<Message> {
        let on_escape = (!self.search.is_empty() && self.job.is_none())
            .then(|| Message::Dep(Dep::Search(String::new())));
        floating_search_pill(
            FloatingSearch {
                text: &self.search,
                placeholder: tr!("search-dependencies-placeholder"),
                field_key: SEARCH,
                pill_key,
                autofocus: false,
                enabled: self.job.is_none(),
                on_escape,
            },
            |text| Message::Dep(Dep::Search(text)),
        )
    }

    fn grouped_rows(&self) -> Vec<(String, Vec<View<Message>>)> {
        let query = self.search.trim().to_lowercase();
        let matches = |profile: &DepProfile| {
            query.is_empty()
                || profile.name.to_lowercase().contains(&query)
                || profile.id.contains(&query)
        };
        let mut profiles: Vec<&'static DepProfile> = DEP_PROFILES
            .iter()
            .filter(|profile| matches(profile))
            .collect();
        profiles.sort_by(|left, right| {
            category_position(left.category)
                .cmp(&category_position(right.category))
                .then(left.name.cmp(right.name))
        });
        let mut groups: Vec<(String, Vec<View<Message>>)> = Vec::new();
        let installed = |profile: &DepProfile| self.component(profile.id).installed;
        let installed_rows: Vec<View<Message>> = profiles
            .iter()
            .filter(|profile| installed(profile))
            .map(|profile| self.row(profile))
            .collect();
        if !installed_rows.is_empty() {
            groups.push((tr!("dep-section-installed"), installed_rows));
        }
        for profile in profiles.iter().filter(|profile| !installed(profile)) {
            match groups
                .iter_mut()
                .find(|(title, _)| title == profile.category)
            {
                Some((_, rows)) => rows.push(self.row(profile)),
                None => groups.push((profile.category.to_string(), vec![self.row(profile)])),
            }
        }
        groups
    }

    fn no_results_state(&self) -> EmptyState<Message> {
        let state = empty_state("edit-find-symbolic", tr!("no-results-title"))
            .description(tr!("no-results-dependencies"));
        if self.search.trim().is_empty() || self.job.is_some() {
            state
        } else {
            state.action(
                tr!("clear-search"),
                Message::Dep(Dep::Search(String::new())),
            )
        }
    }

    fn sections_from(groups: Vec<(String, Vec<View<Message>>)>) -> Sections<Message> {
        let parts: Vec<View<Message>> = groups
            .into_iter()
            .map(|(title, rows)| {
                section(title.clone())
                    .content(card_list(rows).animated())
                    .key(title)
                    .into()
            })
            .collect();
        sections(parts)
    }

    /// Body for [`SettingsDialog::subpage`]: inner scroll with full-bleed
    /// content flowing behind a floating bottom search pill.
    pub fn subpage_content(&self) -> View<Message> {
        let groups = self.grouped_rows();
        let body: View<Message> = if groups.is_empty() {
            self.no_results_state()
                .margin(Insets {
                    bottom: SUBPAGE_SEARCH_CLEARANCE,
                    ..Insets::default()
                })
                .into()
        } else {
            scroll(
                Axis::Down,
                Self::sections_from(groups).margin(Insets {
                    top: 8.0,
                    ..Insets::default()
                }),
            )
            .scroll_insets(0.0, SUBPAGE_SEARCH_CLEARANCE)
            .expand()
            .into()
        };
        let search = self
            .search_pill("deps-subpage-search-pill")
            .margin(Insets {
                right: 16.0,
                bottom: 12.0,
                left: 16.0,
                ..Insets::default()
            })
            .align(Align::Fill, Align::End);
        overlay![body, search].expand().into()
    }

    pub fn confirm_alert(&self) -> Option<View<Message>> {
        let (dep_id, detail) = self.confirm.as_ref()?;
        let name = get_dep_profile(dep_id).map_or(*dep_id, |profile| profile.name);
        Some(
            alert(tr!("remove-dep-heading", name = name))
                .body(detail.clone())
                .answer(tr!("cancel"), Answer::Plain, Message::Dep(Dep::Dismissed))
                .answer(
                    tr!("remove"),
                    Answer::Destructive,
                    Message::Dep(Dep::Confirmed),
                )
                .escape(Message::Dep(Dep::Dismissed))
                .into(),
        )
    }

    pub fn page(&self) -> Page<Message> {
        let groups = self.grouped_rows();
        let page = if groups.is_empty() {
            Page::new(self.no_results_state()).under_toolbar()
        } else {
            Page::scrolled(Self::sections_from(groups))
        };
        page.key("dependencies")
            .bottom_bar(self.search_pill("deps-search-pill"))
            .title(tr!("manage-dependencies"))
            .subtitle(self.subtitle())
    }
}

/// What the app starts for the page.
#[derive(Clone, Debug)]
pub enum Work {
    Toast(String),
    Start {
        prefix: String,
        proton: String,
        dep_id: &'static str,
        install: bool,
    },
    Cancel(String),
    /// Reads what removing `dep_id` from the prefix does, to ask first.
    Detail(String, &'static str),
    /// The job ended: read the prefix again and tell this.
    Finished(String, String),
}

/// What removing `dep_id` from `prefix` does, for the question asked first.
pub async fn removal_detail(prefix: String, dep_id: &'static str) -> String {
    off_loop(move || get_installed_dep(&prefix, dep_id).map(|installed| installed.removal_detail()))
        .await
        .flatten()
        .unwrap_or_else(|| tr!("dep-remove-tracking-only"))
}

/// The job running on `prefix`, started here earlier or by anyone else; the
/// daemon runs one at a time per prefix.
async fn running_job(prefix: &str) -> Option<DepJob> {
    let prefix = prefix.to_string();
    let jobs = daemon::dep_jobs().await;
    off_loop(move || {
        let canonical = |path: &str| std::fs::canonicalize(path).ok();
        let own = canonical(&prefix)?;
        jobs.into_iter()
            .find(|job| canonical(&job.prefix).as_ref() == Some(&own))
    })
    .await
    .flatten()
}
