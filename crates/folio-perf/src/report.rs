use std::{
    env,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    process::Command,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::Result;

#[derive(Deserialize, Serialize, PartialEq)]
struct Workload {
    schema: u32,
    fixture_version: u32,
    scenario: String,
    profile: String,
    cache: String,
    entries: usize,
    warmups: usize,
    os: String,
    arch: String,
    machine: u64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Run {
    workload: Workload,
    commit: Option<String>,
    dirty: Option<bool>,
    first_batch_ns: Vec<u64>,
    complete_ns: Vec<u64>,
    filter_ns: Vec<u64>,
}

fn command(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

impl Run {
    pub(super) fn new(root: &Path, entries: usize, warmups: usize) -> Result<Self> {
        // Distinguish machines and fixture locations without recording the
        // contributor's hostname or absolute workspace path in the report.
        let mut machine = DefaultHasher::new();
        command("hostname", &[])
            .ok_or("Cannot identify benchmark host")?
            .hash(&mut machine);
        env::var_os("PROCESSOR_IDENTIFIER").hash(&mut machine);
        root.canonicalize()?.hash(&mut machine);
        let workload = Workload {
            schema: 1,
            fixture_version: 1,
            scenario: "navigation.large".into(),
            profile: "release".into(),
            cache: "warmed by repeated scans".into(),
            entries,
            warmups,
            os: env::consts::OS.into(),
            arch: env::consts::ARCH.into(),
            machine: machine.finish(),
        };
        Ok(Self {
            workload,
            commit: command("git", &["rev-parse", "HEAD"]),
            dirty: command("git", &["status", "--porcelain"]).map(|output| !output.is_empty()),
            first_batch_ns: Vec::new(),
            complete_ns: Vec::new(),
            filter_ns: Vec::new(),
        })
    }

    pub(super) fn record(&mut self, first: Duration, complete: Duration, filter: Duration) {
        self.first_batch_ns.push(first.as_nanos() as u64);
        self.complete_ns.push(complete.as_nanos() as u64);
        self.filter_ns.push(filter.as_nanos() as u64);
    }

    fn metrics(&self) -> [(&'static str, &[u64]); 3] {
        [
            ("First batch", &self.first_batch_ns),
            ("Full listing", &self.complete_ns),
            ("Filter", &self.filter_ns),
        ]
    }

    pub(super) fn print(&self) {
        println!(
            "Core · {} entries · {} warm samples",
            self.workload.entries,
            self.complete_ns.len()
        );
        for (name, samples) in self.metrics() {
            let mut ordered = samples.to_vec();
            ordered.sort_unstable();
            let p95 = (ordered.len() * 95).div_ceil(100) - 1;
            println!(
                "{name:14} median {:.3} ms   p95 {:.3} ms",
                ordered[ordered.len() / 2] as f64 / 1e6,
                ordered[p95] as f64 / 1e6
            );
        }
    }

    pub(super) fn compare(&self, candidate: &Self) -> Result<()> {
        if self.workload != candidate.workload || self.workload.schema != 1 {
            return Err("Incompatible machines, fixture locations or workloads".into());
        }
        let mut regression = false;
        for ((name, before), (_, after)) in self.metrics().into_iter().zip(candidate.metrics()) {
            if before.len() < 20
                || before.len() != self.complete_ns.len()
                || before.len() != after.len()
                || before.contains(&0)
                || after.contains(&0)
            {
                return Err("Incompatible or insufficient samples".into());
            }
            let (baseline, baseline_noise) = median_and_deviation(before);
            let (current, current_noise) = median_and_deviation(after);
            let delta = current - baseline;
            let threshold = (0.05 * baseline)
                .max(3.0 * baseline_noise.max(current_noise))
                .max(1_000.0);
            let status = if delta > threshold {
                regression = true;
                "regression"
            } else if delta < -threshold {
                "improvement"
            } else {
                "within tolerance"
            };
            println!(
                "{name:14} {:.3} → {:.3} ms ({:+.1}%) {status}",
                baseline / 1e6,
                current / 1e6,
                100.0 * delta / baseline
            );
        }
        if regression {
            return Err("Regression detected. Repeat the run under the same conditions.".into());
        }
        Ok(())
    }
}

fn median_and_deviation(samples: &[u64]) -> (f64, f64) {
    let mut values = samples.to_vec();
    let middle = values.len() / 2;
    let median = *values.select_nth_unstable(middle).1;
    for value in &mut values {
        *value = value.abs_diff(median);
    }
    (median as f64, *values.select_nth_unstable(middle).1 as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_run() -> Run {
        let mut run = Run::new(Path::new("."), 10_000, 3).unwrap();
        for _ in 0..31 {
            run.record(
                Duration::from_micros(100),
                Duration::from_millis(5),
                Duration::from_millis(1),
            );
        }
        run
    }

    #[test]
    fn comparison_checks_each_metric_and_rejects_mismatched_fixtures() {
        let baseline = sample_run();
        let report = serde_json::to_vec(&baseline).unwrap();
        let mut candidate: Run = serde_json::from_slice(&report).unwrap();
        candidate.complete_ns.fill(4_000_000);
        assert!(baseline.compare(&candidate).is_ok());
        candidate.filter_ns.fill(1_200_000);
        assert!(baseline.compare(&candidate).is_err());
        candidate.filter_ns.fill(1_000_000);
        candidate.workload.entries = 100_000;
        assert!(baseline.compare(&candidate).is_err());
    }

    #[test]
    fn a_partial_run_cannot_pass_as_a_speedup() {
        let baseline = sample_run();
        let mut partial = sample_run();
        partial.first_batch_ns.clear();
        assert!(baseline.compare(&partial).is_err());
    }

    #[test]
    fn ignores_isolated_outliers() {
        assert_eq!(
            median_and_deviation(&[100, 102, 98, 99, 9500]),
            (100.0, 2.0)
        );
    }
}
