use std::{
    collections::BTreeMap,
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) samples: BTreeMap<String, Vec<u64>>,
    #[serde(default)]
    host: BTreeMap<String, String>,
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
        let mut host = BTreeMap::new();
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        system.refresh_cpu_list(sysinfo::CpuRefreshKind::new());
        host.insert(
            "cpu".into(),
            system
                .cpus()
                .first()
                .map(|cpu| cpu.brand().to_owned())
                .unwrap_or_default(),
        );
        host.insert("logical_processors".into(), system.cpus().len().to_string());
        host.insert("ram_bytes".into(), system.total_memory().to_string());
        host.insert(
            "os_version".into(),
            sysinfo::System::long_os_version().unwrap_or_default(),
        );
        Ok(Self {
            workload,
            samples: BTreeMap::new(),
            host,
            commit: command("git", &["rev-parse", "HEAD"]),
            dirty: command("git", &["status", "--porcelain"]).map(|output| !output.is_empty()),
            first_batch_ns: Vec::new(),
            complete_ns: Vec::new(),
            filter_ns: Vec::new(),
        })
    }

    pub(super) fn set_scenario(&mut self, scenario: &str) {
        self.workload.scenario = scenario.into();
        self.workload.cache = "Fixture just created. OS cache state unknown".into();
    }

    pub(super) fn record(&mut self, first: Duration, complete: Duration, filter: Duration) {
        self.first_batch_ns.push(first.as_nanos() as u64);
        self.complete_ns.push(complete.as_nanos() as u64);
        self.filter_ns.push(filter.as_nanos() as u64);
    }

    fn metrics(&self) -> Vec<(&str, &[u64])> {
        if self.workload.scenario != "navigation.large" {
            return self
                .samples
                .iter()
                .map(|(key, samples)| (key.as_str(), samples.as_slice()))
                .collect();
        }
        vec![
            ("First batch", &self.first_batch_ns),
            ("Full listing", &self.complete_ns),
            ("Filter", &self.filter_ns),
        ]
    }

    pub(super) fn print(&self) {
        println!(
            "{} · {} entries · {} warmups",
            self.workload.scenario, self.workload.entries, self.workload.warmups
        );
        for (name, samples) in self.metrics() {
            let mut ordered = samples.to_vec();
            ordered.sort_unstable();
            let p95 = (ordered.len() * 95).div_ceil(100) - 1;
            let (scale, unit) = display_unit(name);
            let median = ordered[ordered.len() / 2] as f64 / scale;
            if ordered.len() < 20 {
                println!(
                    "{name:30} {median:.3} {unit} (n={}, small sample)",
                    ordered.len()
                );
            } else {
                println!(
                    "{name:30} median {median:.3} {unit}   p95 {:.3} {unit} (n={})",
                    ordered[p95] as f64 / scale,
                    ordered.len()
                );
            }
        }
    }

    pub(super) fn compare(&self, candidate: &Self) -> Result<()> {
        if self.workload != candidate.workload
            || self.workload.schema != 1
            || !self.samples.keys().eq(candidate.samples.keys())
            || self.metrics().is_empty()
            || (!self.host.is_empty() && !candidate.host.is_empty() && self.host != candidate.host)
        {
            return Err("Incompatible machines, fixture locations or workloads".into());
        }
        let mut regression = false;
        for ((name, before), (_, after)) in self.metrics().into_iter().zip(candidate.metrics()) {
            if before.is_empty()
                || (self.workload.scenario == "navigation.large"
                    && before.len() != self.complete_ns.len())
                || before.len() != after.len()
                || (!name.ends_with("_ppm") && (before.contains(&0) || after.contains(&0)))
            {
                return Err("Incompatible or insufficient samples".into());
            }
            let (baseline, baseline_noise) = median_and_deviation(before);
            let (current, current_noise) = median_and_deviation(after);
            let delta = current - baseline;
            let (scale, unit) = display_unit(name);
            if before.len() < 20 || baseline == 0.0 {
                println!(
                    "{name:25} {:.3} → {:.3} {unit} (insufficient evidence for a gate)",
                    baseline / scale,
                    current / scale
                );
                continue;
            }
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
                "{name:14} {:.3} → {:.3} {unit} ({:+.1}%) {status}",
                baseline / scale,
                current / scale,
                100.0 * delta / baseline
            );
        }
        if regression {
            return Err("Regression detected. Repeat the run under the same conditions.".into());
        }
        Ok(())
    }
}

fn display_unit(name: &str) -> (f64, &'static str) {
    if name.ends_with("_bytes") {
        (1e6, "MB")
    } else if name.ends_with("_ppm") {
        (10_000.0, "%")
    } else {
        (1e6, "ms")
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
