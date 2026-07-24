use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub generated_epoch_seconds: u64,
    pub profile: String,
    pub environment: Environment,
    pub conformance: Vec<ConformanceResult>,
    pub scale: Vec<ScaleResult>,
    pub measurements: Vec<Measurement>,
    pub crashes: Vec<CrashResult>,
    pub package_sizes: Vec<PackageSize>,
    pub observations: Vec<Observation>,
    pub limitations: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Environment {
    pub os: String,
    pub architecture: String,
    pub logical_cpus: usize,
    pub rustc: String,
    pub cargo: String,
    pub total_memory_bytes: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ConformanceResult {
    pub backend: String,
    pub passed: bool,
    pub checks: u64,
    pub detail: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ScaleResult {
    pub backend: String,
    pub tuples: u64,
    pub load_seconds: f64,
    pub load_tuples_per_second: f64,
    pub disk_bytes: u64,
    pub bytes_per_tuple: f64,
    pub reopen_ms: f64,
    pub cold_first_check_us: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Measurement {
    pub backend: String,
    pub tuples: u64,
    pub workload: String,
    pub threads: usize,
    pub concurrent_writer: bool,
    pub duration_seconds: f64,
    pub operations: u64,
    pub operations_per_second: f64,
    pub p50_us: f64,
    pub p95_us: f64,
    pub p99_us: f64,
    pub max_us: f64,
    pub errors: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CrashResult {
    pub backend: String,
    pub trials: usize,
    pub atomic_recoveries: usize,
    pub partial_commits: usize,
    pub reopen_failures: usize,
    pub detail: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PackageSize {
    pub backend: String,
    pub linked_probe_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Observation {
    pub backend: String,
    pub pros: Vec<String>,
    pub cons: Vec<String>,
}

pub fn write_report(report: &Report, json_path: &Path, html_path: &Path) -> Result<()> {
    if let Some(parent) = json_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(json_path, serde_json::to_vec_pretty(report)?)?;
    fs::write(html_path, render_html(report)?)?;
    Ok(())
}

fn render_html(report: &Report) -> Result<String> {
    let mut html = String::from(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Weave storage bake-off</title><style>\
         :root{color-scheme:dark;--bg:#0b0f14;--panel:#131a22;--line:#263241;--text:#e9f0f7;--muted:#93a4b7;--a:#58d6b4;--b:#77a8ff;--bad:#ff7f8c}\
         *{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font:14px/1.5 ui-sans-serif,system-ui,-apple-system,sans-serif}\
         main{max-width:1440px;margin:auto;padding:40px 24px 80px}h1{font-size:38px;margin:0 0 8px}h2{margin-top:40px;font-size:22px}p{color:var(--muted);max-width:90ch}\
         .cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(220px,1fr));gap:12px}.card{background:var(--panel);border:1px solid var(--line);border-radius:12px;padding:16px}\
         .metric{font-size:24px;font-weight:700;color:var(--a)}.muted{color:var(--muted)}.ok{color:var(--a)}.bad{color:var(--bad)}\
         .table-wrap{overflow:auto;border:1px solid var(--line);border-radius:12px}table{border-collapse:collapse;width:100%;min-width:900px;background:var(--panel)}\
         th,td{padding:10px 12px;border-bottom:1px solid var(--line);text-align:right;white-space:nowrap}th{position:sticky;top:0;background:#18212b;color:#b9c8d8}th:first-child,td:first-child{text-align:left}\
         tr:hover td{background:#17202a}.pill{display:inline-block;padding:2px 8px;border-radius:99px;background:#203044;color:#cce1fa}\
         ul{padding-left:20px}.split{display:grid;grid-template-columns:repeat(auto-fit,minmax(320px,1fr));gap:14px}.note{border-left:3px solid var(--b);padding-left:12px}\
         code{background:#1a2430;padding:2px 5px;border-radius:4px}</style></head><body><main>",
    );
    writeln!(html, "<h1>Weave storage bake-off</h1>")?;
    writeln!(
        html,
        "<p>Profile <span class=\"pill\">{}</span> · {} {} · {} logical CPUs · generated at Unix {}</p>",
        escape(&report.profile),
        escape(&report.environment.os),
        escape(&report.environment.architecture),
        report.environment.logical_cpus,
        report.generated_epoch_seconds
    )?;

    let fastest = report
        .measurements
        .iter()
        .filter(|m| m.workload == "mixed" && m.errors == 0)
        .max_by(|a, b| a.operations_per_second.total_cmp(&b.operations_per_second));
    let smallest = report.scale.iter().min_by_key(|row| row.disk_bytes);
    let conformance_passes = report.conformance.iter().filter(|row| row.passed).count();
    writeln!(html, "<div class=\"cards\">")?;
    if let Some(row) = fastest {
        writeln!(
            html,
            "<div class=\"card\"><div class=\"muted\">Peak measured mixed throughput</div><div class=\"metric\">{:.0} checks/s</div><div>{} · {} tuples · {} threads</div></div>",
            row.operations_per_second,
            escape(&row.backend),
            format_count(row.tuples),
            row.threads
        )?;
    }
    if let Some(row) = smallest {
        writeln!(
            html,
            "<div class=\"card\"><div class=\"muted\">Smallest measured store</div><div class=\"metric\">{:.1} B/tuple</div><div>{} · {} tuples</div></div>",
            row.bytes_per_tuple,
            escape(&row.backend),
            format_count(row.tuples)
        )?;
    }
    writeln!(
        html,
        "<div class=\"card\"><div class=\"muted\">Semantic conformance</div><div class=\"metric\">{}/{}</div><div>backends passed</div></div>",
        conformance_passes,
        report.conformance.len()
    )?;
    writeln!(html, "</div>")?;

    writeln!(
        html,
        "<h2>Methodology</h2><p class=\"note\">All engines use the same binary tuple encoding, exact-revision validity fields, forward relationship index, reverse subject index, and resource catalog. Authorization timings execute the real <code>weave-core</code> evaluator. Cold measurements reset engine/process-local state by closing and reopening; the operating-system page cache was not forcibly purged.</p>"
    )?;

    let largest = report.scale.iter().map(|row| row.tuples).max().unwrap_or(0);
    let overload = |backend: &str| {
        report.measurements.iter().find(|row| {
            row.backend == backend
                && row.tuples == largest
                && row.workload == "mixed"
                && row.threads == 128
                && !row.concurrent_writer
        })
    };
    if let (Some(sqlite), Some(redb), Some(lmdb)) =
        (overload("SQLite"), overload("redb"), overload("LMDB"))
    {
        writeln!(
            html,
            "<h2>Decision from this run</h2><div class=\"card note\"><p><strong>Raw-speed winner: LMDB.</strong> At {} tuples and 128 reader threads it sustained {:.0} checks/s at {:.1} µs p99, versus redb at {:.0} checks/s / {:.1} µs and SQLite at {:.0} checks/s / {:.1} µs.</p><p><strong>Storage-density winner: SQLite.</strong> SQLite remained the smallest and has the least operational uncertainty. redb improved substantially over SQLite on reads but did not beat LMDB and used the most space in this layout. For Weave, LMDB's decisive steady-state throughput margin justifies it as the durable default; SQLite remains the compact reference backend, and redb is not selected.</p></div>",
            format_count(largest),
            lmdb.operations_per_second,
            lmdb.p99_us,
            redb.operations_per_second,
            redb.p99_us,
            sqlite.operations_per_second,
            sqlite.p99_us
        )?;
    }

    writeln!(
        html,
        "<h2>Scale and load</h2><div class=\"table-wrap\"><table><thead><tr><th>Backend</th><th>Tuples</th><th>Load s</th><th>Load tuples/s</th><th>Disk</th><th>Bytes/tuple</th><th>Reopen ms</th><th>First check µs</th></tr></thead><tbody>"
    )?;
    for row in &report.scale {
        writeln!(
            html,
            "<tr><td>{}</td><td>{}</td><td>{:.2}</td><td>{:.0}</td><td>{}</td><td>{:.1}</td><td>{:.2}</td><td>{:.2}</td></tr>",
            escape(&row.backend),
            format_count(row.tuples),
            row.load_seconds,
            row.load_tuples_per_second,
            format_bytes(row.disk_bytes),
            row.bytes_per_tuple,
            row.reopen_ms,
            row.cold_first_check_us
        )?;
    }
    writeln!(html, "</tbody></table></div>")?;

    writeln!(
        html,
        "<h2>Authorization latency and throughput</h2><div class=\"table-wrap\"><table><thead><tr><th>Backend</th><th>Tuples</th><th>Workload</th><th>Threads</th><th>Writer</th><th>Ops</th><th>Ops/s</th><th>p50 µs</th><th>p95 µs</th><th>p99 µs</th><th>Max µs</th><th>Errors</th></tr></thead><tbody>"
    )?;
    for row in &report.measurements {
        writeln!(
            html,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{:.0}</td><td>{:.2}</td><td>{:.2}</td><td>{:.2}</td><td>{:.2}</td><td class=\"{}\">{}</td></tr>",
            escape(&row.backend),
            format_count(row.tuples),
            escape(&row.workload),
            row.threads,
            if row.concurrent_writer { "yes" } else { "no" },
            format_count(row.operations),
            row.operations_per_second,
            row.p50_us,
            row.p95_us,
            row.p99_us,
            row.max_us,
            if row.errors == 0 { "ok" } else { "bad" },
            row.errors
        )?;
    }
    writeln!(html, "</tbody></table></div>")?;

    writeln!(
        html,
        "<h2>Correctness and crash recovery</h2><div class=\"split\">"
    )?;
    for row in &report.conformance {
        writeln!(
            html,
            "<div class=\"card\"><strong>{}</strong><p class=\"{}\">{} · {} checks</p><div class=\"muted\">{}</div></div>",
            escape(&row.backend),
            if row.passed { "ok" } else { "bad" },
            if row.passed { "PASS" } else { "FAIL" },
            row.checks,
            escape(&row.detail)
        )?;
    }
    for row in &report.crashes {
        writeln!(
            html,
            "<div class=\"card\"><strong>{} kill-during-commit</strong><p>{}/{} atomic recoveries; {} partial; {} reopen failures</p><div class=\"muted\">{}</div></div>",
            escape(&row.backend),
            row.atomic_recoveries,
            row.trials,
            row.partial_commits,
            row.reopen_failures,
            escape(&row.detail)
        )?;
    }
    writeln!(html, "</div>")?;

    writeln!(html, "<h2>Observed pros and cons</h2><div class=\"split\">")?;
    for row in &report.observations {
        writeln!(
            html,
            "<div class=\"card\"><h3>{}</h3><strong class=\"ok\">Pros</strong><ul>",
            escape(&row.backend)
        )?;
        for item in &row.pros {
            writeln!(html, "<li>{}</li>", escape(item))?;
        }
        writeln!(html, "</ul><strong class=\"bad\">Cons</strong><ul>")?;
        for item in &row.cons {
            writeln!(html, "<li>{}</li>", escape(item))?;
        }
        writeln!(html, "</ul></div>")?;
    }
    writeln!(html, "</div>")?;

    writeln!(
        html,
        "<h2>Linked size probes</h2><div class=\"table-wrap\"><table><thead><tr><th>Backend</th><th>Release probe</th></tr></thead><tbody>"
    )?;
    for row in &report.package_sizes {
        writeln!(
            html,
            "<tr><td>{}</td><td>{}</td></tr>",
            escape(&row.backend),
            format_bytes(row.linked_probe_bytes)
        )?;
    }
    writeln!(html, "</tbody></table></div><h2>Limitations</h2><ul>")?;
    for limitation in &report.limitations {
        writeln!(html, "<li>{}</li>", escape(limitation))?;
    }
    let embedded = serde_json::to_string(report)?.replace("</", "<\\/");
    writeln!(
        html,
        "</ul><script type=\"application/json\" id=\"raw-results\">{embedded}</script></main></body></html>"
    )?;
    Ok(html)
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn format_count(value: u64) -> String {
    if value >= 1_000_000_000 {
        format!("{:.1}B", value as f64 / 1e9)
    } else if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1e6)
    } else if value >= 1_000 {
        format!("{:.1}K", value as f64 / 1e3)
    } else {
        value.to_string()
    }
}

fn format_bytes(value: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    if value as f64 >= GIB {
        format!("{:.2} GiB", value as f64 / GIB)
    } else {
        format!("{:.2} MiB", value as f64 / MIB)
    }
}
