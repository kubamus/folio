//! Observe confirmation behavior on fresh synthetic files only. A refusal is
//! recorded as an outcome rather than treated as a harness failure.
use folio_core::operations::{Conflict, Operation, Progress, Removal};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;

fn observe(dir: &Path, preserve_time: bool) -> Result<Value, Box<dyn std::error::Error>> {
    let name = if preserve_time {
        "same-stamp.bin"
    } else {
        "different-length.bin"
    };
    let path = dir.join(name);
    let mut file = fs::File::create_new(&path)?;
    file.write_all(b"first")?;
    drop(file);
    let before = fs::symlink_metadata(&path)?;
    let ticket = Removal::prepare(path.clone(), true)?;
    let replacement = if preserve_time {
        &b"later"[..]
    } else {
        &b"later version"[..]
    };
    fs::write(&path, replacement)?;
    if preserve_time {
        let handle = fs::OpenOptions::new().write(true).open(&path)?;
        handle.set_times(fs::FileTimes::new().set_modified(before.modified()?))?;
    }
    let after = fs::symlink_metadata(&path)?;
    let same_stamp = before.len() == after.len()
        && before.created().ok() == after.created().ok()
        && before.modified()? == after.modified()?
        && before.file_type() == after.file_type();
    assert_eq!(preserve_time, same_stamp);
    assert_eq!(fs::read(&path)?, replacement);
    let result = Operation::RemoveConfirmed(ticket).run(Conflict::Ask, &Progress::default());
    let retained = path.try_exists()?;
    if retained {
        assert_eq!(fs::read(&path)?, replacement);
        fs::remove_file(&path)?;
    }
    Ok(
        json!({"same_stamp":same_stamp,"operation_returned_success":result.is_ok(),
              "changed_contents_retained":retained,"error":result.err().map(|error|error.kind().to_string())}),
    )
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = fs::canonicalize(std::env::args_os().nth(1).ok_or("Pass the run directory")?)?;
    let dir = Path::new(&root).join("confirmation-fixture");
    fs::create_dir(&dir)?;
    let cases = [observe(&dir, false)?, observe(&dir, true)?];
    fs::remove_dir(&dir)?;
    let output = fs::File::create_new(Path::new(&root).join("confirmation.json"))?;
    serde_json::to_writer_pretty(output, &cases)?;
    println!("{cases:?}");
    Ok(())
}
