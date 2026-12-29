//! The running games window: each game Leyen started that is still running, with
//! its log and a way to stop it, and the programs running in prefixes.

use leyen_ipc::PrefixProgram;
use leyen_model::icons::game_icon_path;
use leyen_model::tr;
use meridian_toolkit::prelude::*;

use crate::app::Message;
use crate::format;
use crate::library::{Running, Shelf, library_icon};

pub fn body(shelf: &Shelf, running: &Running, programs: &[PrefixProgram]) -> Body<Message> {
    let mut snapshots: Vec<_> = running.values().collect();
    snapshots.sort_by_key(|snapshot| snapshot.started_at_epoch_seconds);
    let rows: Vec<View<Message>> = snapshots
        .into_iter()
        .map(|snapshot| {
            let title = shelf
                .game(&snapshot.game_id)
                .map_or_else(|| snapshot.game_id.clone(), |(game, _)| game.title);
            let tracked = u32::try_from(snapshot.tracked_pid_count).unwrap_or(u32::MAX);
            let processes = tr!("processes-count", count = tracked);
            let pids = tr!(
                "running-pid-processes",
                pid = snapshot.pid,
                processes = &processes
            );
            let has_icon = shelf.icons.contains(&format!("game:{}", snapshot.game_id));
            list_row(title)
                .subtitle(format!(
                    "{} · {}",
                    pids,
                    format::running_for(snapshot.started_at_epoch_seconds)
                ))
                .ellipsize()
                .prefix(library_icon(
                    game_icon_path(&snapshot.game_id),
                    has_icon,
                    "input-gaming-symbolic",
                ))
                .suffix(
                    icon_button("utilities-terminal-symbolic", tr!("view-game-logs"))
                        .flat()
                        .on_press(Message::ShowLogs(Some(snapshot.game_id.clone()))),
                )
                .suffix(
                    icon_button("media-playback-stop-symbolic", tr!("stop-game"))
                        .destructive()
                        .on_press(Message::Stop(snapshot.leyen_id.clone())),
                )
                .key(snapshot.game_id.clone())
                .into()
        })
        .collect();
    let program_rows: Vec<View<Message>> = programs
        .iter()
        .map(|program| {
            list_row(program.label.clone())
                .subtitle(format::display_path(&program.prefix))
                .ellipsize()
                .prefix(
                    overlay![
                        icon("application-x-executable-symbolic", 20.0)
                            .opacity(meridian_toolkit::style::DIM)
                            .align(Align::Center, Align::Center)
                    ]
                    .min_size(40.0, 40.0)
                    .max_width(40.0)
                    .radius(10.0)
                    .background(Paint::Foreground(0.06))
                    .hidden_from_access(),
                )
                .suffix(
                    icon_button("media-playback-stop-symbolic", tr!("stop-program"))
                        .destructive()
                        .on_press(Message::StopProgram(program.unit.clone())),
                )
                .key(program.unit.clone())
                .into()
        })
        .collect();
    let page = if rows.is_empty() && program_rows.is_empty() {
        Page::new(
            empty_state("input-gaming-symbolic", tr!("no-running-games-title"))
                .description(tr!("no-running-games-description")),
        )
    } else {
        let mut parts: Vec<View<Message>> = Vec::new();
        if !rows.is_empty() {
            parts.push(
                section(tr!("section-games"))
                    .content(card_list(rows).animated())
                    .into(),
            );
        }
        if !program_rows.is_empty() {
            parts.push(
                section(tr!("programs-in-prefixes"))
                    .content(card_list(program_rows).animated())
                    .into(),
            );
        }
        Page::scrolled(sections(parts))
    };
    Body::page(page.title(tr!("running-games"))).on_close(Message::CloseRunning)
}
