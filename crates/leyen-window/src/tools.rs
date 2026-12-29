//! The Tools section of the preferences and of the game and group forms: the
//! Wine configuration, the registry editor, the dependency manager and running
//! a program, each in the prefix the form is about. When the prefix is managed
//! elsewhere the section says where instead.
//!
//! The daemon runs the programs in a scope of their own and keeps the prefix in
//! use until everything they started has ended, so no game launches on it and no
//! dependency job starts meanwhile. They are gated on "no game running" and umu
//! availability here first, for the messages.

use leyen_model::runtime::is_umu_run_available;
use leyen_model::tr;
use meridian_toolkit::prelude::*;

use crate::app::Message;
use crate::daemon::{self, off_loop};

/// The prefix the tools act on and the Proton that runs them ("" for umu's own).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolTarget {
    pub prefix: String,
    pub proton: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Winecfg,
    Regedit,
    Dependencies,
    Run,
}

/// What the section shows: the tools, or a note on where the prefix is managed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tools {
    Shown,
    Notice {
        title: String,
        subtitle: String,
        icon: &'static str,
    },
}

impl Tools {
    pub fn managed_by_preferences() -> Self {
        Self::Notice {
            title: tr!("managed-by-preferences"),
            subtitle: tr!("managed-by-preferences-subtitle"),
            icon: "dialog-information-symbolic",
        }
    }
}

pub fn tools_section(
    tools: &Tools,
    description: Option<String>,
    open_folder: Option<(String, String)>,
) -> Section<Message> {
    let section = section(tr!("section-tools"));
    let section = match description {
        Some(description) => section.description(description),
        None => section,
    };
    let mut rows: Vec<View<Message>> = match tools {
        Tools::Notice {
            title,
            subtitle,
            icon: name,
        } => vec![
            list_row(title.clone())
                .subtitle(subtitle.clone())
                .prefix(icon(*name, 16.0).opacity(meridian_toolkit::style::DIM))
                .into(),
        ],
        Tools::Shown => vec![
            list_row(tr!("wine-configuration"))
                .subtitle(tr!("wine-configuration-subtitle"))
                .prefix(
                    icon("preferences-system-symbolic", 16.0).opacity(meridian_toolkit::style::DIM),
                )
                .on_press(Message::Tool(Tool::Winecfg))
                .into(),
            list_row(tr!("registry-editor"))
                .subtitle(tr!("registry-editor-subtitle"))
                .prefix(icon("document-edit-symbolic", 16.0).opacity(meridian_toolkit::style::DIM))
                .on_press(Message::Tool(Tool::Regedit))
                .into(),
            list_row(tr!("manage-dependencies"))
                .subtitle(tr!("manage-dependencies-subtitle"))
                .prefix(
                    icon("package-x-generic-symbolic", 16.0).opacity(meridian_toolkit::style::DIM),
                )
                .suffix(icon("go-next-symbolic", 16.0).hidden_from_access())
                .on_press(Message::Tool(Tool::Dependencies))
                .into(),
            list_row(tr!("run-a-program"))
                .subtitle(tr!("run-a-program-subtitle"))
                .prefix(
                    icon("application-x-executable-symbolic", 16.0)
                        .opacity(meridian_toolkit::style::DIM),
                )
                .on_press(Message::Tool(Tool::Run))
                .into(),
        ],
    };
    if let Some((title, path)) = open_folder
        && !path.trim().is_empty()
    {
        rows.push(
            list_row(title)
                .subtitle(crate::format::display_path(&path))
                .ellipsize()
                .prefix(icon("folder-open-symbolic", 16.0).opacity(meridian_toolkit::style::DIM))
                .on_press(Message::OpenFolder(path))
                .into(),
        );
    }
    section.rows(rows)
}

/// Why a tool cannot run now, if it cannot.
async fn preflight(blocked_msg: String, prefix_path: &str) -> Option<String> {
    if !daemon::running_games_snapshot().await.is_empty() {
        return Some(blocked_msg);
    }
    if !off_loop(is_umu_run_available).await.unwrap_or(false) {
        return Some(tr!("umu-not-installed-short"));
    }
    if prefix_path.trim().is_empty() {
        return Some(tr!("prefix-path-required"));
    }
    None
}

/// Runs `winecfg` or `regedit` in the target. Returns the message to show.
pub async fn run_wine_tool(tool: Tool, target: ToolTarget) -> String {
    let (name, blocked_msg, launched_msg) = match tool {
        Tool::Regedit => (
            "regedit",
            tr!("close-games-before-regedit"),
            tr!("regedit-launched"),
        ),
        _ => (
            "winecfg",
            tr!("close-games-before-winecfg"),
            tr!("winecfg-launched"),
        ),
    };
    if let Some(reason) = preflight(blocked_msg, &target.prefix).await {
        return reason;
    }
    match daemon::run_in_prefix(target.prefix.trim(), target.proton.trim(), name).await {
        Ok(()) => launched_msg,
        Err(err) => tr!(
            "failed-to-run-program",
            program = name,
            error = err.to_string()
        ),
    }
}

/// Asks for a program and runs it in the target. `None` when the choice was
/// canceled.
pub async fn pick_and_run(target: ToolTarget) -> Option<String> {
    if let Some(reason) = preflight(tr!("close-games-before-prefix-program"), &target.prefix).await
    {
        return Some(reason);
    }
    let program = match crate::form::choose(crate::form::Field::Program).await {
        Ok(Some(program)) => program,
        Ok(None) => return None,
        Err(reason) => return Some(reason.to_string()),
    };
    Some(
        match daemon::run_in_prefix(target.prefix.trim(), target.proton.trim(), &program).await {
            Ok(()) => tr!("program-launched-in-prefix"),
            Err(err) => tr!("failed-to-run-in-prefix", error = err.to_string()),
        },
    )
}
