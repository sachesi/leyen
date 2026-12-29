# Contributing

Bugs and ideas go to the [issue tracker](https://github.com/sachesi/leyen/issues); security
problems do not, see [SECURITY.md](SECURITY.md).

Before a change goes in:

- `just check` and `just test` pass. CI runs both on Fedora 44, with `cargo deny check`, for
  every push and pull request.
- Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/):
  `fix:`, `feat:`, `perf:`, `docs:` and so on, with a subject that says what changed for
  someone using Leyen.
- Every string the user sees goes through `tr!` in `leyen-model`. English strings live in
  `locale/en-US/leyen.ftl` and translations in `locale/<lang>/leyen.ftl`; `cargo test`
  checks source calls and key parity across every catalog.
- Behaviour described in `docs/` changes with the code that implements it.

## Where things are

The workspace has one crate per program and two shared ones:

    crates/leyen-model     the data every program shares: the library and settings formats
                           and their files, the dependency catalogue, where things live,
                           Fluent catalog setup. No tokio, no GUI toolkit.
    crates/leyen-core      the engine, used by the daemon: launching games in systemd
                           scopes and tracking them (launch.rs), the bubblewrap sandbox and
                           its seccomp filter every Windows program runs in (sandbox/), the
                           prefix tools' programs (prefix_tool.rs), umu-launcher and
                           winetricks (runtime/), dependency installs (deps/), the log
                           (logging.rs)
    crates/leyen-ipc       the D-Bus interface: the proxy, the types on the wire, the errors;
                           the XML beside it describes the same interface
    crates/leyend          the daemon: owns the session bus name, serves the interface,
                           writes the library, exits when idle
    crates/leyen           the command line
    crates/leyen-window    the window

And in `leyen-window`:

    src/main.rs            program setup, shortcuts, about dialog, startup migration
    src/app.rs             root state, page stack, dialogs, alerts, secondary windows
    src/library.rs         the library and open group pages, search, game and group rows
    src/form.rs, game_form.rs, group_form.rs
                           adding and editing games and groups, shared folders and icons
    src/preferences.rs     preferences dialog and default prefix tools
    src/dependencies.rs    prefix dependency manager page and subpage
    src/logs.rs, running.rs
                           the two secondary windows
    src/daemon.rs          the bridge to the daemon (below)
    src/desktop.rs         menu entries; icons.rs the icons read from executables
    src/tools.rs           winecfg, regedit and programs run in a prefix, through the daemon
    src/migrate.rs         the move from the com.github application id

The window runs no tokio. `daemon.rs` keeps a thread with a tokio runtime that owns the D-Bus
connection; the window sends it commands over a channel and awaits the reply, and the
daemon's signals come back as `DaemonEvent`s, delivered through a subscription. Every call
has a timeout. Local work that blocks (reading the library, decoding an icon, writing a
menu entry) goes to `off_loop`, which runs it on the blocking thread pool and returns the
result to the main loop.

The daemon is the only writer of the library. A client reads `games.toml` directly and
saves through `SaveLibrary` with the version it read; a save built on an older version is
refused, and the client reloads. Settings are written by the window and re-read by the
daemon when told to.

## Running

    just run             # the window, debug build, uninstalled
    just check           # fmt, clippy -D warnings, desktop and metainfo validators
    just test            # the unit and catalog tests
    just smoke           # the daemon's D-Bus interface, on a private session bus
    cargo deny check     # advisories, licences and sources of the dependencies

The window prints warnings and errors to standard error by default, and the rest with
`LEYEN_LOG=debug`. The daemon's log is what Logs in the window shows.

Games cannot be launched without a systemd user session; a container or a CI runner usually
has none, and the daemon refuses the launch there.

## A few things to know before changing them

User-visible strings live in Fluent catalogs under `locale/<lang>/leyen.ftl` and are looked
up through `leyen_model::tr!`. English (`locale/en-US/leyen.ftl`) is compiled into the binary
as the fallback; translated catalogs are installed under `share/locale/<lang>/leyen.ftl` and
loaded at runtime from XDG data directories. Counts use Fluent plural selectors so every
language's plural rules work. `crates/leyen-model/tests/catalog.rs` verifies that every `tr!`
call matches an English message with the same variables, that no unused keys remain, and that
all translations have key and variable parity.

A game's processes are whatever lives in its systemd scope, plus, for a session adopted from
a daemon old enough to have joined another game's pressure-vessel container, the processes
there that match its executable, arguments and `GAMEID`. Stopping a game kills those and
nothing else; read the comments on `RunningGameSession` and `stop_game` in `launch.rs` before
touching either.

Everything that runs Windows code goes through `sandbox::confine_in_scope`: `systemd-run` →
`bwrap` → the program, so the scope's cgroup still holds the whole tree while the program
itself is confined. The argument list is built by `sandbox::bwrap_args`, which is pure and
covered by tests that assert what is bound and what is not; a path added there is a path every
game can read, so add it with a reason. There is no unsandboxed path, and adding one would
defeat the point: where the sandbox cannot be built, the launch is refused.
