//! Adding a game, or editing one: its executable, prefix, Proton and environment,
//! and, once it exists, the tools for its prefix, its menu entry and deleting it.

use leyen_model::library::{
    find_game_by_leyen_id, generate_unique_leyen_id, insert_game, remove_game, replace_game,
    umu_game_id,
};
use leyen_model::models::{Game, GameGroup, GlobalSettings, NetworkAccess, SandboxFolder};
use leyen_model::runtime::resolve_proton_path;
use leyen_model::tr;
use meridian_toolkit::prelude::*;

use crate::app::Message;
use crate::daemon;
use crate::desktop::{create_game_desktop_entry, update_game_desktop_entry_if_present};
use crate::error::WindowError;
use crate::form::{
    Edit, Env, Field, IconBackup, NETWORK_CHOICES, PrefixSuggestion, ProtonChoices,
    apply_game_icon, browse, folders_row, network_row,
};
use crate::icons::game_icon_path;
use crate::tools::{ToolTarget, Tools, tools_section};

/// The switches a game starts with and keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    pub mangohud: bool,
    pub wayland: bool,
    pub wow64: bool,
    pub ntsync: bool,
    pub hdr: bool,
    pub proton_log: bool,
}

impl Environment {
    fn set(&mut self, env: Env, on: bool) {
        match env {
            Env::MangoHud => self.mangohud = on,
            Env::Wayland => self.wayland = on,
            Env::Wow64 => self.wow64 = on,
            Env::Ntsync => self.ntsync = on,
            Env::Hdr => self.hdr = on,
            Env::ProtonLog => self.proton_log = on,
        }
    }

    pub fn of_settings(settings: &GlobalSettings) -> Self {
        Self {
            mangohud: settings.global_mangohud,
            wayland: settings.global_wayland,
            wow64: settings.global_wow64,
            ntsync: settings.global_ntsync,
            hdr: settings.global_hdr,
            proton_log: settings.global_proton_log,
        }
    }

    /// Its switch rows, MangoHud only where it is installed.
    pub fn rows(
        self,
        mangohud_available: bool,
        told: fn(Env, bool) -> Message,
    ) -> Vec<View<Message>> {
        let row = |title: String, env: Env, on: bool| -> View<Message> {
            switch_row(title, on, told(env, !on)).into()
        };
        let mut rows = Vec::new();
        if mangohud_available {
            rows.push(row(tr!("env-mangohud"), Env::MangoHud, self.mangohud));
        }
        rows.extend([
            row(tr!("env-wayland"), Env::Wayland, self.wayland),
            row(tr!("env-wow64"), Env::Wow64, self.wow64),
            row(tr!("env-ntsync"), Env::Ntsync, self.ntsync),
            row(tr!("env-hdr"), Env::Hdr, self.hdr),
            row(tr!("env-proton-log"), Env::ProtonLog, self.proton_log),
        ]);
        rows
    }
}

/// Snapshot of editable fields at open, used to detect unsaved changes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    title: String,
    exe: String,
    game_dir: String,
    selected_group: usize,
    custom_icon: bool,
    icon: String,
    custom_prefix: bool,
    prefix: String,
    proton: usize,
    custom_proton: bool,
    args: String,
    environment: Environment,
    network: NetworkAccess,
    folders: Vec<SandboxFolder>,
}

/// A game being added, or edited when `original` is one.
#[derive(Clone, Debug)]
pub struct GameForm {
    pub original: Option<Game>,
    /// The group the game was originally in (if any).
    pub original_group: Option<GameGroup>,
    /// All groups available in the library, for choosing or moving the game's group.
    available_groups: Vec<GameGroup>,
    /// Selected index in `[None, group_0, group_1, ...]`.
    selected_group: usize,
    settings: GlobalSettings,
    protons: ProtonChoices,
    mangohud_available: bool,
    leyen_id: String,
    title: String,
    exe: String,
    game_dir: String,
    custom_icon: bool,
    icon: String,
    custom_prefix: bool,
    prefix: String,
    suggestion: PrefixSuggestion,
    proton: usize,
    custom_proton: bool,
    /// The Proton picked before "Custom Proton" was switched off.
    stored_proton: usize,
    args: String,
    environment: Environment,
    network: NetworkAccess,
    pub folders: Vec<SandboxFolder>,
    /// Whether the game has a menu entry; `None` while adding it.
    pub menu_entry: Option<bool>,
    pub saving: bool,
    tried_save: bool,
    initial: Snapshot,
}

impl GameForm {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            title: self.title.clone(),
            exe: self.exe.clone(),
            game_dir: self.game_dir.clone(),
            selected_group: self.selected_group,
            custom_icon: self.custom_icon,
            icon: self.icon.clone(),
            custom_prefix: self.custom_prefix,
            prefix: self.prefix.clone(),
            proton: self.proton,
            custom_proton: self.custom_proton,
            args: self.args.clone(),
            environment: self.environment,
            network: self.network,
            folders: self.folders.clone(),
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.snapshot() != self.initial
    }

    /// The currently selected group (if any).
    pub fn selected_group_ref(&self) -> Option<&GameGroup> {
        self.selected_group
            .checked_sub(1)
            .and_then(|at| self.available_groups.get(at))
    }

    /// A new game, in `group` when given, with `leyen_id`.
    pub fn adding(
        settings: GlobalSettings,
        group: Option<GameGroup>,
        available_groups: Vec<GameGroup>,
        leyen_id: String,
        mangohud_available: bool,
    ) -> Self {
        let protons = ProtonChoices::new(&settings);
        let selected_group = group
            .as_ref()
            .and_then(|target| available_groups.iter().position(|g| g.id == target.id))
            .map_or(0, |at| at + 1);
        let proton = protons.position("Default");
        let environment = Environment::of_settings(&settings);
        let initial = Snapshot {
            title: String::new(),
            exe: String::new(),
            game_dir: String::new(),
            selected_group,
            custom_icon: false,
            icon: String::new(),
            custom_prefix: false,
            prefix: String::new(),
            proton,
            custom_proton: false,
            args: String::new(),
            environment,
            network: NetworkAccess::Inherit,
            folders: Vec::new(),
        };
        Self {
            original: None,
            original_group: group,
            available_groups,
            selected_group,
            suggestion: PrefixSuggestion::new(&settings.default_prefix_path, ""),
            environment,
            proton,
            stored_proton: proton,
            protons,
            settings,
            mangohud_available,
            leyen_id,
            title: String::new(),
            exe: String::new(),
            game_dir: String::new(),
            custom_icon: false,
            icon: String::new(),
            custom_prefix: false,
            prefix: String::new(),
            custom_proton: false,
            args: String::new(),
            network: NetworkAccess::Inherit,
            folders: Vec::new(),
            menu_entry: None,
            saving: false,
            tried_save: false,
            initial,
        }
    }

    /// `game` to edit, in `group` when it is in one, its custom icon at
    /// `icon_file`, with a menu entry or not.
    pub fn editing(
        settings: GlobalSettings,
        game: Game,
        group: Option<GameGroup>,
        available_groups: Vec<GameGroup>,
        icon_file: String,
        menu_entry: bool,
        mangohud_available: bool,
    ) -> Self {
        let protons = ProtonChoices::new(&settings);
        let position = protons.position(&game.proton);
        let selected_group = group
            .as_ref()
            .and_then(|target| available_groups.iter().position(|g| g.id == target.id))
            .map_or(0, |at| at + 1);
        let custom_proton =
            selected_group > 0 && !game.proton.trim().is_empty() && game.proton != "Default";
        let proton = if selected_group > 0 && !custom_proton {
            0
        } else {
            position
        };
        let icon = if game.custom_icon {
            icon_file
        } else {
            String::new()
        };
        let custom_prefix = !game.prefix_path.trim().is_empty();
        let environment = Environment {
            mangohud: game.mangohud,
            wayland: game.wayland,
            wow64: game.wow64,
            ntsync: game.ntsync,
            hdr: game.hdr,
            proton_log: game.proton_log,
        };
        let initial = Snapshot {
            title: game.title.clone(),
            exe: game.exe_path.clone(),
            game_dir: game.game_dir.clone(),
            selected_group,
            custom_icon: game.custom_icon,
            icon: icon.clone(),
            custom_prefix,
            prefix: game.prefix_path.clone(),
            proton,
            custom_proton,
            args: game.launch_args.clone(),
            environment,
            network: game.sandbox_network,
            folders: game.sandbox_folders.clone(),
        };
        Self {
            suggestion: PrefixSuggestion::new(&settings.default_prefix_path, &game.prefix_path),
            protons,
            settings,
            mangohud_available,
            leyen_id: game.leyen_id.clone(),
            title: game.title.clone(),
            exe: game.exe_path.clone(),
            game_dir: game.game_dir.clone(),
            custom_icon: game.custom_icon,
            icon,
            custom_prefix,
            prefix: game.prefix_path.clone(),
            proton,
            custom_proton,
            stored_proton: position,
            args: game.launch_args.clone(),
            environment,
            network: game.sandbox_network,
            folders: game.sandbox_folders.clone(),
            menu_entry: Some(menu_entry),
            saving: false,
            tried_save: false,
            original_group: group,
            available_groups,
            selected_group,
            original: Some(game),
            initial,
        }
    }

    pub fn update(&mut self, edit: Edit) {
        match edit {
            Edit::Title(title) => {
                if self.custom_prefix {
                    self.prefix = self.suggestion.title_changed(&self.prefix, &title);
                }
                self.title = title;
            }
            Edit::Executable(exe) => self.exe = exe,
            Edit::GameFolder(dir) => self.game_dir = dir,
            Edit::Group(at) => {
                let was_grouped = self.selected_group > 0;
                self.selected_group = at.min(self.available_groups.len());
                let is_grouped = self.selected_group > 0;
                if is_grouped && !was_grouped {
                    self.custom_proton = self.proton != 0;
                    self.stored_proton = self.proton;
                }
            }
            Edit::CustomIcon(on) => self.custom_icon = on,
            Edit::Icon(icon) => self.icon = icon,
            Edit::CustomPrefix(on) => {
                self.prefix = self.suggestion.toggled(on, &self.prefix, &self.title);
                self.custom_prefix = on;
            }
            Edit::Prefix(prefix) => self.prefix = prefix,
            Edit::Proton(at) => self.proton = at,
            Edit::CustomProton(on) => {
                if on {
                    self.proton = self.stored_proton;
                } else {
                    self.stored_proton = self.proton;
                    self.proton = 0;
                }
                self.custom_proton = on;
            }
            Edit::Args(args) => self.args = args,
            Edit::Env(env, on) => self.environment.set(env, on),
            Edit::Network(at) => {
                self.network = NETWORK_CHOICES.get(at).copied().unwrap_or_default();
            }
        }
    }

    /// Puts what the file chooser gave into `field`.
    pub fn chosen(&mut self, field: Field, path: String) {
        match field {
            Field::Executable => self.exe = path,
            Field::GameFolder => self.game_dir = path,
            Field::Icon => self.icon = path,
            Field::Prefix => self.prefix = path,
            Field::SharedFolder | Field::Program => {}
        }
    }

    /// Marks that a save attempt was made so inline validation messages appear.
    pub fn mark_save_attempted(&mut self) -> bool {
        self.tried_save = true;
        self.can_save()
    }

    /// The Proton the game will be saved with.
    fn chosen_proton(&self) -> String {
        if self.selected_group > 0 && !self.custom_proton {
            "Default".to_string()
        } else {
            self.protons.value(self.proton)
        }
    }

    fn complete(&self) -> bool {
        !self.title.trim().is_empty()
            && !self.exe.trim().is_empty()
            && !self.game_dir.trim().is_empty()
    }

    pub fn can_submit(&self) -> bool {
        self.complete() && !self.saving
    }

    fn can_save(&self) -> bool {
        self.complete()
            && (!self.custom_icon || !self.icon.trim().is_empty())
            && (!self.custom_prefix || !self.prefix.trim().is_empty())
    }

    /// Where the prefix tools act: the game's own prefix, with its Proton, the
    /// group's, or the default one, in that order.
    pub fn tool_target(&self) -> Result<ToolTarget, WindowError> {
        if self.prefix.trim().is_empty() {
            return Err(WindowError::CustomGamePrefixRequired);
        }
        let chosen = self.chosen_proton();
        let group_proton = self
            .selected_group_ref()
            .map(|group| group.defaults.proton.trim().to_string())
            .filter(|proton| !proton.is_empty() && proton != "Default");
        let proton = if chosen != "Default" {
            chosen
        } else if let Some(group_proton) = group_proton {
            group_proton
        } else {
            self.settings.default_proton.clone()
        };
        Ok(ToolTarget {
            prefix: self.prefix.clone(),
            proton: resolve_proton_path(&proton).unwrap_or_default(),
        })
    }

    /// The tools act on the game's own prefix; without one they point to where its
    /// prefix is managed.
    fn tools(&self) -> Tools {
        if self.custom_prefix {
            return Tools::Shown;
        }
        match self.selected_group_ref() {
            Some(group) if !group.defaults.prefix_path.trim().is_empty() => Tools::Notice {
                title: tr!("managed-by-group-prefix"),
                subtitle: tr!("managed-by-group-prefix-subtitle", group = &group.title),
                icon: "dialog-information-symbolic",
            },
            _ => Tools::managed_by_preferences(),
        }
    }

    pub fn page(&self) -> Page<Message> {
        let (title, subtitle, save_label) = match (&self.original, self.selected_group_ref()) {
            (Some(game), _) => (game.title.clone(), Some(tr!("game-settings")), tr!("save")),
            (None, Some(group)) => (tr!("add-game"), Some(group.title.clone()), tr!("add")),
            (None, None) => (tr!("add-game"), None, tr!("add")),
        };

        let title_field = entry(&self.title).on_input(|text| Message::Edit(Edit::Title(text)));
        let title_field = if self.original.is_none() {
            title_field.focus_on_show()
        } else {
            title_field
        };
        let mut game_rows: Vec<View<Message>> = vec![
            entry_row(tr!("title"), title_field).into(),
            entry_row(
                tr!("executable"),
                entry(&self.exe).on_input(|text| Message::Edit(Edit::Executable(text))),
            )
            .suffix(browse(Field::Executable, tr!("browse-executable")))
            .into(),
            entry_row(
                tr!("game-folder"),
                entry(&self.game_dir).on_input(|text| Message::Edit(Edit::GameFolder(text))),
            )
            .suffix(browse(Field::GameFolder, tr!("browse-game-folder")))
            .into(),
        ];
        if !self.available_groups.is_empty() {
            let mut group_names = vec![tr!("none")];
            group_names.extend(self.available_groups.iter().map(|g| g.title.clone()));
            game_rows.push(
                combo_row(tr!("group"), &group_names, self.selected_group, |at| {
                    Message::Edit(Edit::Group(at))
                })
                .into(),
            );
        }

        let mut runtime_rows: Vec<View<Message>> = vec![
            switch_row(
                tr!("custom-prefix"),
                self.custom_prefix,
                Message::Edit(Edit::CustomPrefix(!self.custom_prefix)),
            )
            .subtitle(tr!("game-custom-prefix-subtitle"))
            .key("custom-prefix-toggle")
            .into(),
        ];
        if self.custom_prefix {
            let mut row = entry_row(
                tr!("prefix-path"),
                entry(&self.prefix).on_input(|text| Message::Edit(Edit::Prefix(text))),
            )
            .suffix(browse(Field::Prefix, tr!("browse-prefix-folder")));
            if self.tried_save && self.prefix.trim().is_empty() {
                row = row.error(tr!("error-choose-prefix-folder"));
            }
            runtime_rows.push(row.key("custom-prefix-field").into());
        }

        let proton_row = combo_row(tr!("proton"), &self.protons.names, self.proton, |at| {
            Message::Edit(Edit::Proton(at))
        });
        if self.selected_group > 0 {
            runtime_rows.push(
                switch_row(
                    tr!("custom-proton"),
                    self.custom_proton,
                    Message::Edit(Edit::CustomProton(!self.custom_proton)),
                )
                .subtitle(tr!("custom-proton-subtitle"))
                .key("custom-proton-toggle")
                .into(),
            );
            if self.custom_proton {
                runtime_rows.push(proton_row.key("custom-proton-field").into());
            }
        } else {
            runtime_rows.push(proton_row.key("proton").into());
        }

        runtime_rows.push(
            entry_row(
                tr!("launch-arguments"),
                entry(&self.args)
                    .placeholder("%command%")
                    .on_input(|text| Message::Edit(Edit::Args(text))),
            )
            .key("launch-args")
            .into(),
        );

        runtime_rows.push(
            switch_row(
                tr!("custom-icon"),
                self.custom_icon,
                Message::Edit(Edit::CustomIcon(!self.custom_icon)),
            )
            .subtitle(tr!("game-custom-icon-subtitle"))
            .key("custom-icon-toggle")
            .into(),
        );
        if self.custom_icon {
            let mut row = entry_row(
                tr!("icon-file"),
                entry(&self.icon).on_input(|text| Message::Edit(Edit::Icon(text))),
            )
            .suffix(browse(Field::Icon, tr!("browse-custom-icon")));
            if self.tried_save && self.icon.trim().is_empty() {
                row = row.error(tr!("error-choose-icon-image"));
            }
            runtime_rows.push(row.key("custom-icon-field").into());
        }

        let mut parts: Vec<View<Message>> = vec![
            section(tr!("section-game"))
                .description(tr!("game-section-description"))
                .rows(game_rows)
                .into(),
            section(tr!("section-runtime"))
                .content(card_list(runtime_rows).animated())
                .into(),
            section(tr!("section-environment"))
                .rows(self.environment.rows(self.mangohud_available, |env, on| {
                    Message::Edit(Edit::Env(env, on))
                }))
                .into(),
            section(tr!("section-sandbox"))
                .description(tr!("game-sandbox-description"))
                .rows([
                    network_row(self.network, tr!("game-network-subtitle")),
                    folders_row(&self.folders),
                ])
                .into(),
        ];

        if self.original.is_some() {
            parts.push(
                tools_section(
                    &self.tools(),
                    None,
                    Some((tr!("open-game-folder"), self.game_dir.clone())),
                )
                .into(),
            );
            let menu_entry = self.menu_entry.unwrap_or(false);
            parts.push(
                section(tr!("section-desktop-integration"))
                    .rows([switch_row(
                        tr!("application-menu-entry"),
                        menu_entry,
                        Message::MenuEntry(!menu_entry),
                    )
                    .subtitle(tr!("application-menu-entry-subtitle"))])
                    .into(),
            );
        }

        parts.push(
            section(tr!("section-identifiers"))
                .rows([expander_row(
                    tr!("game-identifiers"),
                    [
                        list_row(tr!("leyen-id")).suffix(
                            label(self.leyen_id.clone())
                                .font(Font::MONOSPACE)
                                .selectable(),
                        ),
                        list_row(tr!("game-id")).suffix(
                            label(umu_game_id(&self.leyen_id))
                                .font(Font::MONOSPACE)
                                .selectable(),
                        ),
                    ],
                )
                .subtitle(format!(
                    "{} · {}",
                    self.leyen_id,
                    umu_game_id(&self.leyen_id)
                ))])
                .into(),
        );

        if let Some(game) = &self.original {
            parts.push(
                section(tr!("section-danger-zone"))
                    .rows([list_row(tr!("delete-game"))
                        .subtitle(tr!("delete-game-subtitle"))
                        .suffix(
                            button(tr!("delete"))
                                .destructive()
                                .on_press(Message::Delete(game.id.clone())),
                        )])
                    .into(),
            );
        }

        let save = button(save_label)
            .suggested()
            .enabled(self.can_submit())
            .on_press(Message::Save);
        let page_key = self
            .original
            .as_ref()
            .map_or_else(|| "game-add".to_string(), |g| format!("game-{}", g.id));
        let page = Page::scrolled(sections(parts)).key(page_key).title(title);
        let page = match subtitle {
            Some(subtitle) => page.subtitle(subtitle),
            None => page,
        };
        page.action(save)
    }
}

/// What a save writes, taken from the form as it was when Save was pressed.
pub struct GameSave {
    form: GameForm,
}

impl GameSave {
    pub fn of(form: &GameForm) -> Self {
        Self { form: form.clone() }
    }

    /// Writes the game into the library. Returns the message for the window, or
    /// the reason it failed.
    pub async fn write(self) -> Result<String, WindowError> {
        let form = self.form;
        let title = form.title.trim().to_string();
        let exe = form.exe.clone();
        let game_dir = form.game_dir.trim().to_string();
        let proton = form.chosen_proton();
        if !crate::form::proton_exists(proton.clone()).await {
            return Err(WindowError::ProtonPathMissing);
        }
        let mut items = daemon::load_library().await?;
        let original = form.original.clone();
        let target_group = form.selected_group_ref().cloned();
        let original_group_id = form.original_group.as_ref().map(|g| g.id.clone());
        let target_group_id = target_group.as_ref().map(|g| g.id.clone());
        let game_id = original
            .as_ref()
            .map_or_else(|| uuid::Uuid::new_v4().to_string(), |game| game.id.clone());

        let icon_backup = IconBackup::take(game_icon_path(&game_id)).await;
        let icon_notice = apply_game_icon(
            game_id.clone(),
            exe.clone(),
            form.custom_icon.then(|| form.icon.clone()),
        )
        .await?;

        let leyen_id = match &original {
            Some(game) => game.leyen_id.clone(),
            // Another client may have taken the id since the form opened.
            None if find_game_by_leyen_id(&items, &form.leyen_id).is_some() => {
                generate_unique_leyen_id(&items)
            }
            None => form.leyen_id.clone(),
        };
        let kept = original.clone().unwrap_or_default();
        let game = Game {
            id: game_id,
            title,
            exe_path: exe,
            prefix_path: if form.custom_prefix {
                form.prefix.clone()
            } else {
                String::new()
            },
            proton,
            launch_args: form.args.clone(),
            mangohud: form.environment.mangohud && form.mangohud_available,
            wayland: form.environment.wayland,
            wow64: form.environment.wow64,
            ntsync: form.environment.ntsync,
            hdr: form.environment.hdr,
            proton_log: form.environment.proton_log,
            sandbox_network: form.network,
            sandbox_folders: form
                .folders
                .iter()
                .filter(|folder| !folder.path.trim().is_empty())
                .cloned()
                .collect(),
            game_dir,
            game_id: umu_game_id(&leyen_id),
            leyen_id,
            custom_icon: form.custom_icon,
            playtime_seconds: kept.playtime_seconds,
            last_played_epoch_seconds: kept.last_played_epoch_seconds,
            last_run_duration_seconds: kept.last_run_duration_seconds,
            last_run_status: kept.last_run_status,
        };

        let mut notices: Vec<String> = icon_notice.into_iter().collect();
        if original.is_some() {
            if original_group_id != target_group_id {
                if remove_game(&mut items, &game.id).is_none()
                    || !insert_game(&mut items, target_group_id.as_deref(), game.clone())
                {
                    icon_backup.restore().await;
                    return Err(WindowError::MoveGameGroupFailed);
                }
            } else if !replace_game(&mut items, &game) {
                icon_backup.restore().await;
                return Err(WindowError::GameNotFound);
            }
        } else if !insert_game(&mut items, target_group_id.as_deref(), game.clone()) {
            icon_backup.restore().await;
            return Err(WindowError::AddGameGroupFailed);
        }

        if let Err(reason) = daemon::save_library(items).await {
            icon_backup.restore().await;
            return Err(reason.into());
        }

        // A new game gets a menu entry; an edited one updates the entry it has.
        let menu_entry = if original.is_some() {
            update_game_desktop_entry_if_present(game, target_group)
                .await
                .err()
                .map(|err| tr!("failed-update-menu-entry", error = err.to_string()))
        } else {
            create_game_desktop_entry(game, target_group)
                .await
                .err()
                .map(|err| tr!("failed-create-menu-entry", error = err.to_string()))
        };
        notices.extend(menu_entry);

        Ok(if notices.is_empty() {
            if original.is_some() {
                tr!("game-saved")
            } else {
                tr!("game-added")
            }
        } else {
            let notice = notices.join(" ");
            if original.is_some() {
                tr!("game-saved-notice", notice = &notice)
            } else {
                tr!("game-added-notice", notice = &notice)
            }
        })
    }
}
