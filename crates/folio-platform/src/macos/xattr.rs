//! Extended attributes through the system calls, never following a symbolic
//! link, so a link's own attributes are what the user sees and edits.
//!
//! These calls never read file content, so they do not download an online-only
//! item.

use std::{
    ffi::{CStr, CString, c_char, c_void},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
};

/// The value of an attribute that is far larger than this is not metadata the
/// inspector wants to load, such as a resource fork.
pub(super) const MAX_VALUE_BYTES: usize = 64 * 1024;

pub(super) fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "A path cannot contain a null character",
        )
    })
}

/// Whether `error` says that the attribute or the filesystem feature is absent
/// rather than that something went wrong.
pub(super) fn is_missing(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOATTR | libc::ENOTSUP | libc::EOPNOTSUPP)
    )
}

/// The names of all attributes of `path`, each as the raw bytes that the
/// system uses so that later calls name the same attribute.
pub(super) fn list_names(path: &CStr) -> io::Result<Vec<CString>> {
    // The list can change between asking for its size and reading it.
    for _ in 0..3 {
        // SAFETY: `path` is NUL terminated and a null buffer of size 0 only asks
        // for the length.
        let length = unsafe {
            libc::listxattr(path.as_ptr(), std::ptr::null_mut(), 0, libc::XATTR_NOFOLLOW)
        };
        if length < 0 {
            return Err(io::Error::last_os_error());
        }
        if length == 0 {
            return Ok(Vec::new());
        }
        let mut buffer = vec![0u8; length as usize];
        // SAFETY: `buffer` has room for `buffer.len()` bytes.
        let read = unsafe {
            libc::listxattr(
                path.as_ptr(),
                buffer.as_mut_ptr().cast::<c_char>(),
                buffer.len(),
                libc::XATTR_NOFOLLOW,
            )
        };
        if read < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ERANGE) {
                continue;
            }
            return Err(error);
        }
        return Ok(buffer[..read as usize]
            .split(|&byte| byte == 0)
            .filter(|name| !name.is_empty())
            .filter_map(|name| CString::new(name).ok())
            .collect());
    }
    Err(io::Error::other("The attributes kept changing while read"))
}

/// The size in bytes of attribute `name`.
pub(super) fn value_size(path: &CStr, name: &CStr) -> io::Result<u64> {
    // SAFETY: both strings are NUL terminated; a null buffer asks for the size.
    let size = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    u64::try_from(size).map_err(|_| io::Error::last_os_error())
}

/// The value of attribute `name`, or an error if it is longer than
/// [`MAX_VALUE_BYTES`].
pub(super) fn read_value(path: &CStr, name: &CStr) -> io::Result<Vec<u8>> {
    for _ in 0..3 {
        let size = value_size(path, name)? as usize;
        if size > MAX_VALUE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The attribute is too large to read",
            ));
        }
        let mut buffer = vec![0u8; size];
        // SAFETY: `buffer` has room for `buffer.len()` bytes.
        let read = unsafe {
            libc::getxattr(
                path.as_ptr(),
                name.as_ptr(),
                buffer.as_mut_ptr().cast::<c_void>(),
                buffer.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        if read >= 0 {
            buffer.truncate(read as usize);
            return Ok(buffer);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ERANGE) {
            return Err(error);
        }
    }
    Err(io::Error::other("The attribute kept changing while read"))
}

/// Replace the value of attribute `name`, creating it when it is absent.
pub(super) fn write_value(path: &CStr, name: &CStr, value: &[u8]) -> io::Result<()> {
    // SAFETY: `value` is valid for `value.len()` bytes and both strings are NUL
    // terminated.
    let result = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast::<c_void>(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Remove attribute `name`. An attribute that is already absent is not an
/// error.
pub(super) fn remove(path: &CStr, name: &CStr) -> io::Result<()> {
    // SAFETY: both strings are NUL terminated.
    let result = unsafe { libc::removexattr(path.as_ptr(), name.as_ptr(), libc::XATTR_NOFOLLOW) };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ENOATTR) {
        Ok(())
    } else {
        Err(error)
    }
}
