//! Network locations: saved connections, address parsing, and reachability
//! checks that never block the caller.
//!
//! Folio stores only where a connection points (server, share, kind). It
//! never stores or handles passwords: the operating system asks for them and
//! keeps them in its own credential store (Windows Credential Manager, macOS
//! Keychain).

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use folio_platform::NetworkIssue;
use serde::{Deserialize, Serialize};

use crate::store::Document;

/// Connections beyond this many are ignored when a file is loaded.
pub const MAX_CONNECTIONS: usize = 100;
/// Reachability checks that may be waiting on a stalled server at once.
const MAX_PENDING_PROBES: usize = 8;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum ConnectionKind {
    /// SMB/CIFS file sharing: Windows shares, NAS devices, Samba.
    Smb,
    /// WebDAV over HTTP or HTTPS.
    WebDav,
}

impl ConnectionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Smb => "Windows file sharing (SMB)",
            Self::WebDav => "WebDAV",
        }
    }
}

/// Where a saved connection points. Contains no credentials.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    pub kind: ConnectionKind,
    pub host: String,
    /// The share name for SMB, or the base path for WebDAV. May be empty for
    /// WebDAV.
    pub share: String,
    /// A folder inside the share to open first, with `/` separators.
    #[serde(default)]
    pub folder: String,
    /// WebDAV only: use HTTPS.
    #[serde(default)]
    pub secure: bool,
    /// WebDAV only: a port other than the scheme's default.
    #[serde(default)]
    pub port: Option<u16>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AddressError {
    Empty,
    /// Not a network address at all, such as a local path.
    NotAnAddress,
    Unsupported(String),
    MissingShare,
    InvalidHost,
    /// The share or folder part holds something that is not a plain name:
    /// `..`, a drive letter, a query or fragment, or control characters.
    UnsafePath,
}

impl fmt::Display for AddressError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("Enter a server address."),
            Self::NotAnAddress => formatter
                .write_str("Enter an address such as \\\\server\\share or smb://server/share."),
            Self::Unsupported(scheme) => write!(
                formatter,
                "Folio cannot connect to {scheme} servers. Use an SMB share (smb://server/share) or a WebDAV address."
            ),
            Self::MissingShare => formatter.write_str(
                "Add the shared folder name, for example \\\\server\\share or smb://server/share.",
            ),
            Self::InvalidHost => formatter.write_str("The server name is not valid."),
            Self::UnsafePath => formatter.write_str(
                "The folder in this address cannot be used. Remove parts such as “..”, “?”, “#”, a drive letter or hidden characters.",
            ),
        }
    }
}

impl std::error::Error for AddressError {}

/// The longest address Folio accepts, and the longest single folder name.
const MAX_ADDRESS_LENGTH: usize = 2048;
const MAX_NAME_LENGTH: usize = 255;

/// A server name: a DNS or NetBIOS name, an IPv4 address, or a bracketed IPv6
/// address. A name that starts with a dot (`\\.\pipe`) would address a Windows
/// device instead of a server.
fn valid_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if let Some(inner) = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return inner.contains(':')
            && inner
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, ':' | '.' | '%' | '-' | '_'));
    }
    !host.starts_with(['.', '-'])
        && host
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_'))
}

/// Whether `name` is one plain file or folder name that cannot step out of
/// the share, name a drive, or mean something else to Windows.
fn safe_name(name: &str, kind: ConnectionKind) -> bool {
    let has_drive_prefix = {
        let mut chars = name.chars();
        chars.next().is_some_and(|ch| ch.is_ascii_alphabetic()) && chars.next() == Some(':')
    };
    // Windows ignores trailing dots and spaces, so ".. " and "..." mean "..".
    let names_nothing = name.trim_end_matches(['.', ' ']).is_empty();
    name.len() <= MAX_NAME_LENGTH
        && !names_nothing
        && !has_drive_prefix
        && !(kind == ConnectionKind::Smb && name.contains(':'))
        && !name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | '<' | '>' | '"' | '|' | '?' | '*')
        })
}

/// Separate `host:port`, taking care of bracketed IPv6 addresses.
fn split_port(authority: &str) -> Result<(&str, Option<u16>), AddressError> {
    let (host, port) = match authority.find("]:") {
        Some(end) => (&authority[..=end], Some(&authority[end + 2..])),
        None if authority.starts_with('[') => (authority, None),
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    let port = port
        .map(|port| port.parse::<u16>().map_err(|_| AddressError::InvalidHost))
        .transpose()?;
    Ok((host, port))
}

/// Undo `%XX` escapes. A `%` that is not followed by two hex digits stays as
/// it is. `None` when the result is not valid text.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).ok()
}

/// Escape everything but letters, digits and `-._~`, as URLs need.
fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The non-empty parts of a path written with `/` or `\\`.
fn path_names(path: &str, escaped: bool) -> Result<Vec<String>, AddressError> {
    path.split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            if escaped {
                percent_decode(part).ok_or(AddressError::UnsafePath)
            } else {
                Ok(part.to_owned())
            }
        })
        .collect()
}

impl Connection {
    /// Understand what a user typed or pasted. Accepts `\\server\share\folder`,
    /// `//server/share`, `smb://[user@]server/share/folder`, and
    /// `http(s)://`, `webdav(s)://`, `dav(s)://` addresses. A user name in the
    /// address is dropped: credentials are the operating system's business.
    pub fn parse(input: &str) -> Result<Self, AddressError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(AddressError::Empty);
        }
        if input.len() > MAX_ADDRESS_LENGTH || input.chars().any(char::is_control) {
            return Err(AddressError::UnsafePath);
        }
        let (scheme, rest, is_url) = if let Some((scheme, rest)) = input.split_once("://") {
            (scheme.to_lowercase(), rest, true)
        } else if let Some(rest) = input
            .strip_prefix("\\\\")
            .or_else(|| input.strip_prefix("//"))
        {
            ("smb".to_owned(), rest, false)
        } else {
            return Err(AddressError::NotAnAddress);
        };
        let kind = match scheme.as_str() {
            "smb" | "cifs" => ConnectionKind::Smb,
            "http" | "https" | "webdav" | "webdavs" | "dav" | "davs" => ConnectionKind::WebDav,
            other => return Err(AddressError::Unsupported(other.to_owned())),
        };
        // A query or fragment would be silently dropped or misread later.
        if is_url && rest.contains(['?', '#']) {
            return Err(AddressError::UnsafePath);
        }
        // A user name can only appear before the first `/`. Later `@`
        // characters belong to folder names.
        let (authority, path) = rest.split_once(['/', '\\']).unwrap_or((rest, ""));
        let authority = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let connection = match kind {
            ConnectionKind::Smb => {
                let mut names = path_names(path, is_url)?.into_iter();
                Self {
                    kind,
                    host: authority.to_owned(),
                    share: names.next().unwrap_or_default(),
                    folder: names.collect::<Vec<_>>().join("/"),
                    secure: false,
                    port: None,
                }
            }
            ConnectionKind::WebDav => {
                let (host, port) = split_port(authority)?;
                Self {
                    kind,
                    host: host.to_owned(),
                    share: path_names(path, true)?.join("/"),
                    folder: String::new(),
                    secure: matches!(scheme.as_str(), "https" | "webdavs" | "davs"),
                    port,
                }
            }
        };
        connection.validate()?;
        Ok(connection)
    }

    /// Checks every part of a connection, whether typed in or loaded from a
    /// file that may have been edited by hand.
    fn validate(&self) -> Result<(), AddressError> {
        if !valid_host(&self.host) {
            return Err(AddressError::InvalidHost);
        }
        if self.kind == ConnectionKind::Smb && self.share.is_empty() {
            return Err(AddressError::MissingShare);
        }
        // An empty name (`a//b`, a leading `/`) never comes from `parse`, so
        // a file holding one was not written by Folio. `safe_name` refuses it.
        let names_are_safe = [&self.share, &self.folder]
            .into_iter()
            .all(|path| path.is_empty() || path.split('/').all(|name| safe_name(name, self.kind)));
        let length = self.host.len() + self.share.len() + self.folder.len();
        let share_is_one_name = self.kind == ConnectionKind::WebDav || !self.share.contains('/');
        if length > MAX_ADDRESS_LENGTH || !names_are_safe || !share_is_one_name {
            return Err(AddressError::UnsafePath);
        }
        Ok(())
    }

    /// A stable name for the connection, used to find it again.
    pub fn id(&self) -> String {
        match self.kind {
            ConnectionKind::Smb => {
                format!(
                    "smb://{}/{}",
                    self.host.to_lowercase(),
                    self.share.to_lowercase()
                )
            }
            ConnectionKind::WebDav => format!(
                "{}://{}{}/{}",
                if self.secure { "davs" } else { "dav" },
                self.host.to_lowercase(),
                self.port.map(|port| format!(":{port}")).unwrap_or_default(),
                self.share
            ),
        }
    }

    /// What to call the connection in lists.
    pub fn display_name(&self) -> String {
        match self.kind {
            ConnectionKind::Smb => format!("{} on {}", self.share, self.host),
            ConnectionKind::WebDav if self.share.is_empty() => self.host.clone(),
            ConnectionKind::WebDav => format!("{} on {}", self.share, self.host),
        }
    }

    /// The address as a URL, which is what macOS mounts. Names are escaped so
    /// that spaces and `%` survive.
    pub fn url(&self) -> String {
        let escaped_path = self
            .share
            .split('/')
            .map(percent_encode)
            .collect::<Vec<_>>()
            .join("/");
        match self.kind {
            ConnectionKind::Smb => format!("smb://{}/{escaped_path}", self.host),
            ConnectionKind::WebDav => format!(
                "{}://{}{}/{escaped_path}",
                if self.secure { "https" } else { "http" },
                self.host,
                self.port.map(|port| format!(":{port}")).unwrap_or_default(),
            ),
        }
    }

    /// The share root as a Windows network path.
    pub fn windows_share_path(&self) -> String {
        match self.kind {
            ConnectionKind::Smb => format!(r"\\{}\{}", self.host, self.share),
            ConnectionKind::WebDav => {
                let mut host = self.host.clone();
                if self.secure {
                    host.push_str("@SSL");
                }
                if let Some(port) = self.port {
                    host.push_str(&format!("@{port}"));
                }
                let mut path = format!(r"\\{host}\DavWWWRoot");
                for part in self.share.split('/').filter(|part| !part.is_empty()) {
                    path.push('\\');
                    path.push_str(part);
                }
                path
            }
        }
    }

    /// The folder to browse once connected. On Windows that is a network path.
    /// On macOS it is where Finder mounts the volume, which is only known once
    /// the connection exists, so the caller passes the mount point.
    pub fn browse_path(&self, mount_point: Option<&Path>) -> Option<PathBuf> {
        let folder = self.folder.replace('/', std::path::MAIN_SEPARATOR_STR);
        let base = if cfg!(windows) {
            PathBuf::from(self.windows_share_path())
        } else {
            mount_point?.to_owned()
        };
        Some(if folder.is_empty() {
            base
        } else {
            base.join(folder)
        })
    }

    /// The name Windows or macOS uses to connect and disconnect.
    pub fn system_name(&self) -> String {
        if cfg!(windows) {
            self.windows_share_path()
        } else {
            self.url()
        }
    }
}

/// The saved connections. Contains no credentials.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connections {
    items: Vec<Connection>,
}

impl Document for Connections {
    const FILE_NAME: &'static str = "connections.json";
    const DESCRIPTION: &'static str = "Network connections";
    const VERSION: u32 = 1;
    const MAX_BYTES: u64 = 1024 * 1024;
}

impl Connections {
    pub fn items(&self) -> &[Connection] {
        &self.items
    }

    /// Applies limits to a loaded file, which may have been edited by hand.
    pub fn normalized(mut self) -> Self {
        let mut seen = std::collections::HashSet::new();
        self.items
            .retain(|connection| connection.validate().is_ok() && seen.insert(connection.id()));
        self.items.truncate(MAX_CONNECTIONS);
        self
    }

    /// Saves `connection`, replacing one for the same server and share.
    /// Returns `false` when the list is full.
    pub fn add(&mut self, connection: Connection) -> bool {
        let id = connection.id();
        if let Some(existing) = self.items.iter_mut().find(|item| item.id() == id) {
            *existing = connection;
            return true;
        }
        if self.items.len() >= MAX_CONNECTIONS {
            return false;
        }
        self.items.push(connection);
        true
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.id() != id);
        self.items.len() != before
    }

    pub fn get(&self, id: &str) -> Option<&Connection> {
        self.items.iter().find(|item| item.id() == id)
    }
}

/// The result of checking whether a network location answers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reachability {
    Online {
        latency: Duration,
    },
    /// The location answered with an error.
    Failed {
        issue: Option<NetworkIssue>,
        message: String,
    },
    /// No answer arrived within the allowed time. The check may still be
    /// stuck in the operating system.
    TimedOut,
    /// Earlier checks have not finished, so no new one was started.
    Busy,
}

impl Reachability {
    pub fn is_online(&self) -> bool {
        matches!(self, Self::Online { .. })
    }

    /// Words for the user.
    pub fn describe(&self) -> String {
        match self {
            Self::Online { latency } if *latency > Duration::from_millis(750) => {
                format!("Online · slow ({} ms)", latency.as_millis())
            }
            Self::Online { .. } => "Online".into(),
            Self::Failed {
                issue: Some(issue), ..
            } => issue.explanation().into(),
            Self::Failed { message, .. } => message.clone(),
            Self::TimedOut => "Not answering".into(),
            Self::Busy => "Checking…".into(),
        }
    }
}

static PENDING_PROBES: AtomicUsize = AtomicUsize::new(0);

/// Check whether `path` can be listed, without ever waiting longer than
/// `timeout`. The listing runs on its own thread because a stalled server can
/// keep a file system call blocked for a minute or more; at most eight such
/// threads exist at a time. Safe to call from a worker thread.
pub fn probe(path: &Path, timeout: Duration) -> Reachability {
    probe_with(path, timeout, |path| {
        // macOS lists a folder from its cache long after the server has gone.
        #[cfg(target_os = "macos")]
        folio_platform::contact_server(path)?;
        std::fs::read_dir(path).map(drop)
    })
}

/// [`probe`] with the file system call replaced, so tests can simulate a
/// stalled or failing server.
pub fn probe_with(
    path: &Path,
    timeout: Duration,
    check: impl FnOnce(&Path) -> io::Result<()> + Send + 'static,
) -> Reachability {
    if PENDING_PROBES.fetch_add(1, Ordering::AcqRel) >= MAX_PENDING_PROBES {
        PENDING_PROBES.fetch_sub(1, Ordering::AcqRel);
        return Reachability::Busy;
    }
    let (sender, receiver) = mpsc::channel();
    let path = path.to_owned();
    let started = Instant::now();
    let spawned = std::thread::Builder::new()
        .name("Folio network check".into())
        .spawn(move || {
            let result = check(&path);
            PENDING_PROBES.fetch_sub(1, Ordering::AcqRel);
            let _ = sender.send(result);
        });
    if spawned.is_err() {
        PENDING_PROBES.fetch_sub(1, Ordering::AcqRel);
        return Reachability::Busy;
    }
    match receiver.recv_timeout(timeout) {
        Ok(Ok(())) => Reachability::Online {
            latency: started.elapsed(),
        },
        Ok(Err(error)) => Reachability::Failed {
            issue: folio_platform::network_issue(&error),
            message: error.to_string(),
        },
        Err(_) => Reachability::TimedOut,
    }
}

/// How long to wait before checking an unreachable location again. Doubles
/// after each failure, up to a minute, and starts over after a success.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    const FIRST: Duration = Duration::from_secs(5);
    const LONGEST: Duration = Duration::from_secs(60);

    pub fn record(&mut self, reachability: &Reachability) {
        if reachability.is_online() {
            self.failures = 0;
        } else {
            self.failures = self.failures.saturating_add(1);
        }
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// The delay before the next check. A reachable location is checked
    /// every thirty seconds, enough to notice a lost connection.
    pub fn delay(&self) -> Duration {
        if self.failures == 0 {
            return Duration::from_secs(30);
        }
        Self::FIRST
            .saturating_mul(1u32 << (self.failures - 1).min(4))
            .min(Self::LONGEST)
    }
}

/// Whether `path` is on a network file system.
pub fn is_network_location(path: &Path) -> bool {
    folio_platform::is_network_path(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_in_every_common_form_name_the_same_share() {
        let expected = Connection::parse(r"\\nas\photos").unwrap();
        assert_eq!(expected.kind, ConnectionKind::Smb);
        assert_eq!(
            (expected.host.as_str(), expected.share.as_str()),
            ("nas", "photos")
        );
        for form in [
            "//nas/photos",
            "smb://nas/photos",
            "smb://ann@nas/photos/",
            "SMB://nas/photos",
            "  smb://nas/photos  ",
        ] {
            let parsed = Connection::parse(form).unwrap();
            assert_eq!(parsed.id(), expected.id(), "{form}");
        }
        let folder = Connection::parse(r"\\nas\photos\2026\summer").unwrap();
        assert_eq!(folder.folder, "2026/summer");
        assert_eq!(folder.id(), expected.id());
    }

    #[test]
    fn bad_addresses_explain_what_is_wrong() {
        assert_eq!(Connection::parse("  "), Err(AddressError::Empty));
        assert_eq!(Connection::parse(r"\\nas"), Err(AddressError::MissingShare));
        assert_eq!(
            Connection::parse(r"\\nas\"),
            Err(AddressError::MissingShare)
        );
        assert_eq!(
            Connection::parse(r"\\bad host\share"),
            Err(AddressError::InvalidHost)
        );
        assert!(matches!(
            Connection::parse("ftp://files.example.com/pub"),
            Err(AddressError::Unsupported(scheme)) if scheme == "ftp"
        ));
        assert_eq!(
            Connection::parse("C:\\Users"),
            Err(AddressError::NotAnAddress)
        );
        assert_eq!(
            Connection::parse("https://[::1]:8080/dav").map(|c| (c.host, c.port)),
            Ok(("[::1]".to_owned(), Some(8080)))
        );
        assert!(
            Connection::parse("smb://nas/photos")
                .map(|connection| connection.url())
                .is_ok_and(|url| url == "smb://nas/photos")
        );
    }

    #[test]
    fn only_the_part_before_the_first_slash_can_hold_a_user_name() {
        let folder = Connection::parse("smb://nas/photos/trip@other/folder").unwrap();
        assert_eq!(folder.host, "nas");
        assert_eq!(folder.share, "photos");
        assert_eq!(folder.folder, "trip@other/folder");

        let signed_in = Connection::parse("smb://ann:p%40ss@nas/photos/a@b").unwrap();
        assert_eq!(
            (signed_in.host.as_str(), signed_in.folder.as_str()),
            ("nas", "a@b")
        );
        assert_eq!(
            Connection::parse(r"\\nas\photos\who@example")
                .unwrap()
                .folder,
            "who@example"
        );

        let web = Connection::parse("https://ann@cloud.example/files/a@b").unwrap();
        assert_eq!(
            (web.host.as_str(), web.share.as_str()),
            ("cloud.example", "files/a@b")
        );
        // An `@` in the share position must not turn the share into the host.
        assert_eq!(
            Connection::parse("smb://nas/photos@elsewhere")
                .unwrap()
                .share,
            "photos@elsewhere"
        );
    }

    #[test]
    fn addresses_with_unsafe_parts_are_refused() {
        for address in [
            "https://cloud.example/dav?token=1",
            "https://cloud.example/dav#top",
            "smb://nas/photos?x",
            "smb://nas/photos#top",
            "smb://nas/photos/../secret",
            r"\\nas\photos\..\..\c$",
            r"\\nas\photos\.. \x",
            r"\\nas\photos\...",
            "smb://nas/photos/%2e%2E/x",
            "smb://nas/photos%2F..%2Fx",
            "smb://nas/photos%5C..%5Cx",
            "https://cloud.example/a/%2e%2e/b",
            r"\\nas\C:\Windows",
            r"\\nas\photos\C:\Windows",
            r"\\nas\photos\file:stream",
            "https://cloud.example/D:/x",
            "smb://nas/pho\u{7}tos",
            "smb://nas/photos/bad%00name",
            "smb://nas/photos/%FF",
            r"\\nas\photos\a|b",
            r"\\nas\photos\a*",
        ] {
            assert_eq!(
                Connection::parse(address),
                Err(AddressError::UnsafePath),
                "{address:?}"
            );
        }
        for address in [
            r"\\.\pipe\anything",
            r"\\.\C$",
            r"\\?\C:\Windows",
            r"\\..\share",
            "smb://./share",
            "smb://-nas/share",
            "smb://C:/share",
            "smb://nas:445/share",
            "https://./dav",
        ] {
            assert!(
                matches!(
                    Connection::parse(address),
                    Err(AddressError::InvalidHost | AddressError::MissingShare)
                ),
                "{address:?}"
            );
        }
    }

    #[test]
    fn escaped_names_are_understood_and_written_back_safely() {
        let spaced = Connection::parse("smb://nas/My%20Photos/2026%20trip").unwrap();
        assert_eq!(spaced.share, "My Photos");
        assert_eq!(spaced.folder, "2026 trip");
        assert_eq!(spaced.url(), "smb://nas/My%20Photos");
        assert_eq!(spaced.windows_share_path(), r"\\nas\My Photos");
        // The address macOS mounts parses back to the same connection.
        assert_eq!(Connection::parse(&spaced.url()).unwrap().id(), spaced.id());

        let literal = Connection::parse(r"\\nas\100%").unwrap();
        assert_eq!(literal.share, "100%");
        assert_eq!(literal.url(), "smb://nas/100%25");
        assert_eq!(Connection::parse(&literal.url()).unwrap().share, "100%");

        let web = Connection::parse("https://cloud.example/My%20Files").unwrap();
        assert_eq!(web.share, "My Files");
        assert_eq!(web.url(), "https://cloud.example/My%20Files");
        assert_eq!(
            web.windows_share_path(),
            r"\\cloud.example@SSL\DavWWWRoot\My Files"
        );
        assert!(Connection::parse("https://[fe80::1%en0]:8443/dav").is_ok());
    }

    #[test]
    fn webdav_addresses_map_to_windows_paths() {
        let secure = Connection::parse("https://cloud.example.com:8443/remote.php/dav").unwrap();
        assert_eq!(secure.kind, ConnectionKind::WebDav);
        assert_eq!(secure.port, Some(8443));
        assert!(secure.secure);
        assert_eq!(
            secure.windows_share_path(),
            r"\\cloud.example.com@SSL@8443\DavWWWRoot\remote.php\dav"
        );
        let plain = Connection::parse("http://nas.local/files").unwrap();
        assert_eq!(plain.windows_share_path(), r"\\nas.local\DavWWWRoot\files");
        assert_eq!(plain.url(), "http://nas.local/files");
        assert!(Connection::parse("https://host:notaport/x").is_err());
    }

    #[test]
    fn saved_connections_never_contain_credentials_and_stay_unique() {
        let mut saved = Connections::default();
        assert!(saved.add(Connection::parse("smb://user:secret@nas/photos").unwrap()));
        assert!(saved.add(Connection::parse(r"\\NAS\Photos\2026").unwrap()));
        assert_eq!(saved.items().len(), 1);
        let text = serde_json::to_string(&saved).unwrap();
        assert!(!text.contains("secret") && !text.contains("user"));
        assert_eq!(saved.items()[0].folder, "2026");
        assert!(saved.remove("smb://nas/photos"));
        assert!(saved.items().is_empty());
    }

    #[test]
    fn loaded_connection_lists_are_limited_and_cleaned() {
        let mut items: Vec<_> = (0..MAX_CONNECTIONS + 20)
            .map(|index| Connection::parse(&format!("smb://host{index}/share")).unwrap())
            .collect();
        items.push(Connection::parse("smb://host1/share").unwrap());
        items.push(Connection {
            kind: ConnectionKind::Smb,
            host: "bad host".into(),
            share: "x".into(),
            folder: String::new(),
            secure: false,
            port: None,
        });
        let cleaned = Connections { items }.normalized();
        assert_eq!(cleaned.items().len(), MAX_CONNECTIONS);
    }

    #[test]
    fn saved_files_with_unsafe_connections_are_cleaned_on_load() {
        let saved = r#"{ "items": [
            { "kind": "Smb", "host": "nas", "share": "photos", "folder": "2026" },
            { "kind": "Smb", "host": "nas", "share": "docs", "folder": "../../Windows" },
            { "kind": "Smb", "host": "nas", "share": "C:", "folder": "" },
            { "kind": "Smb", "host": "nas", "share": "a/b", "folder": "" },
            { "kind": "Smb", "host": ".", "share": "pipe", "folder": "" },
            { "kind": "Smb", "host": "?", "share": "C:", "folder": "" },
            { "kind": "Smb", "host": "nas", "share": "music", "folder": "a\u0007b" },
            { "kind": "WebDav", "host": "cloud.example", "share": "files/../..", "folder": "" },
            { "kind": "WebDav", "host": "cloud.example", "share": "files?x=1", "folder": "" },
            { "kind": "WebDav", "host": "cloud.example", "share": "files", "folder": "a//b" },
            { "kind": "WebDav", "host": "cloud.example", "share": "files/a@b", "secure": true, "port": 8443 }
        ] }"#;
        let loaded: Connections = serde_json::from_str(saved).unwrap();
        let cleaned = loaded.normalized();
        let kept: Vec<_> = cleaned.items().iter().map(Connection::id).collect();
        assert_eq!(
            kept,
            ["smb://nas/photos", "davs://cloud.example:8443/files/a@b"]
        );
    }

    #[test]
    fn a_stalled_server_never_blocks_the_caller() {
        let started = Instant::now();
        let outcome = probe_with(Path::new("/stalled"), Duration::from_millis(60), |_| {
            std::thread::sleep(Duration::from_millis(400));
            Ok(())
        });
        assert_eq!(outcome, Reachability::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(300));
    }

    #[test]
    fn probe_results_describe_failures_in_plain_words() {
        let reachable = probe_with(Path::new("/ok"), Duration::from_secs(2), |_| Ok(()));
        assert!(reachable.is_online());
        let denied = probe_with(Path::new("/denied"), Duration::from_secs(2), |_| {
            Err(io::Error::from(io::ErrorKind::TimedOut))
        });
        assert_eq!(
            denied.describe(),
            NetworkIssue::TimedOut.explanation(),
            "{denied:?}"
        );
        let local = probe(&std::env::temp_dir(), Duration::from_secs(5));
        assert!(local.is_online(), "{local:?}");
    }

    #[test]
    fn reconnect_attempts_back_off_and_reset() {
        let mut backoff = Backoff::default();
        assert_eq!(backoff.delay(), Duration::from_secs(30));
        let down = Reachability::TimedOut;
        let mut delays = Vec::new();
        for _ in 0..7 {
            backoff.record(&down);
            delays.push(backoff.delay().as_secs());
        }
        assert_eq!(delays, [5, 10, 20, 40, 60, 60, 60]);
        backoff.record(&Reachability::Online {
            latency: Duration::ZERO,
        });
        assert_eq!(backoff.delay(), Duration::from_secs(30));
        assert_eq!(backoff.failures(), 0);
    }
}
