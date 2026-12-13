#![forbid(unsafe_code)]

mod measure;
mod report;

use std::{env, fs, path::PathBuf, process::ExitCode};

use report::Run;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "\
cargo perf run --suite smoke|full [--output FILE]
cargo perf run --scenario navigation.large [--entries N] [--output FILE]
cargo perf compare --baseline FILE --candidate FILE

Smoke uses 10,000 entries. Full uses 100,000. The focused run accepts
100 to 1,000,000 entries. Each run creates and removes its own fixture
under target/perf. Timings cover the Rust core on a warmed filesystem.";

fn main() -> ExitCode {
    match execute() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("folio-perf: {error}");
            ExitCode::FAILURE
        }
    }
}

fn execute() -> Result<()> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        println!("{USAGE}");
        return Ok(());
    };
    if command == "--help" || command == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let mut options = std::collections::BTreeMap::new();
    while let Some(key) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("Missing value for {key}"))?;
        if options.insert(key.clone(), value).is_some() {
            return Err(format!("Duplicate option {key}").into());
        }
    }

    match command.as_str() {
        "run" => {
            let suite = options.remove("--suite");
            let scenario = options.remove("--scenario");
            let entries = match (suite.as_deref(), scenario.as_deref()) {
                (Some("smoke"), None) => 10_000,
                (Some("full"), None) => 100_000,
                (None, Some("navigation.large")) => options
                    .remove("--entries")
                    .map(|s| s.parse::<usize>())
                    .transpose()?
                    .unwrap_or(100_000),
                _ => return Err(USAGE.into()),
            };
            let output = options.remove("--output").map(PathBuf::from);
            if !options.is_empty() || !(100..=1_000_000).contains(&entries) {
                return Err(USAGE.into());
            }
            if cfg!(debug_assertions) {
                return Err("Use cargo perf to run the optimized binary.".into());
            }
            let root = PathBuf::from("target/perf");
            fs::create_dir_all(&root)?;
            let output =
                output.unwrap_or_else(|| root.join(format!("run-{}.json", std::process::id())));
            if output.exists() {
                return Err(format!(
                    "{} already exists. Choose a new output file.",
                    output.display()
                )
                .into());
            }
            let run = measure::run(&root, entries)?;
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut file = fs::File::create_new(&output)?;
            serde_json::to_writer_pretty(&mut file, &run)?;
            file.sync_all()?;
            run.print();
            println!("Saved {}", output.display());
            Ok(())
        }
        "compare" => {
            let baseline = options.remove("--baseline").ok_or(USAGE)?;
            let candidate = options.remove("--candidate").ok_or(USAGE)?;
            if !options.is_empty() {
                return Err(USAGE.into());
            }
            let baseline: Run = serde_json::from_slice(&fs::read(baseline)?)?;
            let candidate: Run = serde_json::from_slice(&fs::read(candidate)?)?;
            baseline.compare(&candidate)
        }
        _ => Err(USAGE.into()),
    }
}
