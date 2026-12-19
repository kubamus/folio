//! Benchmarks of search and indexing on a generated tree: how long building,
//! reconciling and querying the filename index take, and how long a regular
//! expression, fuzzy query, filter query, direct scan and content search take.
//!
//! The tree is built under `target/perf` and removed afterwards. Nothing
//! outside it is read, and no system search service is used, so the timings
//! describe Folio's own index.

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use folio_core::search::{
    IndexStore, MatchMode, Plan, ScanOptions, SearchRequest,
    engine::{Update, run},
    index::reconcile,
};

use crate::{Result, workloads::Samples};

/// Files per generated folder.
const FILES_PER_FOLDER: usize = 100;
const EXTENSIONS: [&str; 5] = ["txt", "md", "pdf", "png", "rs"];

pub(super) fn prepare(root: &Path, entries: usize) -> Result<()> {
    for folder_index in 0..entries.div_ceil(FILES_PER_FOLDER) {
        let folder = root.join(format!("folder-{folder_index:05}"));
        fs::create_dir_all(&folder)?;
        let in_this_folder = FILES_PER_FOLDER.min(entries - folder_index * FILES_PER_FOLDER);
        for file_index in 0..in_this_folder {
            let number = folder_index * FILES_PER_FOLDER + file_index;
            let extension = EXTENSIONS[number % EXTENSIONS.len()];
            let name = format!("report-{number:06}.{extension}");
            // One short line each; a single file holds the word the content
            // benchmark looks for.
            let body = if number == entries / 2 {
                "quarterly figures with the word marmalade".to_owned()
            } else {
                format!("ordinary text of file {number}")
            };
            fs::write(folder.join(name), body)?;
        }
    }
    Ok(())
}

fn request(text: &str, mode: MatchMode, content: bool) -> SearchRequest {
    SearchRequest {
        text: text.to_owned(),
        mode,
        content,
        favored: None,
        limit: 500,
        now: 1_800_000_000,
    }
}

/// Time one search. Returns (first update with results, complete) durations and the number
/// of hits, so a benchmark that finds nothing is not mistaken for a fast one.
fn timed_search(
    request: &SearchRequest,
    plan: &Plan,
    store: &IndexStore,
    options: &ScanOptions,
) -> Result<(Duration, Duration, usize)> {
    let started = Instant::now();
    let mut first = None;
    let mut hits = 0;
    run(
        request,
        plan,
        store,
        options,
        &|| false,
        &mut |update: Update| {
            hits = update.hits.len();
            if hits > 0 {
                first.get_or_insert_with(|| started.elapsed());
            }
        },
    )?;
    Ok((first.unwrap_or_default(), started.elapsed(), hits))
}

fn record(samples: &mut Samples, name: &str, duration: Duration) {
    samples
        .entry(name.to_owned())
        .or_default()
        .push(duration.as_nanos() as u64);
}

pub(super) fn workload(root: &Path, scenario: &str, entries: usize) -> Result<Samples> {
    let mut samples = Samples::new();
    let options = ScanOptions::default();
    let store = IndexStore::new();
    let plan = Plan {
        index: vec![root.to_owned()],
        ..Plan::default()
    };

    let started = Instant::now();
    store.scan_tree(root, &options, &|| false, &|| {}, &mut |_| {})?;
    let build = started.elapsed();
    let last = format!("report-{:06}", entries - 1);

    if scenario == "search.content" {
        // Contents are searched on demand with no index, so this is the cost
        // the user waits for.
        let wanted = request("marmalade", MatchMode::Contains, true);
        let content_plan = Plan {
            live: vec![root.to_owned()],
            ..Plan::default()
        };
        let (first, complete, hits) = timed_search(&wanted, &content_plan, &store, &options)?;
        if hits == 0 {
            return Err("The content search found nothing".into());
        }
        record(&mut samples, "search.content_first_ns", first);
        record(&mut samples, "search.content_complete_ns", complete);
        return Ok(samples);
    }

    record(&mut samples, "search.index_build_ns", build);

    let started = Instant::now();
    reconcile(&store, &[root.to_owned()], &options, &|| false, &|| {})?;
    record(
        &mut samples,
        "search.reconcile_unchanged_ns",
        started.elapsed(),
    );

    let queries = [
        ("name", request(&last, MatchMode::Contains, false)),
        ("name_common", request("report", MatchMode::Contains, false)),
        (
            "fuzzy",
            request(&last.replace("report", "rpt"), MatchMode::Fuzzy, false),
        ),
        (
            "regex",
            request(r"^report-00421\d\.md$", MatchMode::Regex, false),
        ),
        (
            "filter",
            request("ext:pdf min:1b", MatchMode::Contains, false),
        ),
    ];
    for (name, query) in queries {
        let (first, complete, hits) = timed_search(&query, &plan, &store, &options)?;
        if hits == 0 {
            return Err(format!("The {name} query found nothing").into());
        }
        record(&mut samples, &format!("search.{name}_first_ns"), first);
        record(
            &mut samples,
            &format!("search.{name}_complete_ns"),
            complete,
        );
    }

    // The same name query when nothing is indexed yet: a direct read.
    let live_plan = Plan {
        live: vec![root.to_owned()],
        ..Plan::default()
    };
    let (_, complete, hits) = timed_search(
        &request(&last, MatchMode::Contains, false),
        &live_plan,
        &IndexStore::new(),
        &options,
    )?;
    if hits == 0 {
        return Err("The direct scan found nothing".into());
    }
    record(&mut samples, "search.live_scan_complete_ns", complete);
    Ok(samples)
}
