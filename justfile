# Leyen build, check and install tasks.
#
# `build` needs cargo. `install` copies what is already in target/release, building it
# only when it is missing, so a release built elsewhere installs on a machine without
# the toolchain. It asks for sudo itself when the prefix
# is not writable: the daemon it restarts belongs to your session, not root's.
#
#   just build
#   just install                   (prefix /usr)
#   just prefix=$HOME/.local install

set shell := ["bash", "-euo", "pipefail", "-c"]

app_id := "io.github.sachesi.leyen"
prefix := env("PREFIX", "/usr")
destdir := env("DESTDIR", "")
bindir := destdir + prefix + "/bin"
datadir := destdir + prefix + "/share"
release := "target/release"
stage_dir := "target/stage"
# English is built in; each other language is read from the data folders.
translations := `(ls locale/*/leyen.ftl | grep -v /en-US/ || true) | paste -sd' ' -`

default:
    @just --list

# Release build of the three binaries.
build:
    cargo build --release --workspace

# Debug build.
build-debug:
    cargo build --workspace

# Run the window from the debug build with translations from locale/.
run *args: build-debug
    XDG_DATA_DIRS="$PWD:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}" target/debug/leyen-window {{args}}

# Lints: rustfmt, clippy, desktop entry and metainfo.
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    desktop-file-validate data/{{app_id}}.desktop
    appstreamcli validate --no-net data/{{app_id}}.metainfo.xml

# Unit and catalog tests.
test:
    cargo test --workspace

# Advisories, licenses and sources of dependencies.
deny:
    cargo deny check

# The daemon's D-Bus surface on a private session bus.
smoke: build-debug
    #!/usr/bin/env bash
    set -euo pipefail
    # A bus of its own, torn down with everything on it when the script ends.
    [ -n "${LEYEN_SMOKE_BUS:-}" ] || LEYEN_SMOKE_BUS=1 exec dbus-run-session -- bash "$0"
    target/debug/leyend &
    trap 'kill $! 2>/dev/null || true' EXIT
    sleep 1.5
    call() { gdbus call --session --dest {{app_id}}.Daemon --object-path /io/github/sachesi/leyen --method "{{app_id}}.Manager.$1" "${@:2}"; }
    call GetRunningGames
    call GetRuntimeStatus
    call GetLogs 0 >/dev/null
    echo "smoke OK"

# Install the release build, building it first when it is missing.
install:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ ! -x {{release}}/leyen ] || [ ! -x {{release}}/leyend ] || [ ! -x {{release}}/leyen-window ]; then
        command -v cargo >/dev/null || { echo "error: {{release}} is incomplete and cargo is missing; run 'just build' where the toolchain is" >&2; exit 1; }
        cargo build --release --workspace
    fi
    # sudo only for a prefix this user cannot write to.
    dir="{{destdir}}{{prefix}}"
    while [ ! -e "$dir" ]; do dir=$(dirname "$dir"); done
    sudo=""; [ -w "$dir" ] || sudo=sudo
    stage={{stage_dir}}
    rm -rf "$stage" && mkdir -p "$stage"
    sed 's|@bindir@|{{prefix}}/bin|' data/{{app_id}}.Daemon.service.in > "$stage/{{app_id}}.Daemon.service"
    $sudo install -Dm755 {{release}}/leyen {{bindir}}/leyen
    $sudo install -Dm755 {{release}}/leyend {{bindir}}/leyend
    $sudo install -Dm755 {{release}}/leyen-window {{bindir}}/leyen-window
    $sudo install -Dm644 data/{{app_id}}.desktop {{datadir}}/applications/{{app_id}}.desktop
    $sudo install -Dm644 data/{{app_id}}.metainfo.xml {{datadir}}/metainfo/{{app_id}}.metainfo.xml
    $sudo install -Dm644 "$stage/{{app_id}}.Daemon.service" {{datadir}}/dbus-1/services/{{app_id}}.Daemon.service
    $sudo install -Dm644 data/icons/hicolor/scalable/apps/{{app_id}}.svg {{datadir}}/icons/hicolor/scalable/apps/{{app_id}}.svg
    $sudo install -Dm644 data/icons/hicolor/symbolic/apps/{{app_id}}-symbolic.svg {{datadir}}/icons/hicolor/symbolic/apps/{{app_id}}-symbolic.svg
    $sudo install -Dm644 data/completions/leyen.bash {{datadir}}/bash-completion/completions/leyen
    $sudo install -Dm644 data/completions/leyen.fish {{datadir}}/fish/vendor_completions.d/leyen.fish
    $sudo install -Dm644 data/completions/_leyen {{datadir}}/zsh/site-functions/_leyen
    for file in {{translations}}; do $sudo install -Dm644 "$file" {{datadir}}/"$file"; done
    # Files of installs made under the old com.github application id.
    $sudo rm -f {{datadir}}/applications/com.github.sachesi.leyen.desktop \
        {{datadir}}/icons/hicolor/scalable/apps/com.github.sachesi.leyen.svg \
        {{datadir}}/icons/hicolor/symbolic/apps/com.github.sachesi.leyen-symbolic.svg \
        {{datadir}}/dbus-1/services/com.github.sachesi.leyen.Daemon.service
    if [ -z "{{destdir}}" ]; then
        $sudo update-desktop-database -q {{datadir}}/applications || true
        $sudo gtk4-update-icon-cache -qtf {{datadir}}/icons/hicolor || $sudo gtk-update-icon-cache -qtf {{datadir}}/icons/hicolor || true
        just _stop-idle-daemon
    fi
    echo "installed to {{prefix}}"

# Remove everything `install` placed. Your library and settings stay where they are.
uninstall:
    #!/usr/bin/env bash
    set -euo pipefail
    dir="{{destdir}}{{prefix}}"
    while [ ! -e "$dir" ]; do dir=$(dirname "$dir"); done
    sudo=""; [ -w "$dir" ] || sudo=sudo
    $sudo rm -f {{bindir}}/leyen {{bindir}}/leyend {{bindir}}/leyen-window {{bindir}}/leyen-gtk
    $sudo rm -f {{datadir}}/applications/{{app_id}}.desktop {{datadir}}/metainfo/{{app_id}}.metainfo.xml
    $sudo rm -f {{datadir}}/dbus-1/services/{{app_id}}.Daemon.service
    $sudo rm -f {{datadir}}/icons/hicolor/scalable/apps/{{app_id}}.svg {{datadir}}/icons/hicolor/symbolic/apps/{{app_id}}-symbolic.svg
    $sudo rm -f {{datadir}}/bash-completion/completions/leyen {{datadir}}/fish/vendor_completions.d/leyen.fish {{datadir}}/zsh/site-functions/_leyen
    for file in {{translations}}; do $sudo rm -f {{datadir}}/"$file"; done
    $sudo rm -f {{datadir}}/locale/uk/LC_MESSAGES/leyen.mo {{datadir}}/locale/ru/LC_MESSAGES/leyen.mo
    if [ -z "{{destdir}}" ]; then
        $sudo update-desktop-database -q {{datadir}}/applications || true
        $sudo gtk4-update-icon-cache -qtf {{datadir}}/icons/hicolor || $sudo gtk-update-icon-cache -qtf {{datadir}}/icons/hicolor || true
        just _stop-idle-daemon
    fi
    echo "removed from {{prefix}}; ~/.config/leyen and ~/.local/share/leyen are kept"

# Stop the running daemon, so the next call starts the installed binary, unless it is
# tracking games or cannot say: stopping it then loses their final playtime. A daemon of
# an install from before the id change answers on the old name.
_stop-idle-daemon:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! command -v busctl >/dev/null; then pkill -x leyend || true; exit 0; fi
    for id in {{app_id}} com.github.sachesi.leyen; do
        busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus NameHasOwner s "$id.Daemon" 2>/dev/null | grep -q true || continue
        if ! games=$(busctl --user call "$id.Daemon" "/${id//.//}" "$id.Manager" GetRunningGames 2>/dev/null); then
            echo "warning: the daemon did not say what is running; it is left running until it exits by itself" >&2
            exit 0
        fi
        # The exact empty reply: a suffix match would take a game whose pid count is 0
        # for no game at all.
        if [ "$games" != "a(ssttt) 0" ]; then
            echo "warning: games are running; the daemon keeps running until they end" >&2
            exit 0
        fi
    done
    pkill -x leyend || true
