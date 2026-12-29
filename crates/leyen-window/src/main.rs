//! `leyen-window`: the window, on `meridian-toolkit`. A thin frontend: the
//! engine lives in `leyend`, reached over D-Bus through the bridge in `daemon`.
//! No tokio on the window's loop; signals drive the window, method calls drive
//! actions.

mod app;
mod daemon;
mod dependencies;
mod desktop;
mod error;
mod form;
mod format;
mod game_form;
mod group_form;
mod icons;
mod library;
mod logs;
mod migrate;
mod preferences;
mod running;
mod tools;

use leyen_model::tr;
use meridian_toolkit::{About, Program, ShortcutSection};

/// Prints what goes wrong to standard error; the rest with `LEYEN_LOG=debug`.
struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("leyen-window: {}: {}", record.level(), record.args());
        }
    }

    fn flush(&self) {}
}

static LOGGER: StderrLogger = StderrLogger;

pub(crate) fn app_about() -> About {
    About::default()
        .name("Leyen")
        .icon(leyen_model::APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .developer("sachesi")
        .website("https://github.com/sachesi/leyen")
        .issues("https://github.com/sachesi/leyen/issues")
        .license("GPL-3.0-or-later")
        .comments(tr!("about-summary"))
}

fn main() -> std::process::ExitCode {
    let level = match std::env::var("LEYEN_LOG").as_deref() {
        Ok("debug") => log::LevelFilter::Debug,
        Ok("info") => log::LevelFilter::Info,
        _ => log::LevelFilter::Warn,
    };
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level);
    }
    // Before the window, so the library never looks for an icon mid-rename.
    migrate::migrate_legacy_app_id();

    let about = app_about();
    let shortcuts = vec![
        ShortcutSection {
            title: tr!("section-general"),
            shortcuts: vec![(tr!("preferences"), vec!["<Control>comma".to_owned()])],
        },
        ShortcutSection {
            title: tr!("section-library"),
            shortcuts: vec![
                (tr!("search-games"), vec!["<Control>f".to_owned()]),
                (tr!("clear-search"), vec!["Escape".to_owned()]),
                (tr!("add-game"), vec!["<Control>n".to_owned()]),
                (tr!("add-group"), vec!["<Control><Shift>n".to_owned()]),
            ],
        },
        ShortcutSection {
            title: tr!("section-windows"),
            shortcuts: vec![
                (tr!("running-games"), vec!["<Control>r".to_owned()]),
                (tr!("logs"), vec!["<Control>l".to_owned()]),
            ],
        },
    ];

    Program::new(leyen_model::APP_ID)
        .name("Leyen")
        .size(app::MAIN_WINDOW_SIZE.0, app::MAIN_WINDOW_SIZE.1)
        .min_size(app::MAIN_WINDOW_MIN_SIZE.0, app::MAIN_WINDOW_MIN_SIZE.1)
        .max_size(app::MAIN_WINDOW_MAX_SIZE.0, app::MAIN_WINDOW_MAX_SIZE.1)
        .about(about)
        .shortcuts(shortcuts)
        .keeps_running()
        .on_started(app::Message::Show)
        .run(|sender| {
            daemon::start();
            app::Leyen::new(sender)
        })
}
