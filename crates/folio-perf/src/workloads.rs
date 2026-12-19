use folio_core::operations::{Conflict, Operation, Progress};
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::{Result, report::Run};
use std::io::BufRead;

pub(super) type Samples = BTreeMap<String, Vec<u64>>;

pub(super) fn run(
    root: &Path,
    scenario: &str,
    entries: usize,
    warmups: usize,
    repetitions: usize,
) -> Result<Run> {
    let mut run = Run::new(root, entries, warmups)?;
    run.set_scenario(scenario);
    let fixture = tempfile::Builder::new()
        .prefix("workload-")
        .tempdir_in(root)?;
    let directory = fixture.path().canonicalize()?;
    let desktop = matches!(scenario, "desktop" | "concurrent.io");
    let phase2_core = matches!(
        scenario,
        "archive.browse" | "archive.extract" | "workflow.bulk"
    );
    let search = matches!(scenario, "search.index" | "search.content");
    let app = if desktop {
        prepare_browser(&directory, entries)?;
        Some(build_browser()?)
    } else if search {
        crate::search::prepare(&directory, entries)?;
        None
    } else if phase2_core {
        prepare_phase2(&directory, entries)?;
        None
    } else {
        prepare_transfers(&directory, entries)?;
        None
    };
    for iteration in 0..warmups + repetitions {
        let samples = if let Some(app) = &app {
            measure_browser(app, &directory, entries, scenario == "concurrent.io")?
        } else if search {
            crate::search::workload(&directory, scenario, entries)?
        } else if phase2_core {
            phase2_workload(&directory, scenario)?
        } else {
            transfers(&directory, scenario, entries)?
        };
        if iteration >= warmups {
            for (name, values) in samples {
                run.samples.entry(name).or_default().extend(values);
            }
        }
    }
    fixture.close()?;
    Ok(run)
}

fn prepare_phase2(root: &Path, entries: usize) -> io::Result<()> {
    let src = root.join("archive-src");
    fs::create_dir_all(&src)?;
    for i in 0..entries {
        fs::write(src.join(format!("item-{i:04}.txt")), vec![b'a'; 2048])?;
    }
    let zip_path = root.join("bundle.zip");
    folio_core::archive::create_zip(
        &[src],
        &zip_path,
        None,
        &std::sync::atomic::AtomicBool::new(false),
    )?;
    Ok(())
}

fn phase2_workload(root: &Path, scenario: &str) -> Result<Samples> {
    let mut results = Samples::new();
    let zip_path = root.join("bundle.zip");
    match scenario {
        "archive.browse" => {
            let start = Instant::now();
            let entries = folio_core::archive::list_entries(
                &zip_path,
                None,
                &folio_core::archive::ArchiveLimits::default(),
            )?;
            let _ = folio_core::archive::list_virtual_folder(&entries, "archive-src");
            results.insert(
                "archive.browse_ns".into(),
                vec![start.elapsed().as_nanos() as u64],
            );
        }
        "archive.extract" => {
            let out = root.join("extracted");
            let start = Instant::now();
            folio_core::archive::extract_all(
                &zip_path,
                &out,
                None,
                &folio_core::archive::ArchiveLimits::default(),
                &std::sync::atomic::AtomicBool::new(false),
            )?;
            results.insert(
                "archive.extract_ns".into(),
                vec![start.elapsed().as_nanos() as u64],
            );
            fs::remove_dir_all(&out)?;
        }
        "workflow.bulk" => {
            let bulk_dir = root.join("bulk-run");
            fs::create_dir_all(&bulk_dir)?;
            let mut items = Vec::new();
            for i in 0..64 {
                let p = bulk_dir.join(format!("doc_{i:03}.txt"));
                fs::write(&p, b"sample")?;
                items.push((p, false));
            }
            let rule = folio_core::bulk_rename::BulkRenameRule {
                find: "doc_".into(),
                replace: "report_".into(),
                preserve_extension: true,
                ..Default::default()
            };
            let start = Instant::now();
            let plan = folio_core::bulk_rename::preview(&items, &rule);
            let progress = Progress::default();
            folio_core::bulk_rename::apply(&plan, &progress)?;
            let size_prog = folio_core::size::FolderSizeProgress::default();
            let _ = folio_core::size::calculate_folder_size(&bulk_dir, &size_prog)?;
            results.insert(
                "workflow.bulk_ns".into(),
                vec![start.elapsed().as_nanos() as u64],
            );
            fs::remove_dir_all(&bulk_dir)?;
        }
        _ => {}
    }
    Ok(results)
}

fn prepare_transfers(root: &Path, entries: usize) -> io::Result<()> {
    let small = root.join("small");
    fs::create_dir(&small)?;
    for index in 0..entries {
        fs::write(small.join(index.to_string()), vec![index as u8; 4096])?;
    }
    fs::write(root.join("large"), vec![0x5a; 16 * 1024 * 1024])
}

fn transfers(root: &Path, scenario: &str, entries: usize) -> Result<Samples> {
    let mut results = Samples::new();
    for (name, item) in [
        ("transfer.small_files", "small"),
        ("transfer.large_files", "large"),
    ] {
        if scenario != "operations" && scenario != name {
            continue;
        }
        let source = root.join(item);
        let target = root.join("copy");
        let copy = Operation::Copy {
            from: source.clone(),
            to: target.clone(),
        };
        let progress = Progress::default();
        let start = Instant::now();
        copy.run(Conflict::Ask, &progress)?
            .ok_or("Transfer skipped")?;
        let elapsed = start.elapsed();
        if item == "small" {
            if fs::read_dir(&target)?.count() != entries {
                return Err("Wrong file count".into());
            }
            for index in 0..entries {
                if fs::read(target.join(index.to_string()))? != vec![index as u8; 4096] {
                    return Err("Small file content mismatch".into());
                }
            }
            fs::remove_dir_all(&target)?;
        } else {
            if fs::read(&target)? != fs::read(&source)? {
                return Err("Large file content mismatch".into());
            }
            fs::remove_file(&target)?;
        }
        results.insert(format!("{name}_ns"), vec![elapsed.as_nanos() as u64]);
    }
    Ok(results)
}

fn prepare_browser(root: &Path, count: usize) -> Result<()> {
    let listing = root.join("listing");
    let folder = listing.join("folder");
    fs::create_dir_all(&folder)?;
    for index in 0..32 {
        fs::write(folder.join(format!("child-{index:02}")), b"fixture")?;
    }
    for index in 0..20 {
        fs::write(listing.join(format!("match-{index:02}.txt")), b"match")?;
    }
    for index in 0..count - 22 {
        fs::File::create_new(listing.join(format!("other-{index:07}")))?;
    }
    image::RgbaImage::from_pixel(800, 600, image::Rgba([36, 90, 178, 255]))
        .save(listing.join("z-image.png"))?;
    fs::write(root.join("concurrent-source"), vec![0xa5; 1024 * 1024])?;
    Ok(())
}

fn build_browser() -> Result<PathBuf> {
    let status = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "--release",
            "-p",
            "folio",
            "--features",
            "native-benchmark",
        ])
        .status()?;
    if !status.success() {
        return Err("Could not build the native benchmark".into());
    }
    Ok(env::current_exe()?.with_file_name(format!("folio{}", env::consts::EXE_SUFFIX)))
}

fn measure_browser(app: &Path, root: &Path, entries: usize, concurrent: bool) -> Result<Samples> {
    let launch = Instant::now();
    let mut child = Command::new(app)
        .arg(root.join("listing"))
        .env("FOLIO_DESKTOP_BENCH_ENTRIES", entries.to_string())
        // A private settings folder keeps benchmark runs away from the user's
        // real Folio settings, recents and session.
        .env("FOLIO_CONFIG_DIR", root.join("folio-config"))
        .stdout(Stdio::piped())
        .spawn()?;
    let pipe = child.stdout.take().ok_or("Missing benchmark output")?;
    let reader = thread::spawn(move || -> io::Result<_> {
        let mut ready = None;
        let mut report = None;
        for line in io::BufReader::new(pipe).lines() {
            let line = line?;
            if line == "FOLIO_READY" {
                ready = Some(launch.elapsed());
            }
            if let Some(data) = line.strip_prefix("FOLIO_RESULTS ") {
                report = Some(data.to_owned());
            }
        }
        Ok((ready, report))
    });
    let usage = monitor(&mut child, root, concurrent);
    if usage.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let (ready, report) = reader
        .join()
        .map_err(|_| "Could not read the benchmark result")??;
    let mut samples = usage?;
    if !status.success() {
        return Err(format!("Native process failed: {status}").into());
    }
    samples.insert(
        "startup.launch_to_list_ns".into(),
        vec![ready.ok_or("Window was not ready")?.as_nanos() as u64],
    );
    let response: Samples = serde_json::from_str(&report.ok_or("No usable window report")?)?;
    for name in [
        "startup.main_to_list_ns",
        "navigation.first_visit_ns",
        "navigation.revisit_ns",
        "view.filter_ns",
        "view.clear_filter_ns",
        "view.sort_ns",
        "view.scroll_ns",
        "input.selection_ns",
        "preview.open_ns",
        "thumbnails.load_ns",
    ] {
        let required = if matches!(name, "view.scroll_ns" | "input.selection_ns") {
            32
        } else {
            1
        };
        if !response
            .get(name)
            .is_some_and(|values| values.len() == required && !values.contains(&0))
        {
            return Err(format!("Missing or incomplete measurement: {name}").into());
        }
    }
    samples.extend(response);
    Ok(samples)
}

fn monitor(child: &mut Child, root: &Path, concurrent: bool) -> Result<Samples> {
    let mut system = System::new();
    let pid = Pid::from_u32(child.id());
    let start = Instant::now();
    let mut readings = Vec::new();
    let cores = thread::available_parallelism()?.get() as f32;
    while child.try_wait()?.is_none() {
        if start.elapsed() > Duration::from_secs(60) {
            return Err("Timed out waiting for native UI results".into());
        }
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            ProcessRefreshKind::new().with_memory().with_cpu(),
        );
        if let Some(process) = system.process(pid) {
            readings.push((
                start.elapsed(),
                process.memory(),
                (process.cpu_usage() * 10_000. / cores) as u64,
            ));
        }
        if concurrent && start.elapsed() < Duration::from_secs(2) {
            let from = root.join("concurrent-source");
            let to = root.join("concurrent-destination");
            let copy = Operation::Copy {
                from,
                to: to.clone(),
            };
            copy.run(Conflict::Ask, &Progress::default())?
                .ok_or("Concurrent copy skipped")?;
            if !fs::read(&to)?.iter().all(|byte| *byte == 0xa5)
                || fs::metadata(&to)?.len() != 1024 * 1024
            {
                return Err("Concurrent transfer validation failed".into());
            }
            fs::remove_file(to)?;
        }
        thread::sleep(Duration::from_millis(if concurrent { 40 } else { 100 }));
    }
    let peak = readings
        .iter()
        .map(|&(_, memory, _)| memory)
        .max()
        .ok_or("Could not sample native process")?;
    // The app waits ten seconds after the final interaction. Measure seconds
    // five through nine, excluding both settling and process teardown.
    let end = start.elapsed();
    let mut duration = 0.;
    let mut cpu_total = 0.;
    let mut memory_total = 0.;
    for pair in readings.windows(2) {
        let (time, memory, cpu) = pair[1];
        if (1.0..5.0).contains(&(end - time).as_secs_f64()) {
            let interval = (time - pair[0].0).as_secs_f64();
            duration += interval;
            cpu_total += cpu as f64 * interval;
            memory_total += memory as f64 * interval;
        }
    }
    if duration < 3. {
        return Err("Insufficient idle samples".into());
    }
    let settled = (memory_total / duration) as u64;
    let idle_cpu = (cpu_total / duration) as u64;
    Ok(BTreeMap::from([
        ("resources.peak_sampled_bytes".into(), vec![peak]),
        ("resources.idle_bytes".into(), vec![settled]),
        ("resources.idle_cpu_ppm".into(), vec![idle_cpu]),
    ]))
}
