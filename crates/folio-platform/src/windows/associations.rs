//! File type associations: the default application for a file and the other
//! applications that Windows offers for its type.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use ::windows::{
    Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{
            ASSOC_FILTER_RECOMMENDED, ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_EXECUTABLE,
            AssocQueryStringW, IAssocHandler, SHAssocEnumHandlers,
        },
    },
    core::{HSTRING, PWSTR},
};

use super::shell_thread::run_on_shell_thread;
use crate::OpenWithApp;

/// The most applications listed for one file, so a crowded registry cannot
/// flood a menu.
const MAX_APPLICATIONS: usize = 24;
const MAX_PATH_UNITS: usize = 1024;

/// The program that opens files like `path` when the user double-clicks them.
pub fn default_application_for(path: &Path) -> Option<PathBuf> {
    let extension = dotted_extension(path)?;
    let mut buffer = [0u16; MAX_PATH_UNITS];
    let mut length = buffer.len() as u32;
    // The query writes at most `length` UTF-16 units, including the terminator.
    let result = unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_IGNOREUNKNOWN,
            ASSOCSTR_EXECUTABLE,
            &HSTRING::from(extension),
            None,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut length,
        )
    };
    // S_FALSE reports a short buffer and returns the required length.
    if result.is_err() || length as usize > buffer.len() {
        return None;
    }
    let text = String::from_utf16_lossy(&buffer[..(length as usize).saturating_sub(1)]);
    let program = PathBuf::from(text);
    program.is_file().then_some(program)
}

/// Desktop programs that Windows lists for the type of `path`, default first.
/// Packaged apps are left out because Folio starts programs by file path.
pub fn list_open_with_apps(path: &Path) -> Vec<OpenWithApp> {
    let Some(extension) = dotted_extension(path) else {
        return Vec::new();
    };
    // Shell handlers can retain thumbnail cache callbacks beyond enumeration.
    // Keep their apartment alive when the requesting worker exits.
    let path = path.to_owned();
    run_on_shell_thread(move || enumerate_apps(&path, &extension)).unwrap_or_default()
}

fn enumerate_apps(path: &Path, extension: &str) -> Vec<OpenWithApp> {
    let Ok(handlers) =
        (unsafe { SHAssocEnumHandlers(&HSTRING::from(extension), ASSOC_FILTER_RECOMMENDED) })
    else {
        return Vec::new();
    };

    let mut apps = Vec::new();
    let mut batch: [Option<IAssocHandler>; 1] = [None];
    loop {
        let mut fetched = 0;
        let advanced = unsafe { handlers.Next(&mut batch, Some(&mut fetched)) };
        if advanced.is_err() || fetched == 0 {
            break;
        }
        if let Some(app) = batch[0].take().and_then(|handler| describe(&handler)) {
            apps.push(app);
        }
    }

    let default_program = default_application_for(path);
    // `false` sorts first, which puts the default program on top.
    apps.sort_by_key(|app| {
        (
            Some(&app.path) != default_program.as_ref(),
            app.name.to_lowercase(),
        )
    });
    apps.dedup_by(|later, earlier| later.path == earlier.path);
    apps.truncate(MAX_APPLICATIONS);
    apps
}

fn describe(handler: &IAssocHandler) -> Option<OpenWithApp> {
    let program = PathBuf::from(take_text(unsafe { handler.GetName() }.ok()?));
    // Packaged apps name themselves by identity, not by a file that exists.
    if !program.is_absolute() || !program.is_file() {
        return None;
    }
    let name = unsafe { handler.GetUIName() }
        .ok()
        .map(take_text)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            program
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
    Some(OpenWithApp {
        name,
        path: program,
    })
}

/// Copy a string that the Shell allocated, then free it.
fn take_text(text: PWSTR) -> String {
    // The Shell returns a terminated string allocated with the COM allocator.
    let copy = unsafe { text.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(text.0.cast())) };
    copy
}

/// The extension of a file, with its dot, as the registry names file types.
fn dotted_extension(path: &Path) -> Option<String> {
    let extension: &OsStr = path.extension()?;
    Some(format!(".{}", extension.to_str()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_keep_their_dot() {
        assert_eq!(
            dotted_extension(Path::new("a/b.txt")).as_deref(),
            Some(".txt")
        );
        assert_eq!(dotted_extension(Path::new("folder")), None);
    }

    #[test]
    fn text_files_have_a_default_program_and_choices() {
        let default_program = default_application_for(Path::new("note.txt"))
            .expect("Windows associates .txt files with a program");
        assert!(default_program.is_file());

        let apps = list_open_with_apps(Path::new("note.txt"));
        assert!(!apps.is_empty(), "Windows lists at least one text editor");
        assert!(
            apps.iter()
                .all(|app| app.path.is_file() && !app.name.is_empty())
        );
        let mut paths: Vec<_> = apps.iter().map(|app| &app.path).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), apps.len(), "applications are listed once");
    }

    #[test]
    fn files_without_an_extension_have_no_association() {
        assert_eq!(default_application_for(Path::new("README")), None);
        assert!(list_open_with_apps(Path::new("README")).is_empty());
    }
}
