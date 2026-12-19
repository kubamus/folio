//! Authenticated updates.
//!
//! [`start`] launches a background thread that, only in a release build that
//! was configured with a real update endpoint, public key and publisher
//! identity, periodically
//!
//! 1. fetches the signed manifest for this platform and channel,
//! 2. verifies its Ed25519 signature before reading anything in it,
//! 3. checks channel, freshness, platform and version (no downgrades),
//! 4. downloads the artifact into a private folder, enforcing the signed size
//!    and SHA-256,
//!
//! and then keeps the result *staged* until the user agrees. [`staged_update`]
//! tells the interface that one is waiting, and [`install_staged_update`]
//! (called only after the user said yes) re-verifies the file and the
//! operating-system signature, then hands it to the OS installer.
//!
//! Without a complete configuration nothing runs: the updater fails closed.
//! The format and rules are in `packaging/updates/README.md`.
//!
//! Compile-time configuration (environment variables when building):
//!
//! | Variable | Meaning |
//! |---|---|
//! | `FOLIO_UPDATE_ENDPOINT` | `https://` base URL serving `<channel>/<platform>/<version>/manifest.json` and `.sig` |
//! | `FOLIO_UPDATE_PUBLIC_KEY` | raw 32-byte Ed25519 public key, base64 |
//! | `FOLIO_UPDATE_PUBLISHER` | Windows: signing certificate common name. macOS: Apple Team ID |
//! | `FOLIO_UPDATE_CHANNEL` | optional, default `stable` |

mod install;
mod manifest;
mod staging;
mod transport;

use std::{
    fmt,
    path::PathBuf,
    sync::{Mutex, MutexGuard, Once, PoisonError},
    thread,
    time::Duration,
};

use time::OffsetDateTime;
use url::Url;

use install::ExpectedSigner;
use manifest::{
    Artifact, Offer, OfferContext, UpdatePublicKey, Version, is_valid_channel, verify_offer,
};
use staging::{UpdateDirectory, verify_staged_file};
use transport::{HttpsSource, UpdateSource, fetch_manifest};

/// The first check waits, so that it never competes with starting up.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const DEFAULT_CHANNEL: &str = "stable";

/// Why an update step stopped. In every case the installed version keeps
/// running and nothing partial is used.
#[derive(Debug)]
pub(crate) enum UpdateError {
    /// The manifest, signature or file must not be trusted.
    Untrusted(String),
    Network(String),
    Storage(String),
    /// The operating system's signature check failed, or the installer could
    /// not be started.
    Installer(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, message) = match self {
            Self::Untrusted(message) => ("Update rejected", message),
            Self::Network(message) => ("Update download failed", message),
            Self::Storage(message) => ("Update storage failed", message),
            Self::Installer(message) => ("Update installer failed", message),
        };
        write!(formatter, "{kind}: {message}")
    }
}

impl std::error::Error for UpdateError {}

/// An update that is downloaded and verified, waiting for the user's consent.
#[derive(Clone, Debug)]
pub(crate) struct StagedUpdate {
    version: Version,
    path: PathBuf,
    artifact: Artifact,
    publisher: String,
}

impl StagedUpdate {
    /// The version offered, for example `1.1.0`.
    pub(crate) fn version(&self) -> String {
        self.version.to_string()
    }
}

struct SharedState {
    staged: Option<StagedUpdate>,
    last_error: Option<String>,
}

static STATE: Mutex<SharedState> = Mutex::new(SharedState {
    staged: None,
    last_error: None,
});

fn shared_state() -> MutexGuard<'static, SharedState> {
    // The state is plain data, so a panic elsewhere cannot leave it invalid.
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The update waiting for the user's decision, if any.
pub(crate) fn staged_update() -> Option<StagedUpdate> {
    shared_state().staged.clone()
}

/// The most recent failed check, for diagnostics. Cleared by a later success.
pub(crate) fn last_error() -> Option<String> {
    shared_state().last_error.clone()
}

/// Starts the periodic background checks. Does nothing unless this build was
/// configured for updates. Never blocks the caller.
pub(crate) fn start() {
    static STARTED: Once = Once::new();
    if cfg!(debug_assertions) || cfg!(test) {
        return;
    }
    let Ok(config) = UpdateConfig::from_build_environment() else {
        return;
    };
    STARTED.call_once(|| {
        let spawned = thread::Builder::new()
            .name("folio-updates".to_owned())
            .spawn(move || run_periodic_checks(&config));
        if let Err(error) = spawned {
            shared_state().last_error = Some(format!("Update checks could not start: {error}"));
        }
    });
}

/// Installs the staged update, called after the user agreed.
///
/// The file is re-checked against the signed manifest and the operating
/// system's signature immediately before it runs, because it sat on disk
/// since the download. Returns once the installer has been started; Folio
/// keeps running and the caller decides when to quit so the installer can
/// replace it.
pub(crate) fn install_staged_update() -> Result<(), UpdateError> {
    let staged = shared_state()
        .staged
        .take()
        .ok_or_else(|| UpdateError::Installer("no update is staged".to_owned()))?;
    let result = launch_installer(&staged);
    if result.is_err() {
        shared_state().staged = Some(staged);
    }
    result
}

fn launch_installer(staged: &StagedUpdate) -> Result<(), UpdateError> {
    verify_staged_file(&staged.path, &staged.artifact)?;
    install::verify_os_signature(
        &staged.path,
        &ExpectedSigner {
            publisher: &staged.publisher,
            version: staged.version,
        },
    )?;
    install::hand_off_to_installer(&staged.path)
}

/// Where the update service gets its trust from. Fixed at build time.
struct UpdateConfig {
    endpoint: Url,
    public_key: UpdatePublicKey,
    channel: String,
    publisher: String,
    platform: &'static str,
    installer_extension: &'static str,
}

impl UpdateConfig {
    fn from_build_environment() -> Result<Self, &'static str> {
        Self::new(
            option_env!("FOLIO_UPDATE_ENDPOINT"),
            option_env!("FOLIO_UPDATE_PUBLIC_KEY"),
            option_env!("FOLIO_UPDATE_PUBLISHER"),
            option_env!("FOLIO_UPDATE_CHANNEL"),
            current_platform(),
        )
    }

    fn new(
        endpoint: Option<&str>,
        public_key: Option<&str>,
        publisher: Option<&str>,
        channel: Option<&str>,
        platform: Option<(&'static str, &'static str)>,
    ) -> Result<Self, &'static str> {
        let (platform, installer_extension) = platform.ok_or("updates are not supported here")?;
        let endpoint = endpoint
            .and_then(|text| Url::parse(text).ok())
            .filter(is_real_endpoint)
            .ok_or("no real https update endpoint is configured")?;
        let public_key = public_key
            .and_then(UpdatePublicKey::from_base64)
            .ok_or("no valid update public key is configured")?;
        let publisher = publisher
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or("no publisher identity is configured")?;
        let channel = channel.unwrap_or(DEFAULT_CHANNEL);
        if !is_valid_channel(channel) {
            return Err("the update channel is not valid");
        }
        Ok(Self {
            endpoint,
            public_key,
            channel: channel.to_owned(),
            publisher: publisher.to_owned(),
            platform,
            installer_extension,
        })
    }

    /// `<endpoint>/<channel>/<platform>/<running version>/<file name>`. These
    /// path segments are all the server learns about this machine.
    fn url_for(&self, running_version: Version, file_name: &str) -> Url {
        let mut url = self.endpoint.clone();
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop_if_empty().extend([
                self.channel.as_str(),
                self.platform,
                &running_version.to_string(),
                file_name,
            ]);
        }
        url
    }
}

/// The platform name used in manifests and the file type of its installer.
fn current_platform() -> Option<(&'static str, &'static str)> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some(("windows-x86_64", "exe"))
    } else if cfg!(target_os = "macos") {
        Some(("macos-universal", "dmg"))
    } else {
        None
    }
}

/// An HTTPS URL on a host that can exist. Placeholder and local hosts mean the
/// build was configured from a template and must not check for updates.
fn is_real_endpoint(url: &Url) -> bool {
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    let is_placeholder = ["invalid", "example", "test", "localhost", "local"]
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
        || ["example.com", "example.net", "example.org"]
            .iter()
            .any(|name| host == *name || host.ends_with(&format!(".{name}")));
    url.scheme() == "https"
        && url.username().is_empty()
        && url.query().is_none()
        && url.fragment().is_none()
        && !is_placeholder
        && !matches!(url.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)))
}

fn run_periodic_checks(config: &UpdateConfig) {
    let version = option_env!("FOLIO_RELEASE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    let Ok(running_version) = version.parse::<Version>() else {
        return;
    };
    let Some(directory) = update_directory() else {
        return;
    };
    let source = HttpsSource::new();
    let mut delay = FIRST_CHECK_DELAY;
    loop {
        thread::sleep(delay);
        delay = CHECK_INTERVAL;
        let Ok(_lock) = directory.lock_for_check() else {
            continue;
        };
        let outcome = check_for_update(
            config,
            running_version,
            &directory,
            &source,
            OffsetDateTime::now_utc(),
        );
        let mut state = shared_state();
        match outcome {
            Ok(Some(staged)) => {
                state.last_error = None;
                state.staged = Some(staged);
                // One staged update is enough; the user decides what happens next.
                return;
            }
            Ok(None) => state.last_error = None,
            Err(error) => state.last_error = Some(error.to_string()),
        }
    }
}

fn update_directory() -> Option<UpdateDirectory> {
    let path = dirs::data_local_dir()?.join("Folio").join("updates");
    UpdateDirectory::open(path).ok()
}

/// One complete check. `Ok(None)` means Folio is up to date.
fn check_for_update(
    config: &UpdateConfig,
    running_version: Version,
    directory: &UpdateDirectory,
    source: &dyn UpdateSource,
    now: OffsetDateTime,
) -> Result<Option<StagedUpdate>, UpdateError> {
    let (manifest_bytes, signature) = fetch_manifest(
        source,
        &config.url_for(running_version, "manifest.json"),
        &config.url_for(running_version, "manifest.json.sig"),
    )?;
    let context = OfferContext {
        channel: &config.channel,
        platform: config.platform,
        running_version,
        newest_staged_version: directory.newest_staged_version(),
        now,
    };
    let Some(Offer { version, artifact }) =
        verify_offer(&config.public_key, &manifest_bytes, &signature, &context)?
    else {
        return Ok(None);
    };

    let path = directory.staged_path(version, config.platform, config.installer_extension);
    // A file from an earlier run is reused only after it proves itself again.
    if verify_staged_file(&path, &artifact).is_err() {
        directory.stage(source.open_artifact(&artifact.url)?, &artifact, &path)?;
    }
    directory.record_staged_version(version)?;
    directory.remove_stale_files(&path);
    Ok(Some(StagedUpdate {
        version,
        path,
        artifact,
        publisher: config.publisher.clone(),
    }))
}

#[cfg(test)]
mod tests;
