//! Adding a group, or editing one: its title, icon, and the prefix, Proton,
//! network access and shared folders its games inherit.

use leyen_model::library::{find_group, replace_group};
use leyen_model::models::{
    GameGroup, GlobalSettings, GroupLaunchDefaults, LibraryItem, NetworkAccess, SandboxFolder,
};
use leyen_model::runtime::resolve_proton_path;
use leyen_model::tr;
use meridian_toolkit::prelude::*;

use crate::app::Message;
use crate::daemon;
use crate::desktop::update_group_desktop_entries_if_present;
use crate::error::WindowError;
use crate::form::{
    Edit, Field, IconBackup, NETWORK_CHOICES, PrefixSuggestion, ProtonChoices, apply_group_icon,
    browse, folders_row, network_row,
};
use crate::icons::group_icon_path;
use crate::tools::{ToolTarget, Tools, tools_section};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    title: String,
    custom_icon: bool,
    icon: String,
    custom_prefix: bool,
    prefix: String,
    proton: usize,
    network: NetworkAccess,
    folders: Vec<SandboxFolder>,
}

/// A group being added, or edited when `original` is one.
#[derive(Clone, Debug)]
pub struct GroupForm {
    pub original: Option<GameGroup>,
    settings: GlobalSettings,
    protons: ProtonChoices,
    title: String,
    custom_icon: bool,
    icon: String,
    custom_prefix: bool,
    prefix: String,
    suggestion: PrefixSuggestion,
    proton: usize,
    network: NetworkAccess,
    pub folders: Vec<SandboxFolder>,
    pub saving: bool,
    tried_save: bool,
    initial: Snapshot,
}

impl GroupForm {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            title: self.title.clone(),
            custom_icon: self.custom_icon,
            icon: self.icon.clone(),
            custom_prefix: self.custom_prefix,
            prefix: self.prefix.clone(),
            proton: self.proton,
            network: self.network,
            folders: self.folders.clone(),
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.snapshot() != self.initial
    }

    pub fn mark_save_attempted(&mut self) -> bool {
        self.tried_save = true;
        !self.title.trim().is_empty()
            && (!self.custom_icon || !self.icon.trim().is_empty())
            && (!self.custom_prefix || !self.prefix.trim().is_empty())
    }

    pub fn can_submit(&self) -> bool {
        !self.title.trim().is_empty() && !self.saving
    }

    pub fn adding(settings: GlobalSettings) -> Self {
        let protons = ProtonChoices::new(&settings);
        let proton = protons.position("Default");
        let initial = Snapshot {
            title: String::new(),
            custom_icon: false,
            icon: String::new(),
            custom_prefix: false,
            prefix: String::new(),
            proton,
            network: NetworkAccess::Inherit,
            folders: Vec::new(),
        };
        Self {
            original: None,
            suggestion: PrefixSuggestion::new(&settings.default_prefix_path, ""),
            proton,
            protons,
            settings,
            title: String::new(),
            custom_icon: false,
            icon: String::new(),
            custom_prefix: false,
            prefix: String::new(),
            network: NetworkAccess::Inherit,
            folders: Vec::new(),
            saving: false,
            tried_save: false,
            initial,
        }
    }

    /// `group` to edit, its custom icon at `icon_file` (empty for none).
    pub fn editing(settings: GlobalSettings, group: GameGroup, icon_file: String) -> Self {
        let protons = ProtonChoices::new(&settings);
        let proton = protons.position(&group.defaults.proton);
        let custom_icon = !icon_file.is_empty();
        let custom_prefix = !group.defaults.prefix_path.trim().is_empty();
        let initial = Snapshot {
            title: group.title.clone(),
            custom_icon,
            icon: icon_file.clone(),
            custom_prefix,
            prefix: group.defaults.prefix_path.clone(),
            proton,
            network: group.defaults.sandbox_network,
            folders: group.defaults.sandbox_folders.clone(),
        };
        Self {
            suggestion: PrefixSuggestion::new(
                &settings.default_prefix_path,
                &group.defaults.prefix_path,
            ),
            proton,
            protons,
            settings,
            title: group.title.clone(),
            custom_icon,
            icon: icon_file,
            custom_prefix,
            prefix: group.defaults.prefix_path.clone(),
            network: group.defaults.sandbox_network,
            folders: group.defaults.sandbox_folders.clone(),
            saving: false,
            tried_save: false,
            original: Some(group),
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
            Edit::CustomIcon(on) => self.custom_icon = on,
            Edit::Icon(icon) => self.icon = icon,
            Edit::CustomPrefix(on) => {
                self.prefix = self.suggestion.toggled(on, &self.prefix, &self.title);
                self.custom_prefix = on;
            }
            Edit::Prefix(prefix) => self.prefix = prefix,
            Edit::Proton(at) => self.proton = at,
            Edit::Network(at) => {
                self.network = NETWORK_CHOICES.get(at).copied().unwrap_or_default();
            }
            Edit::Executable(_)
            | Edit::GameFolder(_)
            | Edit::Group(_)
            | Edit::CustomProton(_)
            | Edit::Args(_)
            | Edit::Env(..) => {}
        }
    }

    /// Puts what the file chooser gave into `field`.
    pub fn chosen(&mut self, field: Field, path: String) {
        match field {
            Field::Icon => self.icon = path,
            Field::Prefix => self.prefix = path,
            _ => {}
        }
    }

    fn chosen_proton(&self) -> String {
        self.protons.value(self.proton)
    }

    pub fn tool_target(&self) -> Result<ToolTarget, WindowError> {
        if self.prefix.trim().is_empty() {
            return Err(WindowError::CustomGroupPrefixRequired);
        }
        let chosen = self.chosen_proton();
        let proton = if chosen == "Default" {
            self.settings.default_proton.clone()
        } else {
            chosen
        };
        Ok(ToolTarget {
            prefix: self.prefix.clone(),
            proton: resolve_proton_path(&proton).unwrap_or_default(),
        })
    }

    /// The tools act on the group's prefix, unless some of its games keep their own
    /// or it has none.
    fn tools(&self) -> Tools {
        let own_prefixes: Vec<String> = self
            .original
            .iter()
            .flat_map(|group| &group.games)
            .filter(|game| !game.prefix_path.trim().is_empty())
            .map(|game| game.title.clone())
            .collect();
        if !own_prefixes.is_empty() {
            Tools::Notice {
                title: tr!("group-tools-unavailable"),
                subtitle: tr!("group-tools-own-prefixes", games = own_prefixes.join(", ")),
                icon: "dialog-warning-symbolic",
            }
        } else if self.custom_prefix {
            Tools::Shown
        } else {
            Tools::managed_by_preferences()
        }
    }

    pub fn page(&self) -> Page<Message> {
        let (title, subtitle, save_label) = match &self.original {
            Some(group) => (
                group.title.clone(),
                Some(tr!("group-settings")),
                tr!("save"),
            ),
            None => (tr!("add-group"), None, tr!("add")),
        };
        let title_field = entry(&self.title).on_input(|text| Message::Edit(Edit::Title(text)));
        let title_field = if self.original.is_none() {
            title_field.focus_on_show()
        } else {
            title_field
        };

        let mut defaults_rows: Vec<View<Message>> = vec![
            switch_row(
                tr!("custom-prefix"),
                self.custom_prefix,
                Message::Edit(Edit::CustomPrefix(!self.custom_prefix)),
            )
            .subtitle(tr!("group-custom-prefix-subtitle"))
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
            defaults_rows.push(row.key("custom-prefix-field").into());
        }
        defaults_rows.push(
            combo_row(tr!("proton"), &self.protons.names, self.proton, |at| {
                Message::Edit(Edit::Proton(at))
            })
            .key("proton")
            .into(),
        );
        defaults_rows.push(
            switch_row(
                tr!("custom-icon"),
                self.custom_icon,
                Message::Edit(Edit::CustomIcon(!self.custom_icon)),
            )
            .subtitle(tr!("group-custom-icon-subtitle"))
            .key("custom-icon-toggle")
            .into(),
        );
        if self.custom_icon {
            let mut row = entry_row(
                tr!("icon-file"),
                entry(&self.icon).on_input(|text| Message::Edit(Edit::Icon(text))),
            )
            .suffix(browse(Field::Icon, tr!("browse-group-icon")));
            if self.tried_save && self.icon.trim().is_empty() {
                row = row.error(tr!("error-choose-icon-image"));
            }
            defaults_rows.push(row.key("custom-icon-field").into());
        }

        let mut parts: Vec<View<Message>> = vec![
            section(tr!("group"))
                .rows([entry_row(tr!("title"), title_field)])
                .into(),
            section(tr!("group-defaults"))
                .description(tr!("group-defaults-description"))
                .content(card_list(defaults_rows).animated())
                .into(),
            section(tr!("section-sandbox"))
                .rows([
                    network_row(self.network, tr!("group-network-subtitle")),
                    folders_row(&self.folders),
                ])
                .into(),
        ];
        if let Some(group) = &self.original {
            let open_folder = self
                .custom_prefix
                .then(|| (tr!("open-prefix-folder"), self.prefix.clone()));
            parts.push(tools_section(&self.tools(), None, open_folder).into());
            let delete_subtitle = if group.games.is_empty() {
                tr!("delete-empty-group-subtitle")
            } else {
                tr!("delete-group-subtitle")
            };
            parts.push(
                section(tr!("section-danger-zone"))
                    .rows([list_row(tr!("delete-group"))
                        .subtitle(delete_subtitle)
                        .suffix(
                            button(tr!("delete"))
                                .destructive()
                                .on_press(Message::Delete(group.id.clone())),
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
            .map_or_else(|| "group-add".to_string(), |g| format!("group-{}", g.id));
        let page = Page::scrolled(sections(parts)).key(page_key).title(title);
        let page = match subtitle {
            Some(subtitle) => page.subtitle(subtitle),
            None => page,
        };
        page.action(save)
    }
}

/// What a save writes, taken from the form as it was when Save was pressed.
pub struct GroupSave {
    form: GroupForm,
}

impl GroupSave {
    pub fn of(form: &GroupForm) -> Self {
        Self { form: form.clone() }
    }

    /// Writes the group into the library. Returns the message for the window, or
    /// the reason it failed.
    pub async fn write(self) -> Result<String, WindowError> {
        let form = self.form;
        let title = form.title.trim().to_string();
        let proton = form.chosen_proton();
        if !crate::form::proton_exists(proton.clone()).await {
            return Err(WindowError::ProtonPathMissing);
        }
        let mut items = daemon::load_library().await?;
        let original = form.original.clone();
        let group_id = original.as_ref().map_or_else(
            || uuid::Uuid::new_v4().to_string(),
            |group| group.id.clone(),
        );

        let icon_backup = IconBackup::take(group_icon_path(&group_id)).await;
        apply_group_icon(
            group_id.clone(),
            form.custom_icon.then(|| form.icon.clone()),
        )
        .await?;

        let defaults = GroupLaunchDefaults {
            prefix_path: if form.custom_prefix {
                form.prefix.clone()
            } else {
                String::new()
            },
            proton,
            sandbox_network: form.network,
            sandbox_folders: form
                .folders
                .iter()
                .filter(|folder| !folder.path.trim().is_empty())
                .cloned()
                .collect(),
        };
        if original.is_some() {
            if !replace_group(&mut items, &group_id, title, defaults) {
                icon_backup.restore().await;
                return Err(WindowError::GroupNotFound);
            }
        } else {
            items.push(LibraryItem::Group(GameGroup {
                id: group_id.clone(),
                title,
                defaults,
                games: Vec::new(),
            }));
        }

        let updated = find_group(&items, &group_id).cloned();
        if let Err(reason) = daemon::save_library(items).await {
            icon_backup.restore().await;
            return Err(reason.into());
        }
        if original.is_none() {
            return Ok(tr!("group-added"));
        }

        // Menu entries carry the group's title.
        let notice = match updated {
            Some(group) => update_group_desktop_entries_if_present(group)
                .await
                .err()
                .map(|err| tr!("failed-update-menu-entries", error = err.to_string())),
            None => None,
        };
        Ok(match notice {
            Some(notice) => tr!("group-saved-notice", notice = &notice),
            None => tr!("group-saved"),
        })
    }
}
