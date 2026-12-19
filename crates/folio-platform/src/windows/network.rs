//! Windows network shares. Connections are made by the operating system:
//! Windows shows its own credential prompt and keeps credentials in its
//! credential store. Folio never sees a password.

use std::{
    io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use windows_sys::Win32::{
    Foundation::{HANDLE, NO_ERROR},
    NetworkManagement::{
        NetManagement::NetApiBufferFree,
        WNet::{
            CONNECT_INTERACTIVE, CONNECT_PROMPT, CONNECT_TEMPORARY, NETRESOURCEW,
            RESOURCE_GLOBALNET, RESOURCETYPE_DISK, WNetAddConnection3W, WNetCancelConnection2W,
            WNetCloseEnum, WNetEnumResourceW, WNetOpenEnumW,
        },
    },
    Storage::FileSystem::{NetShareEnum, SHARE_INFO_1},
};

use crate::{NetworkIssue, NetworkServer, NetworkShare};

const ERROR_CANCELLED: u32 = 1223;
const ERROR_NOT_CONNECTED: u32 = 2250;
const ERROR_NO_MORE_ITEMS: u32 = 259;
const ERROR_MORE_DATA: u32 = 234;
const RESOURCEDISPLAYTYPE_SERVER: u32 = 2;
const RESOURCEUSAGE_CONTAINER: u32 = 2;
/// `STYPE_DISKTREE`. Print queues, pipes and devices have other types, and
/// administrative shares set the high bit.
const SHARE_TYPE_MASK: u32 = 0x8000_00FF;
const SHARE_TYPE_DISK: u32 = 0;
/// Look no deeper than domain → server.
const MAX_ENUMERATION_DEPTH: usize = 3;
const MAX_SERVERS: usize = 512;

/// Explain a Windows error code a network file system can return.
pub(crate) fn classify_network_code(code: i32) -> Option<NetworkIssue> {
    Some(match code {
        // ERROR_BAD_NETPATH, ERROR_BAD_NET_NAME, ERROR_NO_NET_OR_BAD_PATH
        53 | 67 | 1203 => NetworkIssue::NotFound,
        // ERROR_NETWORK_UNREACHABLE, ERROR_HOST_UNREACHABLE, ERROR_CONNECTION_REFUSED,
        // ERROR_NETWORK_BUSY, ERROR_REM_NOT_LIST, ERROR_UNEXP_NET_ERR
        1231 | 1232 | 1225 | 54 | 51 | 59 => NetworkIssue::Unreachable,
        // ERROR_SEM_TIMEOUT, ERROR_TIMEOUT
        121 | 1460 => NetworkIssue::TimedOut,
        // ERROR_NETNAME_DELETED, ERROR_CONNECTION_UNAVAIL, ERROR_NOT_CONNECTED,
        // ERROR_DEVICE_NOT_CONNECTED, ERROR_CONNECTION_ABORTED
        64 | 1201 | 2250 | 1167 | 1236 => NetworkIssue::Disconnected,
        // ERROR_LOGON_FAILURE, ERROR_SESSION_CREDENTIAL_CONFLICT, ERROR_NO_LOGON_SERVERS,
        // ERROR_BAD_USERNAME, ERROR_NOT_AUTHENTICATED
        1326 | 1219 | 1311 | 2202 | 1244 => NetworkIssue::AuthRequired,
        // ERROR_ACCESS_DENIED, ERROR_NETWORK_ACCESS_DENIED
        5 | 65 => NetworkIssue::AccessDenied,
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
        32 | 33 => NetworkIssue::Locked,
        // ERROR_INVALID_HANDLE, ERROR_FILE_INVALID: a handle the server forgot
        6 | 1006 => NetworkIssue::Stale,
        _ => return None,
    })
}

fn wide_text(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn from_wide_ptr(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    // The system returns terminated strings that live in its enumeration
    // buffer, which outlives this call.
    let length = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) })
}

/// Connect to `\\server\share` without assigning a drive letter. Windows
/// prompts for credentials itself when the server asks for them and offers to
/// remember them in its credential store. Returns the path to browse.
pub fn connect_share(remote: &str) -> io::Result<PathBuf> {
    let mut name = wide_text(remote);
    let resource = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpRemoteName: name.as_mut_ptr(),
        ..Default::default()
    };
    // Both buffers are terminated and live until the call returns. Null
    // credentials make Windows use the saved ones or ask the user.
    let result = unsafe {
        WNetAddConnection3W(
            std::ptr::null_mut(),
            &resource,
            std::ptr::null(),
            std::ptr::null(),
            CONNECT_INTERACTIVE | CONNECT_PROMPT | CONNECT_TEMPORARY,
        )
    };
    match result {
        NO_ERROR => Ok(PathBuf::from(remote)),
        ERROR_CANCELLED => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "The connection was cancelled",
        )),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// End the connection Windows holds to `\\server\share`. `mount` is only used
/// on macOS, where a share is mounted at a folder. Nothing connected counts
/// as disconnected. Files that are open keep the connection (Windows reports
/// that as an error).
pub fn disconnect_share(remote: &str, mount: Option<&Path>) -> io::Result<()> {
    let _ = mount;
    let name = wide_text(remote);
    // The name is terminated. Not forcing leaves open files alone.
    match unsafe { WNetCancelConnection2W(name.as_ptr(), 0, 0) } {
        NO_ERROR | ERROR_NOT_CONNECTED => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// Whether `path` is a UNC path (`\\server\share\…`), including the extended
/// `\\?\UNC\` form.
pub fn is_network_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// Computers Windows can see in the network neighborhood. Blocks while the
/// network answers, so run it on a worker. Returns what was found even when
/// discovery is switched off, which on current Windows versions often yields
/// an empty list.
pub fn discover_servers() -> io::Result<Vec<NetworkServer>> {
    let mut found = Vec::new();
    enumerate(std::ptr::null(), 0, &mut found)?;
    found.sort_by_key(|server: &NetworkServer| server.name.to_lowercase());
    found.dedup();
    Ok(found)
}

fn enumerate(
    container: *const NETRESOURCEW,
    depth: usize,
    found: &mut Vec<NetworkServer>,
) -> io::Result<()> {
    let mut handle: HANDLE = std::ptr::null_mut();
    // `container` is either null (the network root) or a record returned by an
    // earlier enumeration that is still alive in the caller's buffer.
    let opened = unsafe {
        WNetOpenEnumW(
            RESOURCE_GLOBALNET,
            RESOURCETYPE_DISK,
            0,
            container,
            &mut handle,
        )
    };
    if opened != NO_ERROR {
        return Err(io::Error::from_raw_os_error(opened as i32));
    }
    let mut buffer = vec![0u64; 16 * 1024 / 8];
    loop {
        let mut count = u32::MAX;
        let mut size = (buffer.len() * 8) as u32;
        // `buffer` is eight-byte aligned and `size` is its length in bytes.
        let result =
            unsafe { WNetEnumResourceW(handle, &mut count, buffer.as_mut_ptr().cast(), &mut size) };
        match result {
            NO_ERROR => {
                let records = buffer.as_ptr().cast::<NETRESOURCEW>();
                for index in 0..count as usize {
                    // The system wrote `count` records at the start of the buffer.
                    let record = unsafe { &*records.add(index) };
                    if record.dwDisplayType == RESOURCEDISPLAYTYPE_SERVER {
                        let name = from_wide_ptr(record.lpRemoteName);
                        let name = name.trim_start_matches('\\').to_owned();
                        if !name.is_empty() && found.len() < MAX_SERVERS {
                            found.push(NetworkServer { name });
                        }
                    } else if record.dwUsage & RESOURCEUSAGE_CONTAINER != 0
                        && depth + 1 < MAX_ENUMERATION_DEPTH
                    {
                        let _ = enumerate(record, depth + 1, found);
                    }
                }
            }
            ERROR_MORE_DATA => buffer = vec![0u64; (size as usize).div_ceil(8) + 1],
            ERROR_NO_MORE_ITEMS => break,
            code => {
                // The enumeration handle is closed below.
                unsafe { WNetCloseEnum(handle) };
                return Err(io::Error::from_raw_os_error(code as i32));
            }
        }
    }
    unsafe { WNetCloseEnum(handle) };
    Ok(())
}

/// The shared folders `server` offers to this user. Contacts the server, so
/// run it on a worker and only after the user asked.
pub fn list_shares(server: &str) -> io::Result<Vec<NetworkShare>> {
    let name = wide_text(&format!(r"\\{}", server.trim_start_matches('\\')));
    let mut buffer: *mut u8 = std::ptr::null_mut();
    let (mut read, mut total, mut resume) = (0u32, 0u32, 0u32);
    // Level 1 returns SHARE_INFO_1 records in a system-allocated buffer that
    // must be released with NetApiBufferFree.
    let result = unsafe {
        NetShareEnum(
            name.as_ptr(),
            1,
            &mut buffer,
            u32::MAX,
            &mut read,
            &mut total,
            &mut resume,
        )
    };
    if result != NO_ERROR {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let mut shares = Vec::new();
    let records = buffer.cast::<SHARE_INFO_1>();
    for index in 0..read as usize {
        // The system wrote `read` records at the start of the buffer.
        let record = unsafe { &*records.add(index) };
        if record.shi1_type & SHARE_TYPE_MASK == SHARE_TYPE_DISK {
            shares.push(NetworkShare {
                name: from_wide_ptr(record.shi1_netname),
                comment: from_wide_ptr(record.shi1_remark),
            });
        }
    }
    unsafe { NetApiBufferFree(buffer.cast()) };
    shares.sort_by_key(|share| share.name.to_lowercase());
    Ok(shares)
}
