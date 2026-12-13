use std::{ffi::OsString, fs, path::Path, time::Instant};

use folio_core::{EntryKind, Scan};

use crate::{Result, report::Run};

const WARMUPS: usize = 3;
const SAMPLES: usize = 31;
const QUERY: &str = "REPORT-";

pub(super) fn run(root: &Path, entries: usize) -> Result<Run> {
    let mut run = Run::new(root, entries, WARMUPS)?;
    let fixture = tempfile::Builder::new()
        .prefix("navigation-")
        .tempdir_in(root)?;
    let path = fixture.path();
    let mut expected = Vec::with_capacity(entries);
    let mut expected_matches = Vec::new();

    // Reverse the numeric suffixes so an insertion-ordered filesystem still
    // exercises the sort. Mix directory records, common extensions and Unicode.
    for index in (0..entries).rev() {
        let prefix = ["report", "Łódź", "notes", "IMG", "草稿"][index % 5];
        let folder = index % 64 == 0;
        let name = if folder {
            format!("Folder-{index:07}")
        } else {
            let extension = ["pdf", "jpg", "txt"][index % 3];
            format!("{prefix}-{index:07}.{extension}")
        };
        let item = path.join(&name);
        if folder {
            fs::create_dir(&item)?;
        } else {
            fs::File::create_new(&item)?;
            if prefix == "report" {
                expected_matches.push(OsString::from(&name));
            }
        }
        expected.push((!folder, OsString::from(name)));
    }
    expected.sort_unstable();
    expected_matches.sort_unstable();

    for iteration in 0..WARMUPS + SAMPLES {
        let start = Instant::now();
        let mut scan = Scan::open(path)?;
        let mut directory = scan.advance(|| false)?;
        let mut rows = directory.rows("", false, || false)?;
        let first = start.elapsed();
        if rows.is_empty() {
            return Err("No first results".into());
        }
        while !directory.is_complete() {
            directory = scan.advance(|| false)?;
            rows = directory.rows("", false, || false)?;
        }
        let complete = start.elapsed();
        let filter_start = Instant::now();
        let filtered = directory.rows(QUERY, false, || false)?;
        let filter = filter_start.elapsed();

        // Never reward a short, incomplete or incorrectly ordered listing.
        let actual = rows.iter().map(|&id| {
            let entry = directory.entry(id);
            (entry.kind() != EntryKind::Folder, entry.name())
        });
        if !actual.eq(expected
            .iter()
            .map(|(file, name)| (*file, name.as_os_str())))
            || !filtered
                .iter()
                .map(|&id| directory.entry(id).name())
                .eq(&expected_matches)
        {
            return Err("Listing or filter validation failed".into());
        }
        if iteration >= WARMUPS {
            run.record(first, complete, filter);
        }
    }
    fixture.close()?;
    Ok(run)
}
