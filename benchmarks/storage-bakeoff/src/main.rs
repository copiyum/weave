mod backend;
mod dataset;
mod report;
mod workload;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use clap::{Parser, Subcommand, ValueEnum};

use backend::{BenchStore, LmdbStore, RedbStore, SqliteStore};
use dataset::{DOCUMENT, Record, USER, VIEWER};
use report::{
    CrashResult, Environment, Observation, PackageSize, Report, ScaleResult, write_report,
};
use workload::{Scenario, cold_first_check, conformance, run_batch, run_checks, run_indexed_list};

#[derive(Parser)]
#[command(about = "Reproducible SQLite/redb/LMDB authorization storage bake-off")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Run {
        #[arg(long, value_enum, default_value_t = Profile::Full)]
        profile: Profile,
        #[arg(long, default_value = "results/storage-bakeoff.html")]
        output: PathBuf,
        #[arg(long, default_value = "../../target/storage-bakeoff-data")]
        data_dir: PathBuf,
        #[arg(long)]
        keep_data: bool,
    },
    Render {
        input: PathBuf,
        output: PathBuf,
    },
    #[command(hide = true)]
    CrashWorker {
        backend: String,
        path: PathBuf,
        records: u64,
        revision: u64,
        ready: PathBuf,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum Profile {
    Smoke,
    Full,
}

impl Profile {
    fn sizes(self) -> &'static [u64] {
        match self {
            Self::Smoke => &[10_000, 100_000],
            Self::Full => &[10_000, 1_000_000, 10_000_000, 25_000_000],
        }
    }

    fn threads(self) -> &'static [usize] {
        match self {
            Self::Smoke => &[1, 8],
            Self::Full => &[1, 8, 32, 64, 128],
        }
    }

    fn duration(self) -> Duration {
        match self {
            Self::Smoke => Duration::from_millis(350),
            Self::Full => Duration::from_millis(1_250),
        }
    }

    fn crash_delays_ms(self) -> &'static [u64] {
        match self {
            Self::Smoke => &[0],
            Self::Full => &[0, 1, 5, 20, 50],
        }
    }
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Commands::Run {
            profile,
            output,
            data_dir,
            keep_data,
        } => run(profile, &output, &data_dir, keep_data),
        Commands::Render { input, output } => {
            let report: Report = serde_json::from_slice(&fs::read(&input)?)?;
            let json = output.with_extension("json");
            write_report(&report, &json, &output)
        }
        Commands::CrashWorker {
            backend,
            path,
            records,
            revision,
            ready,
        } => match backend.as_str() {
            "sqlite" => crash_worker::<SqliteStore>(&path, records, revision, &ready),
            "redb" => crash_worker::<RedbStore>(&path, records, revision, &ready),
            "lmdb" => crash_worker::<LmdbStore>(&path, records, revision, &ready),
            _ => Err(anyhow!("unknown crash worker backend {backend}")),
        },
    }
}

fn run(profile: Profile, output: &Path, data_dir: &Path, keep_data: bool) -> Result<()> {
    let data_dir = absolute(data_dir)?;
    reset_directory(&data_dir)?;
    let maximum = *profile.sizes().last().context("profile has no sizes")?;
    let mut report = Report {
        generated_epoch_seconds: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        profile: format!("{profile:?}").to_lowercase(),
        environment: environment(),
        conformance: Vec::new(),
        scale: Vec::new(),
        measurements: Vec::new(),
        crashes: Vec::new(),
        package_sizes: package_sizes(),
        observations: Vec::new(),
        limitations: vec![
            "Single-machine benchmark on the hardware shown above; it is not a distributed database test.".to_owned(),
            "Cold runs close and reopen each engine but do not forcibly purge the operating-system page cache.".to_owned(),
            "The 64- and 128-thread tests intentionally oversubscribe this machine and represent overload behavior, not physical reader cores.".to_owned(),
            "The binary size probes are linked Rust executables, not final napi-rs package sizes.".to_owned(),
            "Synthetic tuple distributions are deterministic and reproducible; production traces may have different fan-out and cache locality.".to_owned(),
        ],
    };

    println!("[1/5] semantic and exact-revision conformance");
    report
        .conformance
        .push(run_conformance::<SqliteStore>(&data_dir, maximum)?);
    report
        .conformance
        .push(run_conformance::<RedbStore>(&data_dir, maximum)?);
    report
        .conformance
        .push(run_conformance::<LmdbStore>(&data_dir, maximum)?);

    println!("[2/5] SQLite scale and load matrix");
    run_backend::<SqliteStore>(profile, &data_dir, &mut report)?;
    println!("[3/5] redb scale and load matrix");
    run_backend::<RedbStore>(profile, &data_dir, &mut report)?;
    println!("[4/5] LMDB scale and load matrix");
    run_backend::<LmdbStore>(profile, &data_dir, &mut report)?;

    println!("[5/5] kill-during-commit recovery");
    report
        .crashes
        .push(run_crashes::<SqliteStore>(profile, &data_dir, "sqlite")?);
    report
        .crashes
        .push(run_crashes::<RedbStore>(profile, &data_dir, "redb")?);
    report
        .crashes
        .push(run_crashes::<LmdbStore>(profile, &data_dir, "lmdb")?);
    report.observations = observations(&report);

    let output = absolute(output)?;
    let json = output.with_extension("json");
    write_report(&report, &json, &output)?;
    println!("HTML report: {}", output.display());
    println!("Raw JSON: {}", json.display());
    if !keep_data {
        fs::remove_dir_all(&data_dir)?;
        println!("Removed generated database files: {}", data_dir.display());
    }
    Ok(())
}

fn run_conformance<B: BenchStore>(
    data_dir: &Path,
    maximum: u64,
) -> Result<report::ConformanceResult> {
    let directory = data_dir.join("conformance").join(B::NAME.to_lowercase());
    reset_directory(&directory)?;
    let path = backend_path::<B>(&directory);
    let store = B::create(&path, maximum)?;
    store.load_range(0, 10_000, 10_000)?;
    let result = conformance(&store)?;
    store.flush()?;
    Ok(result)
}

fn run_backend<B: BenchStore>(
    profile: Profile,
    data_dir: &Path,
    report: &mut Report,
) -> Result<()> {
    let directory = data_dir.join("runs").join(B::NAME.to_lowercase());
    reset_directory(&directory)?;
    let path = backend_path::<B>(&directory);
    let maximum = *profile.sizes().last().context("profile has no sizes")?;
    let mut store = B::create(&path, maximum)?;
    let mut loaded = 0_u64;
    let mut cumulative_load = Duration::ZERO;

    for &size in profile.sizes() {
        print!("  {}: loading {} tuples... ", B::NAME, size);
        let elapsed = store.load_range(loaded, size, 50_000)?;
        cumulative_load += elapsed;
        loaded = size;
        store.flush()?;
        let disk = store.disk_bytes()?;
        let reopen = store.reopen()?;
        let first = cold_first_check(&store)?;
        println!(
            "{:.1}s, {:.2} GiB",
            cumulative_load.as_secs_f64(),
            disk as f64 / 1024_f64.powi(3)
        );
        report.scale.push(ScaleResult {
            backend: B::NAME.to_owned(),
            tuples: size,
            load_seconds: cumulative_load.as_secs_f64(),
            load_tuples_per_second: size as f64 / cumulative_load.as_secs_f64(),
            disk_bytes: disk,
            bytes_per_tuple: disk as f64 / size as f64,
            reopen_ms: reopen.as_secs_f64() * 1_000.0,
            cold_first_check_us: first.as_secs_f64() * 1_000_000.0,
        });

        let shared = Arc::new(store);
        for &threads in profile.threads() {
            report.measurements.push(run_checks(
                Arc::clone(&shared),
                size,
                Scenario::Mixed,
                threads,
                profile.duration(),
                false,
            )?);
        }

        if size == 10_000 || size == 10_000_000 {
            for scenario in [
                Scenario::Direct,
                Scenario::Nested,
                Scenario::Exclusion,
                Scenario::Deep32,
                Scenario::Deep128,
            ] {
                report.measurements.push(run_checks(
                    Arc::clone(&shared),
                    size,
                    scenario,
                    1,
                    profile.duration(),
                    false,
                )?);
            }
        }

        if size >= 1_000_000 {
            let batch_threads = if profile == Profile::Full { 32 } else { 8 };
            report.measurements.push(run_batch(
                Arc::clone(&shared),
                size,
                batch_threads,
                32,
                profile.duration(),
            )?);
            report.measurements.push(run_indexed_list(
                Arc::clone(&shared),
                size,
                1,
                profile.duration(),
            )?);
        }

        if size == maximum {
            let overload_threads = if profile == Profile::Full { 128 } else { 8 };
            report.measurements.push(run_checks(
                Arc::clone(&shared),
                size,
                Scenario::Mixed,
                overload_threads,
                profile.duration(),
                true,
            )?);
            report.measurements.push(run_indexed_list(
                Arc::clone(&shared),
                size,
                if profile == Profile::Full { 8 } else { 1 },
                profile.duration(),
            )?);
        }
        store = Arc::try_unwrap(shared).map_err(|_| anyhow!("benchmark store still shared"))?;
    }
    Ok(())
}

fn run_crashes<B: BenchStore>(
    profile: Profile,
    data_dir: &Path,
    backend: &str,
) -> Result<CrashResult> {
    let mut atomic_recoveries = 0;
    let mut partial_commits = 0;
    let mut reopen_failures = 0;
    let inserted = if profile == Profile::Full {
        250_000
    } else {
        25_000
    };
    for (trial, delay) in profile.crash_delays_ms().iter().enumerate() {
        let directory = data_dir.join("crash").join(format!("{backend}-{trial}"));
        reset_directory(&directory)?;
        let path = backend_path::<B>(&directory);
        {
            let store = B::create(&path, inserted + 10_000)?;
            store.load_range(0, 10_000, 10_000)?;
            store.flush()?;
        }
        let ready = directory.join("ready");
        let mut child = Command::new(env::current_exe()?)
            .arg("crash-worker")
            .arg(backend)
            .arg(&path)
            .arg(inserted.to_string())
            .arg("2")
            .arg(&ready)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready.exists() && Instant::now() < deadline {
            if child.try_wait()?.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        if !ready.exists() {
            let _ = child.kill();
            let _ = child.wait();
            reopen_failures += 1;
            continue;
        }
        thread::sleep(Duration::from_millis(*delay));
        if child.try_wait()?.is_none() {
            child.kill()?;
        }
        let _ = child.wait();
        match B::create(&path, inserted + 10_000).and_then(|store| store.count_versions()) {
            Ok(count) if count == 10_000 || count == 10_000 + inserted => atomic_recoveries += 1,
            Ok(_) => partial_commits += 1,
            Err(_) => reopen_failures += 1,
        }
    }
    Ok(CrashResult {
        backend: B::NAME.to_owned(),
        trials: profile.crash_delays_ms().len(),
        atomic_recoveries,
        partial_commits,
        reopen_failures,
        detail: format!(
            "Each child attempted one atomic {inserted}-tuple transaction; SIGKILL delays were {:?} ms",
            profile.crash_delays_ms()
        ),
    })
}

fn crash_worker<B: BenchStore>(
    path: &Path,
    records: u64,
    revision: u64,
    ready: &Path,
) -> Result<()> {
    let store = B::create(path, records + 10_000)?;
    let rows = (0..records)
        .map(|index| {
            (
                Record::direct(
                    DOCUMENT,
                    7_000_000_000_000_000_000 + index,
                    VIEWER,
                    USER,
                    index,
                ),
                revision,
            )
        })
        .collect::<Vec<_>>();
    fs::write(ready, b"ready")?;
    store.apply(&[], &rows, revision)?;
    store.flush()?;
    Ok(())
}

fn observations(report: &Report) -> Vec<Observation> {
    ["SQLite", "redb", "LMDB"]
        .into_iter()
        .map(|backend| {
            let peak = report
                .measurements
                .iter()
                .filter(|row| row.backend == backend && row.workload == "mixed" && row.errors == 0)
                .max_by(|a, b| a.operations_per_second.total_cmp(&b.operations_per_second));
            let largest = report
                .scale
                .iter()
                .filter(|row| row.backend == backend)
                .max_by_key(|row| row.tuples);
            let measured = peak
                .map(|row| format!("Peak mixed throughput was {:.0} checks/s with p99 {:.1} µs at {} threads", row.operations_per_second, row.p99_us, row.threads))
                .unwrap_or_else(|| "No error-free peak measurement was available".to_owned());
            let density = largest
                .map(|row| format!("Largest run used {:.1} bytes per logical tuple across three indexes", row.bytes_per_tuple))
                .unwrap_or_else(|| "No size measurement was available".to_owned());
            match backend {
                "SQLite" => Observation {
                    backend: backend.to_owned(),
                    pros: vec![measured, "Inspectable SQL file; WAL and FULL durability were straightforward to configure".to_owned()],
                    cons: vec![density, "Connection pooling and prepared-statement behavior add adapter complexity; writes remain serialized".to_owned()],
                },
                "redb" => Observation {
                    backend: backend.to_owned(),
                    pros: vec![measured, "Pure Rust integration required no external C/C++ toolchain and exposed ordered zero-copy ranges".to_owned()],
                    cons: vec![density, "One writer and a younger file-format/upgrade ecosystem than SQLite or LMDB".to_owned()],
                },
                _ => Observation {
                    backend: backend.to_owned(),
                    pros: vec![measured, "Prefix iteration and memory mapping fit the authorization index shape directly".to_owned()],
                    cons: vec![density, "Requires an unsafe environment-open boundary, explicit map sizing, and a native LMDB dependency".to_owned()],
                },
            }
        })
        .collect()
}

fn environment() -> Environment {
    Environment {
        os: env::consts::OS.to_owned(),
        architecture: env::consts::ARCH.to_owned(),
        logical_cpus: thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1),
        rustc: command_version("rustc"),
        cargo: command_version("cargo"),
        total_memory_bytes: mac_memory(),
    }
}

fn command_version(command: &str) -> String {
    Command::new(command)
        .arg("--version")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn mac_memory() -> Option<u64> {
    if env::consts::OS != "macos" {
        return None;
    }
    Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|value| value.trim().parse().ok())
}

fn package_sizes() -> Vec<PackageSize> {
    let directory = env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));
    [
        ("SQLite", "size_sqlite"),
        ("redb", "size_redb"),
        ("LMDB", "size_lmdb"),
    ]
    .into_iter()
    .filter_map(|(backend, binary)| {
        let path = directory.as_ref()?.join(binary);
        Some(PackageSize {
            backend: backend.to_owned(),
            linked_probe_bytes: fs::metadata(path).ok()?.len(),
        })
    })
    .collect()
}

fn backend_path<B: BenchStore>(directory: &Path) -> PathBuf {
    match B::NAME {
        "SQLite" => directory.join("store.sqlite"),
        "redb" => directory.join("store.redb"),
        _ => directory.join("lmdb"),
    }
}

fn reset_directory(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_dir_all(path)
            .with_context(|| format!("remove generated benchmark directory {}", path.display()))?;
    }
    fs::create_dir_all(path)?;
    Ok(())
}

fn absolute(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(env::current_dir()?.join(path))
    }
}
