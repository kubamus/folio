//! macOS network shares. Mounting goes through the system's own mount
//! command, which prompts for credentials itself and keeps them in the
//! Keychain. Folio never sees a password.
//!
//! Folio never guesses where a share is mounted or which volume to eject. It
//! asks the kernel's mount table which volume came from the address, and
//! only ever unmounts a volume that table ties to the saved connection.

use std::{
    io::{self, Read},
    net::{TcpStream, ToSocketAddrs},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::{NetworkIssue, NetworkServer, NetworkShare};

/// File system types that mean a volume lives on another computer.
const NETWORK_FILE_SYSTEMS: [&str; 6] = ["smbfs", "afpfs", "nfs", "webdav", "ftp", "cifs"];
/// Mounting waits for the user to type a password, so it may take a while.
const MOUNT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const UNMOUNT_TIMEOUT: Duration = Duration::from_secs(60);
/// How long Bonjour is listened to for file servers, and how long one server
/// gets to say where it can be reached.
const BROWSE_WINDOW: Duration = Duration::from_secs(3);
const RESOLVE_WINDOW: Duration = Duration::from_secs(2);
/// How long a server gets to accept a connection when checking that it is there.
const SERVER_CONTACT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_DISCOVERED_SERVERS: usize = 16;
/// How long to wait for the last output of a helper that has ended.
const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(500);
/// A helper that prints more than this is not behaving; the rest is dropped.
const MAX_HELPER_OUTPUT: usize = 256 * 1024;

/// Explain a BSD error code a network file system can return.
pub(crate) fn classify_network_code(code: i32) -> Option<NetworkIssue> {
    Some(match code {
        libc::ENETDOWN | libc::ENETUNREACH | libc::EHOSTUNREACH | libc::ECONNREFUSED => {
            NetworkIssue::Unreachable
        }
        libc::EHOSTDOWN => NetworkIssue::Unreachable,
        libc::ETIMEDOUT => NetworkIssue::TimedOut,
        libc::ENOTCONN | libc::ECONNRESET | libc::ECONNABORTED => NetworkIssue::Disconnected,
        libc::ESTALE => NetworkIssue::Stale,
        libc::EAUTH | libc::ENEEDAUTH => NetworkIssue::AuthRequired,
        libc::EACCES | libc::EPERM => NetworkIssue::AccessDenied,
        libc::ENOENT => NetworkIssue::NotFound,
        libc::EBUSY => NetworkIssue::Locked,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Helper programs
// ---------------------------------------------------------------------------

/// What a helper program printed before it ended or was stopped.
struct HelperRun {
    /// `None` when Folio stopped the helper.
    status: Option<ExitStatus>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Bytes read from a helper's pipe on a separate thread, so a helper that
/// fills the pipe never stalls and what it printed is kept even when it has
/// to be stopped.
struct PipeCollector {
    bytes: Arc<Mutex<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
}

impl PipeCollector {
    fn start(pipe: Option<Box<dyn Read + Send>>) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&bytes);
        let reader = pipe.map(|mut pipe| {
            std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(count) = pipe.read(&mut chunk) {
                    if count == 0 {
                        break;
                    }
                    let mut bytes = shared
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let room = MAX_HELPER_OUTPUT.saturating_sub(bytes.len());
                    bytes.extend_from_slice(&chunk[..count.min(room)]);
                }
            })
        });
        Self { bytes, reader }
    }

    fn inspect<T>(&self, look: impl FnOnce(&[u8]) -> T) -> T {
        let bytes = self
            .bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        look(&bytes)
    }

    /// Collect what is left in the pipe once the helper is gone. A program the
    /// helper started may keep the pipe open, so the wait is short and what
    /// was read so far is the answer.
    fn finish(mut self) -> Vec<u8> {
        if let Some(reader) = self.reader.take() {
            let waited_since = Instant::now();
            while !reader.is_finished() && waited_since.elapsed() < PIPE_DRAIN_GRACE {
                std::thread::sleep(Duration::from_millis(5));
            }
            if reader.is_finished() {
                let _ = reader.join();
            }
        }
        let mut bytes = self
            .bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *bytes)
    }
}

/// Run `command` until it exits, `is_complete` accepts what it printed so
/// far, or `limit` passes. A helper that is stopped keeps what it printed, so
/// a long-running browse command that never ends on its own still yields its
/// answers. The helper never outlives this call.
fn run_bounded(
    mut command: Command,
    limit: Duration,
    is_complete: impl Fn(&[u8]) -> bool,
) -> io::Result<HelperRun> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = PipeCollector::start(
        child
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let stderr = PipeCollector::start(
        child
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        if started.elapsed() >= limit || stdout.inspect(&is_complete) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok(HelperRun {
        status,
        stdout: stdout.finish(),
        stderr: stderr.finish(),
    })
}

/// The last non-empty line a helper complained about, for the user.
fn last_message_line(text: &[u8]) -> Option<String> {
    String::from_utf8_lossy(text)
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(|line| line.chars().take(300).collect())
}

// ---------------------------------------------------------------------------
// Matching a mounted volume to an address
// ---------------------------------------------------------------------------

/// Where a share lives, as written in a URL or in the mount table (`//user@host/share`
/// for SMB, `http://host/path` for WebDAV).
#[derive(Debug, Eq, PartialEq)]
struct ShareSource {
    scheme: Option<String>,
    host: String,
    /// Names after the host, unescaped and lower case, joined with `/`.
    path: String,
}

impl ShareSource {
    fn parse(text: &str) -> Option<Self> {
        let (scheme, rest) = match text.split_once("://") {
            Some((scheme, rest)) => (Some(scheme.to_ascii_lowercase()), rest),
            None => (None, text.strip_prefix("//")?),
        };
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host)
            .to_lowercase();
        if host.is_empty() {
            return None;
        }
        let path = path
            .split('/')
            .filter(|name| !name.is_empty())
            .map(|name| percent_decode(name).to_lowercase())
            .collect::<Vec<_>>()
            .join("/");
        Some(Self { scheme, host, path })
    }

    /// Whether `mounted_from` (what the kernel records as a volume's source)
    /// names this share. Compared by host and path, never by volume name.
    fn is_mounted_as(&self, mounted_from: &str) -> bool {
        let Some(mounted) = Self::parse(mounted_from) else {
            return false;
        };
        let schemes_agree = match (&self.scheme, &mounted.scheme) {
            (Some(wanted), Some(found)) => wanted == found,
            _ => true,
        };
        schemes_agree && self.host == mounted.host && self.path == mounted.path
    }
}

impl ShareSource {
    /// `host:port` to connect to, or `None` when the host is a Bonjour service
    /// such as `NAS._smb._tcp.local`, which is not a computer name.
    fn server_address(&self) -> Option<String> {
        if self.host.contains("._tcp.") {
            return None;
        }
        // The colons inside an IPv6 address are followed by its `]`.
        let has_port = self
            .host
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok());
        if has_port {
            return Some(self.host.clone());
        }
        let port = match self.scheme.as_deref() {
            None | Some("smb") => 445,
            Some("http") => 80,
            Some("https") => 443,
            Some(_) => return None,
        };
        Some(format!("{}:{port}", self.host))
    }
}

fn percent_decode(text: &str) -> String {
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
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Of the volumes that appeared for a share after mounting it, which one is
/// the result. A volume that was already mounted is reused. Never picks
/// between several candidates.
fn mount_point_for_new_connection(before: &[PathBuf], after: &[PathBuf]) -> io::Result<PathBuf> {
    let added: Vec<PathBuf> = after
        .iter()
        .filter(|mount| !before.contains(mount))
        .cloned()
        .collect();
    match (added.as_slice(), after) {
        ([only], _) | ([], [only]) => Ok(only.clone()),
        ([], []) => Err(io::Error::other(
            "macOS connected, but did not say where the share is mounted",
        )),
        _ => Err(io::Error::other(
            "This share is mounted more than once. Eject the extra copies in Finder and try again",
        )),
    }
}

/// The volume to eject for a connection. `recorded` is where Folio saw it
/// mounted; it is used only while the mount table still ties it to the
/// address. `None` means nothing is mounted, so there is nothing to eject.
fn mount_point_to_unmount(
    mounted: &[PathBuf],
    recorded: Option<&Path>,
) -> io::Result<Option<PathBuf>> {
    if let Some(recorded) = recorded
        && mounted.iter().any(|mount| mount == recorded)
    {
        return Ok(Some(recorded.to_owned()));
    }
    match mounted {
        [] => Ok(None),
        [only] => Ok(Some(only.clone())),
        _ => Err(io::Error::other(
            "This share is mounted more than once. Eject it in Finder",
        )),
    }
}

/// The kernel's list of mounted network volumes: where each came from and
/// where it is mounted. Never contacts a server, so a stalled share cannot
/// block it.
fn mounted_network_volumes() -> io::Result<Vec<(String, PathBuf)>> {
    let record_size = std::mem::size_of::<libc::statfs>();
    // Volumes can be mounted between asking for the count and asking for the
    // records, so leave room and ask again if the table outgrew it.
    for _ in 0..3 {
        // A null buffer asks only how many file systems are mounted.
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        let capacity = count as usize + 8;
        // SAFETY: `statfs` holds only integers and character arrays, for which
        // all-zero bytes are a valid value.
        let mut records = vec![unsafe { std::mem::zeroed::<libc::statfs>() }; capacity];
        let buffer_bytes = (capacity * record_size) as libc::c_int;
        // The buffer holds `capacity` writable records, which is `buffer_bytes`.
        let filled =
            unsafe { libc::getfsstat(records.as_mut_ptr(), buffer_bytes, libc::MNT_NOWAIT) };
        if filled < 0 {
            return Err(io::Error::last_os_error());
        }
        if (filled as usize) < capacity {
            records.truncate(filled as usize);
            return Ok(records.iter().filter_map(network_volume).collect());
        }
    }
    Err(io::Error::other(
        "The list of mounted volumes kept changing",
    ))
}

fn network_volume(record: &libc::statfs) -> Option<(String, PathBuf)> {
    let text = |field: &[libc::c_char]| -> Vec<u8> {
        field
            .iter()
            .take_while(|&&byte| byte != 0)
            .map(|&byte| byte as u8)
            .collect()
    };
    let file_system = String::from_utf8_lossy(&text(&record.f_fstypename)).into_owned();
    NETWORK_FILE_SYSTEMS
        .contains(&file_system.as_str())
        .then(|| {
            let source = String::from_utf8_lossy(&text(&record.f_mntfromname)).into_owned();
            let mount_point =
                PathBuf::from(std::ffi::OsStr::from_bytes(&text(&record.f_mntonname)));
            (source, mount_point)
        })
}

/// Where the volumes that came from `share` are mounted, in a stable order.
fn mount_points_of(share: &ShareSource) -> io::Result<Vec<PathBuf>> {
    let mut mounts: Vec<PathBuf> = mounted_network_volumes()?
        .into_iter()
        .filter(|(source, _)| share.is_mounted_as(source))
        .map(|(_, mount_point)| mount_point)
        .collect();
    mounts.sort();
    Ok(mounts)
}

/// The `smb://`, `http://` or `https://` address of a share Folio may mount.
fn supported_share(url: &str) -> io::Result<ShareSource> {
    ShareSource::parse(url)
        .filter(|share| {
            !url.chars().any(char::is_control)
                && share
                    .scheme
                    .as_deref()
                    .is_some_and(|scheme| matches!(scheme, "smb" | "http" | "https"))
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "This address cannot be mounted",
            )
        })
}

// ---------------------------------------------------------------------------
// Connecting and disconnecting
// ---------------------------------------------------------------------------

/// Mount `smb://server/share` (or an `http(s)://` WebDAV address) and return
/// the folder it is mounted at, as reported by the mount table. macOS shows
/// its own connection and password dialogs; closing one gives
/// [`io::ErrorKind::Interrupted`]. Returns only after the share is mounted.
/// Blocks while the user answers, so run it on a worker.
pub fn connect_share(url: &str) -> io::Result<PathBuf> {
    let share = supported_share(url)?;
    let before = mount_points_of(&share)?;
    // `mount volume` is the supported scripting command for this. The address
    // is passed as an argument, never spliced into the script text.
    let mut command = Command::new("/usr/bin/osascript");
    command.args([
        "-e",
        "on run argv",
        "-e",
        "mount volume (item 1 of argv)",
        "-e",
        "end run",
        url,
    ]);
    let run = run_bounded(command, MOUNT_TIMEOUT, |_| false)?;
    match run.status {
        Some(status) if status.success() => {}
        // AppleScript reports a closed dialog as error -128, "User canceled".
        Some(_) if String::from_utf8_lossy(&run.stderr).contains("(-128)") => {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "The connection was cancelled",
            ));
        }
        Some(_) => {
            return Err(io::Error::other(
                last_message_line(&run.stderr)
                    .unwrap_or_else(|| "macOS could not connect to the share".into()),
            ));
        }
        None => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The server did not finish connecting",
            ));
        }
    }
    mount_point_for_new_connection(&before, &mount_points_of(&share)?)
}

/// Eject the volume mounted from `remote` (`smb://server/share`). `mount` is
/// where Folio last saw it; it is trusted only while the mount table still
/// shows that folder as coming from `remote`, so a disk that later took the
/// same name is never touched. Not mounted counts as disconnected.
pub fn disconnect_share(remote: &str, mount: Option<&Path>) -> io::Result<()> {
    let share = supported_share(remote)?;
    let Some(mount) = mount_point_to_unmount(&mount_points_of(&share)?, mount)? else {
        return Ok(());
    };
    // Not forced: files that are open keep the volume mounted.
    let mut command = Command::new("/usr/sbin/diskutil");
    command.arg("unmount").arg(&mount);
    let run = run_bounded(command, UNMOUNT_TIMEOUT, |_| false)?;
    match run.status {
        Some(status) if status.success() => Ok(()),
        Some(_) => Err(io::Error::other(
            last_message_line(&run.stderr)
                .or_else(|| last_message_line(&run.stdout))
                .unwrap_or_else(|| "macOS could not disconnect the volume".into()),
        )),
        None => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "macOS did not finish disconnecting the volume",
        )),
    }
}

/// Whether `path` is on a network file system.
pub fn is_network_path(path: &Path) -> bool {
    use std::ffi::CString;
    let Ok(text) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut info = unsafe { std::mem::zeroed::<libc::statfs>() };
    // The path is terminated and `info` is a writable statfs record.
    if unsafe { libc::statfs(text.as_ptr(), &mut info) } != 0 {
        return false;
    }
    network_volume(&info).is_some()
}

/// Check that the server behind `path` still accepts connections. `Ok` for a
/// path that is not on a network volume.
///
/// Listing the folder is not enough: macOS keeps answering from its cache for
/// a long time after a server has gone. Blocks up to [`SERVER_CONTACT_TIMEOUT`]
/// per address plus the name lookup, so run it on a worker.
pub fn contact_server(path: &Path) -> io::Result<()> {
    let volumes = mounted_network_volumes()?;
    let Some((source, _)) = volumes
        .iter()
        .filter(|(_, mount_point)| path.starts_with(mount_point))
        .max_by_key(|(_, mount_point)| mount_point.components().count())
    else {
        return Ok(());
    };
    match ShareSource::parse(source).and_then(|share| share.server_address()) {
        Some(address) => connect_briefly(&address),
        None => Ok(()),
    }
}

/// Open and close a connection to `address` (`host:port`), trying each of the
/// host's addresses in turn.
fn connect_briefly(address: &str) -> io::Result<()> {
    let mut failure = io::Error::from_raw_os_error(libc::EHOSTUNREACH);
    for address in address.to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, SERVER_CONTACT_TIMEOUT) {
            Ok(_) => return Ok(()),
            Err(error) => failure = error,
        }
    }
    Err(failure)
}

// ---------------------------------------------------------------------------
// Finding servers
// ---------------------------------------------------------------------------

/// Computers advertising file sharing through Bonjour, by the `.local` name
/// they can be reached at. Listens for a few seconds and then asks each
/// computer where it is, so run it on a worker.
pub fn discover_servers() -> io::Result<Vec<NetworkServer>> {
    // `dns-sd -B` never ends by itself: stopping it after a short window is
    // the normal way out, and what it printed until then is the answer.
    let mut browse = Command::new("/usr/bin/dns-sd");
    browse.args(["-B", "_smb._tcp", "local"]);
    let run = run_bounded(browse, BROWSE_WINDOW, |_| false)?;
    if run.status.is_some_and(|status| !status.success()) {
        return Err(io::Error::other("macOS could not look for servers"));
    }
    let instances = parse_bonjour_browse(&String::from_utf8_lossy(&run.stdout));

    // Instance names are display names ("NAS Office"), not addresses. Each
    // one is resolved to a host name at the same time.
    let mut found: Vec<NetworkServer> = std::thread::scope(|scope| {
        let lookups: Vec<_> = instances
            .iter()
            .take(MAX_DISCOVERED_SERVERS)
            .map(|instance| scope.spawn(|| resolve_bonjour_instance(instance)))
            .collect();
        lookups
            .into_iter()
            .filter_map(|lookup| lookup.join().ok().flatten())
            .map(|name| NetworkServer { name })
            .collect()
    });
    found.sort_by_key(|server| server.name.to_lowercase());
    found.dedup_by_key(|server| server.name.to_lowercase());
    Ok(found)
}

/// The host name one advertised file server answers to, or `None` when it
/// does not say within [`RESOLVE_WINDOW`].
fn resolve_bonjour_instance(instance: &str) -> Option<String> {
    let mut resolve = Command::new("/usr/bin/dns-sd");
    resolve.args(["-L", instance, "_smb._tcp", "local"]);
    let run = run_bounded(resolve, RESOLVE_WINDOW, |output| {
        parse_bonjour_resolve(&String::from_utf8_lossy(output)).is_some()
    })
    .ok()?;
    parse_bonjour_resolve(&String::from_utf8_lossy(&run.stdout))
}

/// Pull the advertised instance names out of `dns-sd -B` output. Servers that
/// announced they left (`Rmv`) are dropped.
pub(crate) fn parse_bonjour_browse(output: &str) -> Vec<String> {
    let mut present: Vec<String> = Vec::new();
    for line in output.lines() {
        let Some(name) = line.split("_smb._tcp.").nth(1).map(str::trim) else {
            continue;
        };
        if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_control) {
            continue;
        }
        if line.contains(" Add ") {
            if !present.iter().any(|known| known == name) {
                present.push(name.to_owned());
            }
        } else if line.contains(" Rmv ") {
            present.retain(|known| known != name);
        }
    }
    present.sort_by_key(|name| name.to_lowercase());
    present
}

/// The host name in a `dns-sd -L` answer such as
/// `NAS Office._smb._tcp.local. can be reached at NAS-Office.local.:445`.
pub(crate) fn parse_bonjour_resolve(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let address = line.split("can be reached at ").nth(1)?;
        let (host, _port) = address.split_whitespace().next()?.rsplit_once(':')?;
        let host = host.trim_end_matches('.');
        let is_plain_name = !host.is_empty()
            && host.len() <= 253
            && !host.starts_with(['.', '-'])
            && host
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_'));
        is_plain_name.then(|| host.to_owned())
    })
}

/// The shares a server offers to this user (`smbutil view`). Contacts the
/// server, so run it on a worker and only after the user asked.
pub fn list_shares(server: &str) -> io::Result<Vec<NetworkShare>> {
    let is_plain_name = !server.is_empty()
        && !server.starts_with('-')
        && !server
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | '@' | ' '));
    if !is_plain_name {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The server name is not valid",
        ));
    }
    let mut command = Command::new("/usr/bin/smbutil");
    // `-N` never prompts: shares are listed as a guest or with Keychain data.
    command.args(["view", "-N", &format!("//{server}")]);
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let output = crate::run_helper(command, &cancelled, Duration::from_secs(15))?;
    Ok(parse_smbutil_view(&String::from_utf8_lossy(&output)))
}

pub(crate) fn parse_smbutil_view(output: &str) -> Vec<NetworkShare> {
    // smbutil pads the share name to the Type column. Spaces inside it
    // belong to the name, including in names such as "Team Disk".
    let type_column = output
        .lines()
        .find(|line| line.trim_start().starts_with("Share"))
        .and_then(|header| header.find("Type"));
    output
        .lines()
        .filter_map(|line| {
            let (name, rest) = type_column
                .and_then(|column| line.split_at_checked(column))
                .filter(|(name, _)| name.ends_with(char::is_whitespace))
                .or_else(|| line.split_once(char::is_whitespace))?;
            let name = name.trim();
            let rest = rest.trim_start();
            let (kind, comment) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            (kind == "Disk" && !name.is_empty() && !name.ends_with('$')).then(|| NetworkShare {
                name: name.to_owned(),
                comment: comment.trim().to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bonjour_browse_lines_become_instance_names() {
        let output = "Timestamp     A/R Flags if Domain Service Type Instance Name\n\
            12:00:00.1  Add 3 4 local. _smb._tcp. NAS Office\n\
            12:00:00.2  Add 3 4 local. _smb._tcp. Laptop\n\
            12:00:00.3  Add 2 4 local. _smb._tcp. Laptop\n\
            12:00:00.4  Add 3 4 local. _smb._tcp. Old Disk\n\
            12:00:01.0  Rmv 0 4 local. _smb._tcp. Old Disk\n\
            12:00:01.1  Add 3 4 local. _smb._tcp. -evil\n";
        assert_eq!(parse_bonjour_browse(output), ["Laptop", "NAS Office"]);
    }

    #[test]
    fn bonjour_answers_give_the_host_name_to_connect_to() {
        let output = "Lookup NAS Office._smb._tcp.local\n\
            DATE: ---Sat 19 Dec 2026---\n\
            12:00:00.1  NAS\\032Office._smb._tcp.local. can be reached at NAS-Office.local.:445 (interface 4)\n";
        assert_eq!(
            parse_bonjour_resolve(output).as_deref(),
            Some("NAS-Office.local")
        );
        assert_eq!(
            parse_bonjour_resolve("Lookup NAS Office._smb._tcp.local\n"),
            None
        );
        for bad in [
            "a b.local.:445",
            ".hidden.local.:445",
            "bad/name.local.:445",
            ":445",
        ] {
            let line = format!("x._smb._tcp.local. can be reached at {bad} (interface 4)");
            assert_eq!(parse_bonjour_resolve(&line), None, "{bad}");
        }
    }

    #[test]
    fn mounted_volumes_are_matched_by_host_and_share_only() {
        let nas = ShareSource::parse("smb://NAS.local/My%20Photos").unwrap();
        assert!(nas.is_mounted_as("//ann@nas.local/My%20Photos"));
        assert!(nas.is_mounted_as("//GUEST:@NAS.LOCAL/my photos"));
        assert!(nas.is_mounted_as("smb://nas.local/My Photos/"));
        assert!(!nas.is_mounted_as("//ann@nas.local/Other"));
        assert!(!nas.is_mounted_as("//ann@other.local/My%20Photos"));
        assert!(!nas.is_mounted_as("//ann@nas.local/My%20Photos/sub"));
        // A local disk or a plain volume name is never a match.
        assert!(!nas.is_mounted_as("/dev/disk3s1"));
        assert!(!nas.is_mounted_as("My Photos"));

        let web = ShareSource::parse("https://cloud.example:8443/remote.php/dav").unwrap();
        assert!(web.is_mounted_as("https://cloud.example:8443/remote.php/dav/"));
        assert!(!web.is_mounted_as("http://cloud.example:8443/remote.php/dav"));
        assert!(!web.is_mounted_as("https://cloud.example/remote.php/dav"));
    }

    #[test]
    fn the_server_of_a_mounted_volume_is_found_from_its_source() {
        let address = |source: &str| ShareSource::parse(source).unwrap().server_address();
        for (source, expected) in [
            ("//ann@nas.local/Photos", Some("nas.local:445")),
            ("//ann@127.0.0.1:4455/Photos", Some("127.0.0.1:4455")),
            ("//ann@[fe80::1]/Photos", Some("[fe80::1]:445")),
            ("//ann@[fe80::1]:4455/Photos", Some("[fe80::1]:4455")),
            ("https://cloud.example/dav", Some("cloud.example:443")),
            ("//ann@NAS._smb._tcp.local/Photos", None),
        ] {
            assert_eq!(address(source).as_deref(), expected, "{source}");
        }
    }

    #[test]
    fn a_server_that_stopped_listening_is_noticed() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap().to_string();
        connect_briefly(&address).unwrap();
        drop(server);
        let error = connect_briefly(&address).unwrap_err();
        assert_eq!(
            classify_network_code(error.raw_os_error().unwrap()),
            Some(NetworkIssue::Unreachable)
        );
        // A local folder has no server to ask.
        contact_server(Path::new("/usr")).unwrap();
    }

    #[test]
    fn only_supported_addresses_are_mounted() {
        assert!(supported_share("smb://nas/photos").is_ok());
        assert!(supported_share("https://cloud.example/dav").is_ok());
        for refused in [
            "file:///Volumes/x",
            "afp://nas/x",
            "/Volumes/x",
            "smb://nas/x\n",
            "smb:///x",
        ] {
            assert!(supported_share(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_new_mount_is_chosen_only_when_it_is_unambiguous() {
        let photos = PathBuf::from("/Volumes/photos");
        let copy = PathBuf::from("/Volumes/photos-1");
        let choose = |before: &[&PathBuf], after: &[&PathBuf]| {
            let before: Vec<PathBuf> = before.iter().map(|p| (*p).clone()).collect();
            let after: Vec<PathBuf> = after.iter().map(|p| (*p).clone()).collect();
            mount_point_for_new_connection(&before, &after).ok()
        };
        assert_eq!(choose(&[], &[&photos]), Some(photos.clone()));
        // Already mounted: reuse it.
        assert_eq!(choose(&[&photos], &[&photos]), Some(photos.clone()));
        // A second mount of the same share is the new one.
        assert_eq!(choose(&[&photos], &[&photos, &copy]), Some(copy.clone()));
        // Nothing found, or two candidates with nothing to tell them apart.
        assert_eq!(choose(&[], &[]), None);
        assert_eq!(choose(&[], &[&photos, &copy]), None);
        assert_eq!(choose(&[&photos, &copy], &[&photos, &copy]), None);
    }

    #[test]
    fn ejecting_never_touches_a_volume_the_mount_table_does_not_tie_to_the_share() {
        let photos = PathBuf::from("/Volumes/photos");
        let copy = PathBuf::from("/Volumes/photos-1");
        let usb = PathBuf::from("/Volumes/USB");
        // The recorded mount point is still the share.
        assert_eq!(
            mount_point_to_unmount(&[photos.clone(), copy.clone()], Some(&copy)).unwrap(),
            Some(copy.clone())
        );
        // The recorded folder is something else now, and the share is
        // mounted once elsewhere.
        assert_eq!(
            mount_point_to_unmount(std::slice::from_ref(&photos), Some(&usb)).unwrap(),
            Some(photos.clone())
        );
        // Not mounted at all: nothing to eject, even if the folder exists.
        assert_eq!(mount_point_to_unmount(&[], Some(&usb)).unwrap(), None);
        assert_eq!(mount_point_to_unmount(&[], None).unwrap(), None);
        // Several candidates and no way to choose: refuse.
        assert!(mount_point_to_unmount(&[photos, copy], Some(&usb)).is_err());
    }

    #[test]
    fn a_helper_that_never_ends_still_yields_what_it_printed() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo first; echo second; sleep 30"]);
        let started = Instant::now();
        let run = run_bounded(command, Duration::from_millis(600), |_| false).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(run.status.is_none());
        assert_eq!(String::from_utf8_lossy(&run.stdout), "first\nsecond\n");
    }

    #[test]
    fn a_helper_is_stopped_as_soon_as_its_answer_is_complete() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo found; sleep 30"]);
        let started = Instant::now();
        let run = run_bounded(command, Duration::from_secs(20), |out| {
            out.starts_with(b"found")
        })
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(String::from_utf8_lossy(&run.stdout), "found\n");
        assert_eq!(
            last_message_line(b"first\n\nsecond error \n\n").as_deref(),
            Some("second error")
        );
    }

    #[test]
    fn smbutil_output_lists_only_disk_shares() {
        let output = "Share         Type    Comments\n-------------------------------\n\
            Photos        Disk    Family pictures\nTeam Disk     Disk    Projects\nIPC$          Pipe    IPC Service\nC$            Disk\n";
        let shares = parse_smbutil_view(output);
        assert_eq!(shares.len(), 2);
        assert_eq!(shares[1].name, "Team Disk");
        assert_eq!(shares[1].comment, "Projects");
        assert_eq!(shares[0].name, "Photos");
        assert_eq!(shares[0].comment, "Family pictures");
    }
}
