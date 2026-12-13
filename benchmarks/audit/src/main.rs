//! Release-only adapter for the public filesystem operations and reader.
use folio_core::{
    EntryKind, Scan,
    operations::{Conflict, Operation, Progress, Removal},
};
use serde_json::json;
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::Path,
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const WARMUPS: usize = 5;
const RUNS: usize = 31;
const SUBJECT: &str = "other-0000000";

// The public scan automatically sorts the final page. To measure that algorithm
// alone, compile the unchanged module here and call its private sort on a fresh
// index over the same enumeration. No edits to the application's public API.
#[allow(dead_code)]
mod name_sort {
    include!("../../../crates/folio-core/src/directory.rs");

    pub fn snapshot(path: &Path) -> io::Result<Directory> {
        let mut reader = Scan::open(path)?;
        loop {
            let result = reader.advance(|| false)?;
            if result.is_complete() {
                return Ok(result);
            }
        }
    }

    pub fn time(directory: &Directory, expected: &[std::ffi::OsString]) -> u128 {
        let mut input = directory.clone();
        input.sorted = None;
        let start = std::time::Instant::now();
        input.sort();
        let elapsed = start.elapsed().as_nanos();
        let names = input
            .sorted
            .as_ref()
            .unwrap()
            .iter()
            .map(|&id| input.entry(id).name());
        assert!(names.eq(expected.iter().map(|name| name.as_os_str())));
        elapsed
    }
}

fn expected_names(count: usize) -> Vec<OsString> {
    let mut names = vec![OsString::from("folder")];
    names.extend((0..20).map(|id| OsString::from(format!("match-{id:02}.txt"))));
    names.extend((0..count - 22).map(|id| OsString::from(format!("other-{id:07}"))));
    names.push("z-image.png".into());
    names
}

fn assert_listing(dir: &Path, count: usize) -> Result<()> {
    let mut actual = fs::read_dir(dir)?
        .map(|item| item.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    actual.sort_unstable();
    assert_eq!(actual, expected_names(count));
    Ok(())
}

fn read_listing(dir: &Path, expected: &[OsString]) -> Result<[u128; 3]> {
    let start = Instant::now();
    let mut reader = Scan::open(dir)?;
    let mut listing = reader.advance(|| false)?;
    let mut rows = listing.rows("", false, || false)?;
    let first = start.elapsed().as_nanos();
    assert_eq!(rows.len(), 256);
    while !listing.is_complete() {
        listing = reader.advance(|| false)?;
        rows = listing.rows("", false, || false)?;
    }
    let complete = start.elapsed().as_nanos();
    let filter = Instant::now();
    let hits = listing.rows("MATCH-", false, || false)?;
    let filtered = filter.elapsed().as_nanos();
    assert_eq!(listing.entry(rows[0]).kind(), EntryKind::Folder);
    assert!(
        rows.iter()
            .map(|&id| listing.entry(id).name())
            .eq(expected.iter().map(|s| s.as_os_str()))
    );
    assert_eq!(hits, rows[1..21]);
    Ok([first, complete, filtered])
}

fn timed(op: Operation) -> Result<u128> {
    let progress = Progress::default();
    let start = Instant::now();
    let result = op.run(Conflict::Ask, &progress)?;
    let elapsed = start.elapsed().as_nanos();
    result.ok_or("operation skipped")?;
    Ok(elapsed)
}

fn check_payload(path: &Path, bytes: &[u8]) -> Result<()> {
    if !fs::symlink_metadata(path)?.is_file() || fs::read(path)? != bytes {
        return Err(format!("Unexpected data at {}", path.display()).into());
    }
    Ok(())
}

fn operations(dir: &Path, work: &Path, bytes: &[u8]) -> Result<[u128; 4]> {
    let source = dir.join(SUBJECT);
    let sibling = work.join("transfer.bin");
    let renamed = dir.join("renamed.bin");
    check_payload(&source, bytes)?;
    let copy = timed(Operation::Copy {
        from: source.clone(),
        to: sibling.clone(),
    })?;
    check_payload(&sibling, bytes)?;
    check_payload(&source, bytes)?;
    fs::remove_file(&sibling)?;

    let moved = timed(Operation::Move {
        from: source.clone(),
        to: sibling.clone(),
    })?;
    assert!(!source.try_exists()?);
    check_payload(&sibling, bytes)?;
    Operation::Move {
        from: sibling,
        to: source.clone(),
    }
    .run(Conflict::Ask, &Progress::default())?;

    let rename = timed(Operation::Move {
        from: source.clone(),
        to: renamed.clone(),
    })?;
    assert!(!source.try_exists()?);
    check_payload(&renamed, bytes)?;
    Operation::Move {
        from: renamed,
        to: source.clone(),
    }
    .run(Conflict::Ask, &Progress::default())?;

    check_payload(&source, bytes)?;
    let confirmation = Removal::prepare(source.clone(), true)?;
    let delete = timed(Operation::RemoveConfirmed(confirmation))?;
    assert!(!source.try_exists()?);
    fs::File::create_new(&source)?.write_all(bytes)?;
    check_payload(&source, bytes)?;
    Ok([copy, moved, rename, delete])
}

fn main() -> Result<()> {
    if cfg!(debug_assertions) {
        return Err("Use a release build".into());
    }
    let root = fs::canonicalize(env::args_os().nth(1).ok_or("Pass the run directory")?)?;
    let data = root.join("data");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(data.join("manifest.json"))?)?;
    if manifest["version"] != "folio-audit-v1" {
        return Err("Not an audit fixture".into());
    }
    let payload: Vec<u8> = (0..1_048_576).map(|id| id as u8).collect();
    for count in [1_000, 10_000, 100_000] {
        let folder = data.join(count.to_string());
        let dir = folder.join("listing");
        let work = folder.join("work");
        for path in [&data, &folder, &dir, &work] {
            let metadata = fs::symlink_metadata(path)?;
            if !metadata.is_dir()
                || folio_platform::is_redirect(&metadata)
                || fs::canonicalize(path)? != *path
            {
                return Err("Refusing redirected fixture directory".into());
            }
        }
        assert_listing(&dir, count)?;
        let expected = expected_names(count);
        let source = name_sort::snapshot(&dir)?;
        let mut output = fs::File::create_new(root.join(format!("core-{count}.jsonl")))?;
        for trial in 0..WARMUPS + RUNS {
            let [first, complete, filter] = read_listing(&dir, &expected)?;
            let sort = name_sort::time(&source, &expected);
            let [copy, moved, rename, delete] = operations(&dir, &work, &payload)?;
            let sample = json!({"entries":count, "trial":trial, "warmup":trial<WARMUPS,
                "first_ns":first,"complete_ns":complete,"filter_ns":filter,"sort_ns":sort,
                "copy_ns":copy,"move_ns":moved,"rename_ns":rename,"delete_ns":delete});
            writeln!(output, "{sample}")?;
        }
        assert_listing(&dir, count)?;
        println!("Validated {} trials on {count} entries", WARMUPS + RUNS);
    }
    Ok(())
}
