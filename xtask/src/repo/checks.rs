//! The repository checks that CI runs through `cargo xtask`.

use std::path::Path;
use std::process::{Command, Stdio};

use smop::prelude::*;
use smop::re::Regex;
use smop::serde_json::Value;

/// The crates of this workspace. Each must reach the coverage minimum on
/// its own.
const CRATES: &[&str] = &[
    "autumn-jira",
    "autumn-jira-fake",
    "autumn-plugin-jira",
    "autumn-jira-harvest",
    "autumn-jira-camel",
];

/// The line coverage minimum, in percent.
const MINIMUM: f64 = 85.0;

/// The llvm-cov JSON report that `cargo xtask coverage` writes.
pub const COVERAGE_JSON: &str = "cov.json";

/// The ecosystem example workspace.
pub const ECOSYSTEM: &str = "examples/ecosystem/Cargo.toml";

/// The error of an old ecosystem lock. It gives the fix command. Keep it
/// on one line: `examples_wired` reads the command.
#[rustfmt::skip]
const LOCK_FIX: &str = "examples/ecosystem/Cargo.lock is out of date. Run: cargo update --manifest-path examples/ecosystem/Cargo.toml -p autumn-jira -p autumn-plugin-jira -p autumn-jira-harvest -p autumn-jira-camel -p autumn-jira-fake";

/// Crates that must have one version in a lock. Two versions give types
/// that do not match.
const SHARED: &[&str] = &[
    "autumn-web",
    "san-mateo",
    "autumn-harvest",
    "camel-api",
    "camel-core",
    "camel-component-api",
];

/// Crates that belong to the ecosystem lock only. The root lock has no C
/// builds and no harvest-camel.
const ECOSYSTEM_ONLY: &[&str] = &[
    "harvest-camel",
    "autumn-harvest-plugin",
    "pq-src",
    "libsqlite3-sys",
];

/// Covered and total lines of `crates/<name>/src/` for each crate.
fn coverage_totals(report: &Value) -> Result<Vec<(&'static str, u64, u64)>> {
    let pattern = Regex::new("/crates/([^/]+)/src/")?;
    let mut totals: Vec<(&str, u64, u64)> = CRATES.iter().map(|name| (*name, 0, 0)).collect();
    let data = report["data"]
        .as_array()
        .context("the report has no data")?;
    for entry in data
        .iter()
        .flat_map(|d| d["files"].as_array().into_iter().flatten())
    {
        let file = entry["filename"].as_str().unwrap_or_default();
        let Some(name) = pattern.captures(file).and_then(|c| c.get(1)) else {
            continue;
        };
        let Some(total) = totals.iter_mut().find(|t| t.0 == name.as_str()) else {
            continue;
        };
        let lines = &entry["summary"]["lines"];
        total.1 += lines["covered"].as_u64().unwrap_or_default();
        total.2 += lines["count"].as_u64().unwrap_or_default();
    }
    Ok(totals)
}

/// Fails when a crate has less than the minimum line coverage. It reads the
/// report of `cargo xtask coverage`, and ignores tests and examples.
pub fn coverage_gate(root: &Path) -> Result<()> {
    let report: Value = fs::read_json(root.join(COVERAGE_JSON))?;
    let mut failed = Vec::new();
    for (name, covered, count) in coverage_totals(&report)? {
        if count == 0 {
            println!("FAIL {name}: no lines found in the report");
            failed.push(name);
            continue;
        }
        #[allow(clippy::cast_precision_loss, reason = "line counts are far below 2^52")]
        let percent = 100.0 * covered as f64 / count as f64;
        let state = if percent >= MINIMUM { "ok  " } else { "FAIL" };
        if percent < MINIMUM {
            failed.push(name);
        }
        println!("{state} {name}: {percent:.2}% ({covered}/{count} lines)");
    }
    ensure!(
        failed.is_empty(),
        "coverage under {MINIMUM}%: {}",
        failed.join(", ")
    );
    Ok(())
}

/// The lines of `cargo tree -d` that show a second version of a shared
/// crate.
fn duplicates(tree: &str) -> Vec<&str> {
    tree.lines()
        .filter(|line| {
            SHARED
                .iter()
                .any(|name| line.starts_with(&format!("{name} v")))
        })
        .collect()
}

/// Fails when the lock of `manifest` holds two versions of a shared crate.
fn one_version_of(root: &Path, manifest: &str) -> Result<()> {
    let tree = sh::cargo()
        .args([
            "tree",
            "--locked",
            "-e",
            "normal",
            "-d",
            "--manifest-path",
            manifest,
        ])
        .dir(root)
        .echo()
        .output()?;
    let found = duplicates(&tree);
    ensure!(
        found.is_empty(),
        "{manifest}: two versions of a shared crate:\n{}",
        found.join("\n")
    );
    Ok(())
}

/// One version of each shared crate in the root lock.
pub fn one_version(root: &Path) -> Result<()> {
    one_version_of(root, "Cargo.toml")
}

/// One version of each shared crate in the ecosystem lock.
pub fn one_version_ecosystem(root: &Path) -> Result<()> {
    one_version_of(root, ECOSYSTEM)
}

/// The packages of a `Cargo.lock` that belong to the ecosystem lock only.
fn ecosystem_only_in(lock: &str) -> Vec<&str> {
    lock.lines()
        .filter_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"'))
        .filter(|name| ECOSYSTEM_ONLY.contains(name))
        .collect()
}

/// Fails when the root lock holds a crate of the ecosystem lock only.
pub fn root_lock(root: &Path) -> Result<()> {
    let lock = fs::read_string(root.join("Cargo.lock"))?;
    let found = ecosystem_only_in(&lock);
    ensure!(
        found.is_empty(),
        "Cargo.lock holds a crate that belongs to examples/ecosystem only: {}",
        found.join(", ")
    );
    Ok(())
}

/// Fails when the ecosystem lock is out of date. The error gives the fix.
pub fn ecosystem_lock(root: &Path) -> Result<()> {
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args([
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--manifest-path",
            ECOSYSTEM,
        ])
        .current_dir(root)
        .stdout(Stdio::null())
        .output()?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    eprintln!("{err}");
    if err.contains("needs to be updated") {
        bail!("{LOCK_FIX}");
    }
    bail!("cargo metadata --locked failed for {ECOSYSTEM}")
}

/// Runs the built `harvest_workflow` example two times at the same time.
/// Both runs must pass. Run `cargo xtask example-harvest` first.
pub fn harvest_twice(root: &Path) -> Result<()> {
    let bin = root.join("target/debug/examples/harvest_workflow");
    let work = fs::temp_dir()?;
    let mut runs = Vec::new();
    for name in ["a", "b"] {
        let log = std::fs::File::create(work.path().join(format!("{name}.log")))?;
        let child = Command::new(&bin)
            .current_dir(root)
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .with_context(|| format!("starting {}", bin.display()))?;
        runs.push((name, child));
    }
    let mut failed = Vec::new();
    for (name, mut child) in runs {
        let status = child.wait()?;
        println!("--- run {name} ({status}) ---");
        print!(
            "{}",
            fs::read_string(work.path().join(format!("{name}.log")))?
        );
        if !status.success() {
            failed.push(name);
        }
    }
    ensure!(
        failed.is_empty(),
        "harvest_workflow runs failed: {}",
        failed.join(", ")
    );
    Ok(())
}

/// Runs the ecosystem example. With no `DATABASE_URL`, it starts Postgres
/// 16 with Docker Compose (`examples/ecosystem/compose.yaml`). The
/// container keeps running, so the next run is fast. Stop it with
/// `docker compose -f examples/ecosystem/compose.yaml down`.
pub fn run_ecosystem(root: &Path) -> Result<()> {
    let mut run = sh::cargo()
        .args(["run", "--locked", "--manifest-path", ECOSYSTEM])
        .dir(root)
        .echo();
    if std::env::var_os("DATABASE_URL").is_none() {
        eprintln!("DATABASE_URL is not set: starting Postgres with Docker Compose");
        sh::cmd("docker")
            .args([
                "compose",
                "-f",
                "examples/ecosystem/compose.yaml",
                "up",
                "-d",
                "--wait",
            ])
            .dir(root)
            .echo()
            .run()
            .context("set DATABASE_URL to a Postgres URL, or install Docker")?;
        run = run.env(
            "DATABASE_URL",
            "postgres://jira:jira@127.0.0.1:5432/jira_test",
        );
    }
    run.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use smop::serde_json::json;

    #[test]
    fn coverage_counts_src_lines_per_crate() {
        let report = json!({"data": [{"files": [
            {"filename": "/r/crates/autumn-jira/src/a.rs", "summary": {"lines": {"covered": 9, "count": 10}}},
            {"filename": "/r/crates/autumn-jira/src/b.rs", "summary": {"lines": {"covered": 1, "count": 10}}},
            {"filename": "/r/crates/autumn-jira/tests/t.rs", "summary": {"lines": {"covered": 0, "count": 50}}},
            {"filename": "/r/crates/other/src/x.rs", "summary": {"lines": {"covered": 0, "count": 5}}},
        ]}]});
        let totals = coverage_totals(&report).expect("a valid report");
        assert_eq!(totals[0], ("autumn-jira", 10, 20));
        assert_eq!(totals[1], ("autumn-jira-fake", 0, 0));
    }

    #[test]
    fn a_second_version_of_a_shared_crate_is_found() {
        let tree = "autumn-web v0.11.0\n└── x v1\n\nautumn-web v0.10.0\nautumn-web-macros v0.11.0\nserde v1.0.0\n";
        assert_eq!(
            duplicates(tree),
            ["autumn-web v0.11.0", "autumn-web v0.10.0"]
        );
    }

    #[test]
    fn the_root_lock_check_finds_ecosystem_crates() {
        let lock = "[[package]]\nname = \"pq-src\"\n\n[[package]]\nname = \"pq-sys\"\n";
        assert_eq!(ecosystem_only_in(lock), ["pq-src"]);
    }
}
