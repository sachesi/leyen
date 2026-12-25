use std::fmt;
use std::path::PathBuf;

use leyen_model::deps::DepStateError;
use leyen_model::tr;

use crate::sandbox::SandboxError;

#[derive(Debug, thiserror::Error)]
pub enum DepError {
    AlreadyRunning,
    Cancelled,
    CacheNotWritable(#[source] std::io::Error),
    StateCorrupt(#[source] DepStateError),
    State(#[from] DepStateError),
    StateLockAcquire(#[source] std::io::Error),
    StateDirCreate(#[source] std::io::Error),
    StateSerialize(#[source] toml::ser::Error),
    StateWrite {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    NoStepsDefined(String),
    DependencyCycle(String),
    ProfileNotFound(String),
    RequiredByDependents {
        name: String,
        dependents: String,
    },
    UmuStillDownloading,
    UmuNotInstalled,
    WinetricksStillDownloading,
    WinetricksDownloadFailed,
    WinetricksUnavailableAfterDownload,
    SystemdRequired,
    ProtonNotFound,
    PrefixPrepareFailed(String),
    Sandbox(#[from] SandboxError),
    NonHttpsDownload(String),
    CacheDirCreate(#[source] std::io::Error),
    RemoveStaleCache(#[source] std::io::Error),
    CurlSpawn(#[source] std::io::Error),
    CurlRun(#[source] std::io::Error),
    DownloadFailed {
        file_name: String,
        stderr: String,
    },
    MoveDownloadToCache(#[source] std::io::Error),
    ChecksumMismatch {
        file_name: String,
        expected: String,
    },
    DownloadFileOpen(#[source] std::io::Error),
    DownloadFileRead(#[source] std::io::Error),
    InstallerFailed {
        file_name: String,
        exit_code: Option<i32>,
        stderr: String,
    },
    MsiInstallFailed {
        file_name: String,
        exit_code: Option<i32>,
        stderr: String,
    },
    WinetricksFailed {
        verb: String,
        stderr: String,
    },
    VerificationFailed(String),
    CommandLaunch {
        label: String,
        #[source]
        source: std::io::Error,
    },
    CommandRun {
        label: String,
        #[source]
        source: std::io::Error,
    },
    CommandTimedOut {
        label: String,
        timeout_secs: u64,
    },
    PendingDirCreate {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    PendingSerialize(#[source] serde_json::Error),
    PendingWrite {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    WinetricksLogRead(#[source] std::io::Error),
    WinetricksLogWrite(#[source] std::io::Error),
    PrefixDirRead {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    PrefixDirEntry(#[source] std::io::Error),
    PrefixMetadata {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    DllOverrideWrite(#[source] std::io::Error),
    DllOverrideApply {
        action: &'static str,
        detail: String,
    },
    UnregisterDllFailed {
        dll: String,
        detail: String,
    },
    UninstallerFailed(String),
    PathEscapesPrefix(String),
    RemoveTrackedFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    Task(#[from] tokio::task::JoinError),
}

impl fmt::Display for DepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => f.write_str(&tr!("dep-operation-already-running")),
            Self::Cancelled => f.write_str(&tr!("dep-cancelled")),
            Self::CacheNotWritable(err) => {
                f.write_str(&tr!("dep-cache-not-writable", error = err.to_string()))
            }
            Self::StateCorrupt(err) => {
                f.write_str(&tr!("dep-state-corrupt", error = err.to_string()))
            }
            Self::State(err) => err.fmt(f),
            Self::StateLockAcquire(err) => {
                write!(f, "Failed to acquire dependency state lock: {err}")
            }
            Self::StateDirCreate(err) => {
                write!(f, "Failed to create dependency state directory: {err}")
            }
            Self::StateSerialize(err) => write!(f, "Failed to serialize dependency state: {err}"),
            Self::StateWrite { path, source } => {
                write!(
                    f,
                    "Failed to write dependency state '{}': {source}",
                    path.display()
                )
            }
            Self::NoStepsDefined(id) => write!(f, "No install steps defined for '{id}'"),
            Self::DependencyCycle(id) => write!(f, "Dependency cycle detected for '{id}'"),
            Self::ProfileNotFound(id) => write!(f, "No dependency profile found for '{id}'"),
            Self::RequiredByDependents { name, dependents } => f.write_str(&tr!(
                "dep-cannot-remove-required",
                name = name,
                dependents = dependents
            )),
            Self::UmuStillDownloading => f.write_str(&tr!("umu-still-downloading")),
            Self::UmuNotInstalled => f.write_str(&tr!("umu-not-installed")),
            Self::WinetricksStillDownloading => f.write_str(&tr!("winetricks-still-downloading")),
            Self::WinetricksDownloadFailed => f.write_str(&tr!("winetricks-download-failed")),
            Self::WinetricksUnavailableAfterDownload => {
                f.write_str("winetricks not available after download")
            }
            Self::SystemdRequired => f.write_str(&tr!("systemd-required-deps")),
            Self::ProtonNotFound => f.write_str(&tr!("proton-version-not-found")),
            Self::PrefixPrepareFailed(error) => {
                f.write_str(&tr!("proton-prepare-prefix-failed", error = error))
            }
            Self::Sandbox(err) => err.fmt(f),
            Self::NonHttpsDownload(file_name) => {
                write!(
                    f,
                    "Refusing to download '{file_name}' from a non-HTTPS source"
                )
            }
            Self::CacheDirCreate(err) => {
                write!(f, "Failed to create dependency cache directory: {err}")
            }
            Self::RemoveStaleCache(err) => {
                write!(f, "Failed to remove stale cached file: {err}")
            }
            Self::CurlSpawn(err) => write!(f, "Failed to spawn curl: {err}"),
            Self::CurlRun(err) => write!(f, "Failed to run curl: {err}"),
            Self::DownloadFailed { file_name, stderr } => {
                write!(f, "Download failed for {file_name}: {stderr}")
            }
            Self::MoveDownloadToCache(err) => {
                write!(f, "Failed to move downloaded file into the cache: {err}")
            }
            Self::ChecksumMismatch {
                file_name,
                expected,
            } => write!(
                f,
                "Checksum mismatch for {file_name}: expected {expected}; download rejected"
            ),
            Self::DownloadFileOpen(err) => write!(f, "Failed to open downloaded file: {err}"),
            Self::DownloadFileRead(err) => write!(f, "Failed to read downloaded file: {err}"),
            Self::InstallerFailed {
                file_name,
                exit_code,
                stderr,
            } => {
                let code = exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                write!(f, "Installer '{file_name}' failed (code {code}): {stderr}")
            }
            Self::MsiInstallFailed {
                file_name,
                exit_code,
                stderr,
            } => write!(
                f,
                "MSI install '{file_name}' failed (code {exit_code:?}): {stderr}"
            ),
            Self::WinetricksFailed { verb, stderr } => {
                write!(f, "winetricks '{verb}' failed: {stderr}")
            }
            Self::VerificationFailed(desc) => write!(f, "Verification failed: {desc}"),
            Self::CommandLaunch { label, source } => {
                write!(f, "Failed to launch {label}: {source}")
            }
            Self::CommandRun { label, source } => write!(f, "Failed to run {label}: {source}"),
            Self::CommandTimedOut {
                label,
                timeout_secs,
            } => write!(f, "'{label}' timed out after {timeout_secs} seconds"),
            Self::PendingDirCreate { path, source } => {
                write!(f, "Failed to create '{}': {source}", path.display())
            }
            Self::PendingSerialize(err) => {
                write!(f, "Failed to serialize the pending install: {err}")
            }
            Self::PendingWrite { path, source } => {
                write!(f, "Failed to write '{}': {source}", path.display())
            }
            Self::WinetricksLogRead(err) => write!(f, "Failed to read winetricks.log: {err}"),
            Self::WinetricksLogWrite(err) => write!(f, "Failed to update winetricks.log: {err}"),
            Self::PrefixDirRead { path, source } => {
                write!(
                    f,
                    "Failed to read prefix directory '{}': {source}",
                    path.display()
                )
            }
            Self::PrefixDirEntry(err) => write!(f, "Failed to read prefix directory entry: {err}"),
            Self::PrefixMetadata { path, source } => {
                write!(
                    f,
                    "Failed to read metadata for '{}': {source}",
                    path.display()
                )
            }
            Self::DllOverrideWrite(err) => write!(f, "Failed to write DLL override file: {err}"),
            Self::DllOverrideApply { action, detail } => {
                write!(f, "Failed to {action} DLL overrides: {detail}")
            }
            Self::UnregisterDllFailed { dll, detail } => {
                write!(f, "Failed to unregister '{dll}': {detail}")
            }
            Self::UninstallerFailed(names) => write!(f, "Could not uninstall {names}"),
            Self::PathEscapesPrefix(relative) => {
                write!(
                    f,
                    "Refusing to remove tracked file '{relative}': path escapes the prefix"
                )
            }
            Self::RemoveTrackedFile { path, source } => {
                write!(
                    f,
                    "Failed to remove tracked file '{}': {source}",
                    path.display()
                )
            }
            Self::Task(err) => {
                if err.is_panic() {
                    write!(f, "blocking task panicked: {err}")
                } else {
                    write!(f, "blocking task canceled: {err}")
                }
            }
        }
    }
}
