# Leyen's strings in English.

about-summary = Run Windows games with Proton
section-general = General
section-library = Library
section-form = Form
section-windows = Windows
preferences = Preferences
search-games = Search Games
add-game = Add Game
add-group = Add Group
running-games = Running Games
running-games-count = Running Games ({ $count })
logs = Logs
window-title-logs = Leyen – Logs
window-title-running = Leyen – Running Games
ok = OK
cancel = Cancel
save = Save
add = Add
delete = Delete
remove = Remove
reset = Reset
discard = Discard
keep-editing = Keep Editing
discard-changes-heading = Discard Changes?
discard-changes-body = Changes that have not been saved will be lost.
reset-runtime-heading = Reset umu Runtime?
reset-runtime-body = This deletes every runtime directory umu-launcher keeps (steamrt3, steamrt4). It downloads a clean copy the next time a game or dependency needs one.
delete-item-heading = Delete “{ $title }”?
delete-game-playtime = Its playtime goes with it.
cannot-be-undone = This cannot be undone.
game-is-running-heading = “{ $title }” Is Running
stop-game-before-deleting = Stop the game before deleting it.
never-played = Never played
stop-game = Stop Game
launch-game = Launch Game
edit-game = Edit Game
edit-group = Edit Group
running = Running
no-games = No games
banner-downloading-both = Downloading umu-launcher and winetricks… Wait before starting games
banner-downloading-umu = Downloading umu-launcher… Wait before starting games
banner-downloading-winetricks = Downloading winetricks…
empty-library-title = No Games Yet
empty-library-description = Add a game or create a group to build your library.
no-results-title = No Results
no-results-library = No game or group matches the search.
clear-search = Clear Search
section-groups = Groups
section-games = Games
search-games-placeholder = Search games…
empty-group-title = No Games in This Group
empty-group-description = Add a game to launch it with this group's settings.
proton-default = Default
network-default = Default
network-allowed = Allowed
network-blocked = Blocked
network-access = Network Access
extra-folders-description = Share additional folders for mods, saves or external data
writable = Writable
read-only = Read-only
folder-writable-tooltip = Let the game write to this folder
folder-remove-tooltip = Stop sharing this folder
add-folder = Add Folder…
extra-folders = Extra Folders
choose-executable = Select Executable
choose-game-folder = Select Game Folder
choose-icon = Select Icon
choose-prefix-folder = Select Prefix Folder
choose-shared-folder = Select Folder to Share
choose-program = Select Program
filter-windows-programs = Windows programs
filter-supported-images = Supported images
file-chooser-unavailable = Cannot choose a file: the file chooser is not available
custom-icon-required = Custom icon file is required
no-icon-extracted = No icon extracted from executable; using default icon
icon-read-failed = Cannot read the icon “{ $path }”: { $error }
icon-save-failed = Cannot save the icon: { $error }
env-mangohud = MangoHud
env-wayland = Wayland
env-wow64 = WoW64
env-ntsync = NTSync
env-hdr = HDR
env-proton-log = Proton Log
game-settings = Game Settings
title = Title
executable = Executable
browse-executable = Browse for executable
game-folder = Game Folder
browse-game-folder = Browse for game folder
none = None
group = Group
custom-prefix = Custom Prefix
game-custom-prefix-subtitle = Use a dedicated prefix instead of the group or global default
prefix-path = Prefix Path
browse-prefix-folder = Browse for prefix folder
error-choose-prefix-folder = Choose a prefix folder
proton = Proton
custom-proton = Custom Proton
custom-proton-subtitle = Override the Proton version inherited from the group
launch-arguments = Launch Arguments
custom-icon = Custom Icon
game-custom-icon-subtitle = Use an image file instead of extracting an icon from the executable
icon-file = Icon File
browse-custom-icon = Browse for custom icon
error-choose-icon-image = Choose an icon image
section-game = Game
game-section-description = The game sees only its game folder, which for some games is the install root above the executable
section-runtime = Runtime
section-environment = Environment
section-sandbox = Sandbox
game-sandbox-description = The game sees its prefix, its own folder and any extra folders shared below
game-network-subtitle = Default inherits from the group or global preferences
open-game-folder = Open Game Folder
section-desktop-integration = Desktop Integration
application-menu-entry = Application Menu Entry
application-menu-entry-subtitle = Launch this game from the applications menu
section-identifiers = Identifiers
game-identifiers = Game Identifiers
leyen-id = Leyen ID
game-id = Game ID
section-danger-zone = Danger Zone
delete-game = Delete Game
delete-game-subtitle = Removes the game and its playtime
custom-game-prefix-required = Custom game prefix path is required
managed-by-group-prefix = Managed by Group Prefix
managed-by-group-prefix-subtitle = Use { $group } settings to manage dependencies or run programs in that prefix
proton-path-missing = Selected Proton path does not exist
failed-move-game-group = Failed to move game to the selected group
game-not-found = Game not found
failed-add-game-group = Failed to add game to the selected group
failed-update-menu-entry = Failed to update menu entry: { $error }
failed-create-menu-entry = Failed to create menu entry: { $error }
failed-remove-menu-entry = Failed to remove menu entry: { $error }
failed-remove-a-menu-entry = Failed to remove a menu entry: { $error }
failed-update-menu-entries = Failed to update menu entries: { $error }
added-to-menu = Added to menu
removed-from-menu = Removed from menu
game-saved = Game saved
game-saved-notice = Game saved — { $notice }
game-added = Game added
game-added-notice = Game added — { $notice }
group-settings = Group Settings
group-custom-prefix-subtitle = Use a shared prefix for games in this group instead of the global default
group-custom-icon-subtitle = Set an image icon for this group
browse-group-icon = Browse for group icon
group-defaults = Group Defaults
group-defaults-description = Leave options on Default to inherit the global preferences
group-network-subtitle = Default inherits from the global preferences
open-prefix-folder = Open Prefix Folder
delete-group = Delete Group
delete-empty-group-subtitle = Removes this empty group
delete-group-subtitle = Removes this group, its games and their playtime
custom-group-prefix-required = Custom group prefix path is required
group-tools-unavailable = Group Tools Unavailable
group-tools-own-prefixes = These games use their own prefixes: { $games }
group-not-found = Group not found
group-added = Group added
group-saved = Group saved
group-saved-notice = Group saved — { $notice }
default-paths = Default Paths
default-prefix-path = Default Prefix Path
default-proton = Default Proton
preferences-tools-description = Manage the default prefix inherited by games and groups
open-default-prefix = Open Default Prefix
section-maintenance = Maintenance
repair-runtime = Repair Runtime
repair-runtime-subtitle = Reset internal umu-launcher components when dependency installation fails
reset-umu-runtime = Reset umu Runtime
reset-umu-runtime-subtitle = Deletes every steamrt directory so it downloads again when needed
new-game-defaults = New Game Defaults
new-game-defaults-description = Switches copied to each new game; existing games keep their own settings
default-sandbox = Default Sandbox
default-sandbox-description = Games always run confined to their prefix and game folder; groups and games can override these defaults
preferences-network-subtitle = Allow games to reach the network unless a group or game blocks it
section-logging = Logging
log-verbosity = Log Verbosity
log-verbosity-description = Which of Leyen's own messages are recorded; game output is always kept
log-errors = Errors
log-errors-subtitle = Record error messages from Leyen and launched processes
log-warnings = Warnings
log-warnings-subtitle = Record warning messages such as missing paths
log-operations = Operations
log-operations-subtitle = Record background task activity
close-games-before-reset = Close running games before resetting the runtime
no-umu-runtime-to-reset = No umu runtime found to reset
umu-runtime-reset = umu runtime reset
failed-reset-umu-runtime = Failed to reset umu runtime: { $error }
managed-by-preferences = Managed by Global Preferences
managed-by-preferences-subtitle = Use Preferences to manage dependencies or run programs in the default prefix
section-tools = Tools
wine-configuration = Wine Configuration
wine-configuration-subtitle = Configure drives, libraries and display settings
registry-editor = Registry Editor
registry-editor-subtitle = Inspect and edit keys in this prefix
manage-dependencies = Manage Dependencies
manage-dependencies-subtitle = Install or remove winetricks components
run-a-program = Run a Program…
run-a-program-subtitle = Launch an executable inside this prefix
umu-not-installed-short = umu-launcher is not installed; check your connection and restart
prefix-path-required = Prefix path is required
close-games-before-regedit = Close running games before opening Registry Editor
regedit-launched = Registry Editor launched
close-games-before-winecfg = Close running games before opening Wine Configuration
winecfg-launched = Wine Configuration launched
failed-to-run-program = Failed to run { $program }: { $error }
close-games-before-prefix-program = Close running games before running a program in this prefix
program-launched-in-prefix = Program launched in prefix
failed-to-run-in-prefix = Failed to run in prefix: { $error }
prefix-deps-damaged = This prefix's component list is damaged
close-games-before-deps = Close running games before managing dependencies
required-by = Required by { $dependents }
daemon-timeout-deps = Timed out waiting for the daemon
daemon-restarted-outcome-unknown = The daemon restarted; outcome is unknown
dep-installed-notice = “{ $name }” installed — { $notice }
dep-installed = “{ $name }” installed
dep-reinstalled-notice = “{ $name }” reinstalled — { $notice }
dep-reinstalled = “{ $name }” reinstalled
item-removed-notice = “{ $name }” removed — { $notice }
item-removed = “{ $name }” removed
installation-failed = Installation failed
reinstall-failed = Reinstall failed
removal-failed = Removal failed
canceling = Canceling…
installing = Installing…
reinstalling = Reinstalling…
removing = Removing…
dep-badge-integrated = Integrated
dep-badge-installed = Installed
dep-section-installed = Installed
remove-component = Remove component
reinstall = Reinstall
install = Install
no-components-installed = No components installed
search-dependencies-placeholder = Search dependencies…
no-results-dependencies = No component matches the search.
remove-dep-heading = Remove “{ $name }”?
all-logs = All Logs
logs-copied = Logs copied
no-logs-title = No Logs
no-logs-description = Game and daemon output shows here as it arrives.
follow-latest = Follow Latest
copy-logs = Copy Logs
clear-logs = Clear Logs
running-pid-processes = PID { $pid } · { $processes }
view-game-logs = View Game Logs
stop-program = Stop Program
no-running-games-title = No Running Games
no-running-games-description = Games you launch show here while they run.
programs-in-prefixes = Programs in Prefixes
stopping-game = Stopping { $title }…
game-no-longer-running = Game is no longer running
launching-game = Launching { $title }…
launching-game-notice = Launching { $title }...
internal-background-task-failed = Internal error: background task failed
daemon-unreachable = Leyen's daemon is not running and could not be started
daemon-timed-out = Leyen's daemon did not answer in time
session-bus-unavailable = Cannot reach the session bus; daemon features unavailable until it returns
daemon-signal-lost = Lost the daemon's { $signal } updates; restart Leyen if the view stops refreshing
duration-hours-minutes = { $hours }h { $minutes }m
duration-minutes-seconds = { $minutes }m { $seconds }s
duration-minutes = { $minutes }m
duration-seconds = { $seconds }s
running-for = Running for { $duration }
played-just-now = Played just now
played-ago = Played { $ago }
ago-minutes = { $minutes }m ago
ago-hours = { $hours }h ago
ago-days = { $days }d ago
dep-remove-tracked-and-existing = This will remove Leyen-tracked files and overrides from the prefix. Some existing prefix files were changed during installation and may remain.
dep-remove-tracked = This will remove Leyen-tracked files and overrides from the prefix.
dep-remove-integrated = Leyen can remove this dependency from tracking, but it cannot undo registry changes. This component is integrated into the Wine prefix.
dep-remove-tracking-only = This removes the dependency from Leyen's tracking.
dep-cancelled = Canceled.
systemd-required-deps = A systemd user session is required to install or remove dependencies.
proton-version-not-found = Selected Proton version was not found
dep-operation-already-running = Another dependency operation is already running for this prefix.
dep-cache-not-writable = Cannot write to the dependency cache directory: { $error }
dep-state-corrupt = Dependency state file is corrupt: { $error }
dep-already-installed = Dependency is already installed.
downloading-proton = Downloading Proton…
proton-prepare-prefix-failed = Proton could not prepare the prefix: { $error }
installed-prerequisites = Installed prerequisites: { $names }.
dep-no-longer-tracked = Dependency is no longer tracked.
dep-cannot-remove-required = Cannot remove '{ $name }': still required by { $dependents }.
dep-existing-files-not-reverted = Some existing prefix files were changed during installation and were not reverted.
dep-removed-existing-not-reverted = Removed from tracking. Existing prefix files changed during installation were not reverted.
dep-removed-from-tracking = Removed from tracking.
umu-still-downloading = umu-launcher is still downloading, please wait…
umu-not-installed = umu-launcher is not installed. Please check your internet connection and restart.
winetricks-still-downloading = winetricks is still downloading, please wait…
winetricks-download-failed = Failed to download winetricks. Check your internet connection.
systemd-required-launch = A systemd user session is required to launch games.
game-folder-not-set = Set this game's folder in its settings
game-already-running = This game is already running
prefix-program-running = A program is running in this game's prefix; close it first.
game-exe-not-found = Game executable was not found
prefix-different-proton-running = A game with another Proton is running in this prefix; close it first.
prefix-game-cannot-reach-folder = The game running in this prefix cannot reach this game's folder; close it first or share the folder with it.
exe-outside-game-folder = The executable is outside the game folder
failed-get-child-pid = Failed to get child PID
path-not-a-file = “{ $path }” is not a file
systemd-required-prefix-tool = A systemd user session is required to run programs in a prefix.
sandbox-bubblewrap-required = bubblewrap is required to run games in a sandbox. Install the “bubblewrap” package.
sandbox-nsenter-required = nsenter is required to run games in a sandbox. Install the “util-linux” package.
sandbox-bubblewrap-start-failed = Failed to start bubblewrap: { $error }
sandbox-create-failed = The sandbox could not be created: { $reason }
sandbox-prepare-failed = Failed to prepare the sandbox: { $error }
sandbox-path-not-absolute = “{ $path }” is not an absolute path
sandbox-folder-cannot-use = The folder “{ $path }” cannot be used: { $error }
sandbox-path-not-folder = “{ $path }” is not a folder
sandbox-folder-holds-protected = The folder “{ $path }” cannot be shared with a game: it holds “{ $protected }”, and keeping that out is what the sandbox is for.
sandbox-folder-protected = The folder “{ $path }” cannot be shared with a game: keeping it out is what the sandbox is for.
sandbox-dir-prepare-failed = Failed to prepare the sandbox directory “{ $path }”: { $error }
sandbox-pidns-failed = The sandbox's process namespace could not be created.

group-running-heading =
    { $count ->
        [one] A Game in “{ $title }” Is Running
       *[other] Games in “{ $title }” Are Running
    }
group-running-stop-body =
    { $count ->
        [one] Stop it before deleting the group.
       *[other] Stop them before deleting the group.
    }
delete-group-games-body =
    { $count ->
        [one] Its { $count } game and their playtime go with it.
       *[other] Its { $count } games and their playtime go with it.
    }
components-installed-count =
    { $count ->
        [one] { $count } component installed
       *[other] { $count } components installed
    }
folders-shared-count =
    { $count ->
        [one] { $count } folder shared
       *[other] { $count } folders shared
    }
games-count =
    { $count ->
        [one] { $count } game
       *[other] { $count } games
    }
processes-count =
    { $count ->
        [one] { $count } process
       *[other] { $count } processes
    }
group-running-badge =
    { $count ->
        [one] { $count } running
       *[other] { $count } running
    }
