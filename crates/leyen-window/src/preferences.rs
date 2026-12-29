//! The preferences: the default prefix and Proton, what a new game starts with,
//! the sandbox, the log, and repairing umu's runtime. Kept as they are changed
//! here, and written as the dialog closes.

use leyen_model::models::{GLOBAL_SETTINGS_VERSION, GlobalSettings};
use leyen_model::runtime::resolve_proton_path;
use leyen_model::tr;
use meridian_toolkit::prelude::*;

use crate::app::Message;
use crate::dependencies::Dependencies;
use crate::form::{Env, Field, ProtonChoices, browse, folders_row};
use crate::game_form::Environment;
use crate::tools::{ToolTarget, Tools, tools_section};

/// A change made in the preferences.
#[derive(Clone, Debug)]
pub enum Preferred {
    Prefix(String),
    Proton(usize),
    Env(Env, bool),
    Network(bool),
    LogErrors(bool),
    LogWarnings(bool),
    LogOperations(bool),
    Search(String),
}

#[derive(Clone, Debug)]
pub struct Preferences {
    settings: GlobalSettings,
    protons: ProtonChoices,
    proton: usize,
    environment: Environment,
    mangohud_available: bool,
    search: String,
    pub dependencies: Option<Box<Dependencies>>,
}

impl Preferences {
    pub fn new(settings: GlobalSettings, mangohud_available: bool) -> Self {
        let protons = ProtonChoices::new(&settings);
        Self {
            proton: protons.position(&settings.default_proton),
            environment: Environment::of_settings(&settings),
            protons,
            settings,
            mangohud_available,
            search: String::new(),
            dependencies: None,
        }
    }

    pub fn update(&mut self, preferred: Preferred) {
        match preferred {
            Preferred::Prefix(prefix) => self.settings.default_prefix_path = prefix,
            Preferred::Proton(at) => self.proton = at,
            Preferred::Env(env, on) => match env {
                Env::MangoHud => self.environment.mangohud = on,
                Env::Wayland => self.environment.wayland = on,
                Env::Wow64 => self.environment.wow64 = on,
                Env::Ntsync => self.environment.ntsync = on,
                Env::Hdr => self.environment.hdr = on,
                Env::ProtonLog => self.environment.proton_log = on,
            },
            Preferred::Network(on) => self.settings.global_sandbox_network = on,
            Preferred::LogErrors(on) => self.settings.log_errors = on,
            Preferred::LogWarnings(on) => self.settings.log_warnings = on,
            Preferred::LogOperations(on) => self.settings.log_operations = on,
            Preferred::Search(text) => self.search = text,
        }
    }

    pub fn chosen(&mut self, field: Field, path: String) {
        if field == Field::Prefix {
            self.settings.default_prefix_path = path;
        }
    }

    pub fn folders_mut(&mut self) -> &mut Vec<leyen_model::models::SandboxFolder> {
        &mut self.settings.global_sandbox_folders
    }

    pub fn tool_target(&self) -> ToolTarget {
        ToolTarget {
            prefix: self.settings.default_prefix_path.clone(),
            proton: resolve_proton_path(&self.protons.value(self.proton)).unwrap_or_default(),
        }
    }

    /// The settings as they stand now, to be written.
    pub fn settings(&self) -> GlobalSettings {
        GlobalSettings {
            version: GLOBAL_SETTINGS_VERSION,
            default_proton: self.protons.value(self.proton),
            global_mangohud: self.mangohud_available && self.environment.mangohud,
            global_wayland: self.environment.wayland,
            global_wow64: self.environment.wow64,
            global_ntsync: self.environment.ntsync,
            global_hdr: self.environment.hdr,
            global_proton_log: self.environment.proton_log,
            global_sandbox_folders: self
                .settings
                .global_sandbox_folders
                .iter()
                .filter(|folder| !folder.path.trim().is_empty())
                .cloned()
                .collect(),
            ..self.settings.clone()
        }
    }

    pub fn dialog(&self) -> View<Message> {
        let switch = |title: String, subtitle: String, on: bool, flip: Preferred| {
            switch_row(title, on, Message::Preferred(flip)).subtitle(subtitle)
        };
        let general = vec![
            section(tr!("default-paths")).rows([
                View::from(
                    entry_row(
                        tr!("default-prefix-path"),
                        entry(&self.settings.default_prefix_path)
                            .on_input(|text| Message::Preferred(Preferred::Prefix(text))),
                    )
                    .suffix(browse(Field::Prefix, tr!("browse-prefix-folder"))),
                ),
                combo_row(
                    tr!("default-proton"),
                    &self.protons.names,
                    self.proton,
                    |at| Message::Preferred(Preferred::Proton(at)),
                )
                .into(),
            ]),
            tools_section(
                &Tools::Shown,
                Some(tr!("preferences-tools-description")),
                Some((
                    tr!("open-default-prefix"),
                    self.settings.default_prefix_path.clone(),
                )),
            ),
            section(tr!("section-maintenance")).rows([expander_row(
                tr!("repair-runtime"),
                [list_row(tr!("reset-umu-runtime"))
                    .subtitle(tr!("reset-umu-runtime-subtitle"))
                    .suffix(
                        button(tr!("reset"))
                            .destructive()
                            .on_press(Message::ResetRuntime),
                    )],
            )
            .subtitle(tr!("repair-runtime-subtitle"))]),
        ];
        let environment = vec![
            section(tr!("new-game-defaults"))
                .description(tr!("new-game-defaults-description"))
                .rows(self.environment.rows(self.mangohud_available, |env, on| {
                    Message::Preferred(Preferred::Env(env, on))
                })),
        ];
        let sandbox = vec![
            section(tr!("default-sandbox"))
                .description(tr!("default-sandbox-description"))
                .rows([
                    View::from(switch(
                        tr!("network-access"),
                        tr!("preferences-network-subtitle"),
                        self.settings.global_sandbox_network,
                        Preferred::Network(!self.settings.global_sandbox_network),
                    )),
                    folders_row(&self.settings.global_sandbox_folders),
                ]),
        ];
        let logging = vec![
            section(tr!("log-verbosity"))
                .description(tr!("log-verbosity-description"))
                .rows([
                    switch(
                        tr!("log-errors"),
                        tr!("log-errors-subtitle"),
                        self.settings.log_errors,
                        Preferred::LogErrors(!self.settings.log_errors),
                    ),
                    switch(
                        tr!("log-warnings"),
                        tr!("log-warnings-subtitle"),
                        self.settings.log_warnings,
                        Preferred::LogWarnings(!self.settings.log_warnings),
                    ),
                    switch(
                        tr!("log-operations"),
                        tr!("log-operations-subtitle"),
                        self.settings.log_operations,
                        Preferred::LogOperations(!self.settings.log_operations),
                    ),
                ]),
        ];
        let dialog = settings_dialog(tr!("preferences"), Message::ClosePreferences)
            .page(tr!("section-general"), general)
            .page(tr!("section-games"), environment)
            .page(tr!("section-sandbox"), sandbox)
            .page(tr!("section-logging"), logging)
            .search(self.search.clone(), |text| {
                Message::Preferred(Preferred::Search(text))
            });
        match &self.dependencies {
            Some(deps) => dialog
                .subpage(
                    tr!("manage-dependencies"),
                    Message::ClosePreferencesSubpage,
                    deps.subpage_content(),
                )
                .into(),
            None => dialog.into(),
        }
    }
}
