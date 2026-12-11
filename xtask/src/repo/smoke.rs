//! `cargo xtask smoke-autumn-app`: boot the real `autumn_app` example and
//! check it over HTTP.
//!
//! The check runs the app in the dev and prod profiles: `GET
//! /issues/OPS-1`, a signed webhook POST gives 200, a copy gives 409, a bad
//! signature gives 401, and `/actuator/health` shows jira. Then SIGTERM
//! must stop the app with exit code 0. Three more runs take the real path
//! with no API token. Each must stop at boot and name the env var of the
//! token. No run may write a secret to its log. Each failure message masks
//! the secrets of the run.

use std::fs::File;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use sha2::Sha256;
use smop::prelude::*;
use smop::serde_json::Value;

/// The manifest directory of the example, from the repository root.
const APP_DIR: &str = "crates/autumn-plugin-jira/examples/autumn_app";

/// The cargo arguments that build the example. The README command runs
/// the same example.
pub const BUILD: &[&str] = &[
    "build",
    "--locked",
    "--quiet",
    "-p",
    "autumn-plugin-jira",
    "--features",
    "testing",
    "--example",
    "autumn_app",
];

/// The pause between two checks of a condition.
const POLL: Duration = Duration::from_millis(100);

/// The longest wait for `GET /` after a start.
const BOOT_LIMIT: Duration = Duration::from_secs(60);

/// The longest wait for the exit after SIGTERM.
const STOP_LIMIT: Duration = Duration::from_secs(15);

/// The longest wait for the failed boot of a run with no API token.
const FAIL_LIMIT: Duration = Duration::from_secs(30);

/// Lowercase hex of `bytes`.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// `n` random bytes in hex.
fn random_hex(n: usize) -> Result<String> {
    use std::io::Read as _;
    let mut bytes = vec![0; n];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(hex(&bytes))
}

/// The random secrets of one check. The webhook secret has 64 chars: the
/// prod profile needs 32 bytes or more.
struct Secrets {
    hook: String,
    signing: String,
}

impl Secrets {
    fn random() -> Result<Self> {
        Ok(Self {
            hook: random_hex(32)?,
            signing: random_hex(32)?,
        })
    }

    /// Returns `text` with each secret replaced by `***`.
    fn mask(&self, text: &str) -> String {
        text.replace(&self.hook, "***")
            .replace(&self.signing, "***")
    }

    /// True when `text` holds a secret.
    fn leak_in(&self, text: &str) -> bool {
        text.contains(&self.hook) || text.contains(&self.signing)
    }

    /// The `X-Hub-Signature` value of `body`.
    fn sign(&self, body: &[u8]) -> Result<String> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.hook.as_bytes())?;
        mac.update(body);
        Ok(format!("sha256={}", hex(&mac.finalize().into_bytes())))
    }
}

/// One running app. Drop kills it.
struct App {
    child: Child,
    base: String,
}

impl Drop for App {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            // The run has failed already. A kill error changes nothing.
            self.child.kill().ok();
            self.child.wait().ok();
        }
    }
}

/// The state of one smoke check.
struct Smoke {
    bin: PathBuf,
    app_dir: PathBuf,
    work: PathBuf,
    log: PathBuf,
    secrets: Secrets,
}

/// Returns a port that is free now. Another process can take it before
/// the app binds it, so [`Smoke::boot`] tries again.
fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// Waits until `done` is true, or until `limit` passes. Returns the last
/// value of `done`.
fn poll(limit: Duration, mut done: impl FnMut() -> Result<bool>) -> Result<bool> {
    let end = Instant::now() + limit;
    loop {
        if done()? {
            return Ok(true);
        }
        if Instant::now() >= end {
            return Ok(false);
        }
        thread::sleep(POLL);
    }
}

/// The curl arguments of a webhook delivery.
const fn webhook_args<'a>(signature: &'a str, id: &'a str, data: &'a str) -> [&'a str; 8] {
    [
        "-H",
        signature,
        "-H",
        "content-type: application/json",
        "-H",
        id,
        "--data-binary",
        data,
    ]
}

/// Sends one request with curl. Gives the status and the body.
fn request(args: &[&str], url: &str, body: &Path, limit: &str) -> Result<(String, String)> {
    let out = Command::new("curl")
        .args(["-s", "--max-time", limit, "--noproxy", "*", "-o"])
        .arg(body)
        .args(["-w", "%{http_code}"])
        .args(args)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .context("curl")?;
    ensure!(out.status.success(), "curl error {}", out.status);
    let status = String::from_utf8_lossy(&out.stdout).into_owned();
    Ok((status, std::fs::read_to_string(body).unwrap_or_default()))
}

impl Smoke {
    /// A failure. The message and the app log are masked.
    fn fail(&self, message: &str) -> smop::anyhow::Error {
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        anyhow!(
            "{}\n--- app log ---\n{}",
            self.secrets.mask(message),
            self.secrets.mask(&log)
        )
    }

    /// Starts the app in `profile` with a clean environment.
    fn start(&self, profile: &str, extra: &[(&str, &str)]) -> Result<App> {
        let port = free_port()?;
        let base = format!("http://127.0.0.1:{port}");
        let log = File::create(&self.log)?;
        let mut command = Command::new(&self.bin);
        command.env_clear();
        for name in ["PATH", "HOME"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .env("AUTUMN_ENV", profile)
            .env("AUTUMN_MANIFEST_DIR", &self.app_dir)
            .env("AUTUMN_SERVER__PORT", port.to_string())
            .env("AUTUMN_SERVER__PRESTOP_GRACE_SECS", "0")
            .envs(extra.iter().copied())
            .stdin(Stdio::null())
            .stderr(log.try_clone()?)
            .stdout(log);
        let child = command
            .spawn()
            .with_context(|| format!("starting {}", self.bin.display()))?;
        Ok(App { child, base })
    }

    /// Waits for `GET /`. Gives false when the app stops.
    fn healthy(&self, app: &mut App) -> Result<bool> {
        let url = format!("{}/", app.base);
        let body = self.work.join("probe");
        let mut stopped = false;
        let up = poll(BOOT_LIMIT, || {
            if app.child.try_wait()?.is_some() {
                stopped = true;
                return Ok(true);
            }
            Ok(request(&["-f"], &url, &body, "2").is_ok_and(|(status, _)| status == "200"))
        })?;
        if stopped {
            return Ok(false);
        }
        if !up {
            return Err(self.fail("no reply in 60 s"));
        }
        Ok(true)
    }

    /// Starts the app and waits for it. Tries up to 3 ports.
    fn boot(&self, profile: &str, extra: &[(&str, &str)]) -> Result<App> {
        for _ in 0..3 {
            let mut app = self.start(profile, extra)?;
            if self.healthy(&mut app)? {
                return Ok(app);
            }
            let log = std::fs::read_to_string(&self.log).unwrap_or_default();
            if !log.contains("Address already in use") {
                return Err(self.fail("the app stopped at boot"));
            }
        }
        Err(self.fail("no free port in 3 tries"))
    }

    /// Sends one request and checks the status. Gives the body. The
    /// message shows only the URL, because the headers can hold a
    /// signature.
    fn expect(&self, want: &str, args: &[&str], url: &str) -> Result<String> {
        let (got, body) = request(args, url, &self.work.join("body"), "10")
            .map_err(|err| self.fail(&format!("{err:#} for {url}")))?;
        if got != want {
            return Err(self.fail(&format!("want {want}, got {got} for {url}: {body}")));
        }
        Ok(body)
    }

    /// Fails unless `text` contains `needle`.
    fn contains(&self, text: &str, needle: &str, message: &str) -> Result<()> {
        if text.contains(needle) {
            Ok(())
        } else {
            Err(self.fail(message))
        }
    }

    /// Waits for the app to stop by itself. Gives its status.
    fn wait_exit(app: &mut App, limit: Duration) -> Result<Option<ExitStatus>> {
        let mut status = None;
        poll(limit, || {
            status = app.child.try_wait()?;
            Ok(status.is_some())
        })?;
        Ok(status)
    }

    /// Sends SIGTERM and wants exit code 0 within 15 s.
    fn stop_cleanly(&self, mut app: App) -> Result<()> {
        sh::cmd("kill")
            .args(["-TERM", &app.child.id().to_string()])
            .quiet()
            .run()
            .map_err(|_| self.fail("the app stopped before SIGTERM"))?;
        match Self::wait_exit(&mut app, STOP_LIMIT)? {
            None => Err(self.fail("no stop within 15 s of SIGTERM")),
            Some(status) if !status.success() => Err(self.fail(&format!("{status} after SIGTERM"))),
            Some(_) => Ok(()),
        }
    }

    fn no_secrets_in_log(&self) -> Result<()> {
        let log = std::fs::read_to_string(&self.log)?;
        if self.secrets.leak_in(&log) {
            return Err(self.fail("the log shows a secret"));
        }
        Ok(())
    }

    /// Boots the app in one profile and checks its routes.
    fn profile(&self, profile: &str) -> Result<()> {
        println!("autumn_app: profile {profile}");
        let app = self.boot(
            profile,
            &[
                ("JIRA_WEBHOOK_SECRET", &self.secrets.hook),
                ("AUTUMN_SECURITY__SIGNING_SECRET", &self.secrets.signing),
                ("AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS", "127.0.0.1"),
            ],
        )?;
        let base = &app.base;
        let json = ["-H", "accept: application/json"];
        let body = self.expect("200", &[], &format!("{base}/"))?;
        self.contains(&body, "autumn_app", "GET / does not name the app")?;
        let body = self.expect("200", &json, &format!("{base}/issues/OPS-1"))?;
        self.contains(&body, "Disk full", "GET /issues/OPS-1 has no summary")?;
        self.expect("404", &json, &format!("{base}/issues/OPS-999"))?;
        self.expect("400", &json, &format!("{base}/issues/not-a-key"))?;

        // A signed delivery, as Jira sends it.
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let hook = self.work.join("hook.json");
        fs::write_string(
            &hook,
            format!(
                r#"{{"timestamp":{now_ms},"webhookEvent":"jira:issue_updated","user":{{"accountId":"acct-ann"}},"issue":{{"id":"10000","key":"OPS-1","fields":{{"summary":"Disk full on db-1"}}}}}}"#
            ),
        )?;
        let signature = format!(
            "X-Hub-Signature: {}",
            self.secrets.sign(&fs::read_bytes(&hook)?)?
        );
        let bad = format!("X-Hub-Signature: sha256={}", "0".repeat(64));
        let id = format!("X-Atlassian-Webhook-Identifier: smoke-{profile}-{now_ms}");
        let data = format!("@{}", hook.display());
        let url = format!("{base}/jira/webhook");
        self.expect("200", &webhook_args(&signature, &id, &data), &url)?;
        self.expect("409", &webhook_args(&signature, &id, &data), &url)?;
        self.expect("401", &webhook_args(&bad, &id, &data), &url)?;
        let log = std::fs::read_to_string(&self.log)?;
        self.contains(&log, "jira event", "the log sink did not log the event")?;

        let body = self.expect("200", &[], &format!("{base}/actuator/health"))?;
        self.contains(&body, "\"jira\"", "the health report has no jira")?;
        self.stop_cleanly(app)?;
        self.no_secrets_in_log()
    }

    /// Starts the real path (`JIRA_SITE` is set) with no API token. The
    /// boot must stop before any call to Jira with a non-zero exit, and the
    /// error must name the env var `name`.
    fn boot_fails(&self, name: &str, extra: &[(&str, &str)]) -> Result<()> {
        let mut env = vec![
            ("JIRA_WEBHOOK_SECRET", self.secrets.hook.as_str()),
            ("JIRA_SITE", "acme"),
            ("JIRA_EMAIL", "smoke@example.com"),
        ];
        env.extend_from_slice(extra);
        let mut app = self.start("dev", &env)?;
        let status = Self::wait_exit(&mut app, FAIL_LIMIT)?
            .ok_or_else(|| self.fail("the app runs with no API token"))?;
        if status.success() {
            return Err(self.fail("exit code 0 with no API token"));
        }
        let log = std::fs::read_to_string(&self.log)?;
        self.contains(
            &log,
            name,
            &format!("the error does not name the variable {name}"),
        )?;
        self.no_secrets_in_log()
    }
}

/// Builds the example and runs every check.
pub fn run(root: &Path) -> Result<()> {
    sh::cargo().args(BUILD).dir(root).echo().run()?;
    let metadata = sh::cargo()
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .dir(root)
        .quiet()
        .output()?;
    let doc: Value = smop::serde_json::from_str(&metadata).context("cargo metadata")?;
    let target = doc["target_directory"]
        .as_str()
        .context("cargo metadata has no target_directory")?;
    let work = fs::temp_dir()?;
    let smoke = Smoke {
        bin: Path::new(target).join("debug/examples/autumn_app"),
        app_dir: root.join(APP_DIR),
        work: work.path().to_path_buf(),
        log: work.path().join("app.log"),
        secrets: Secrets::random()?,
    };
    for profile in ["dev", "prod"] {
        smoke.profile(profile)?;
    }

    println!("autumn_app: a missing JIRA_API_TOKEN stops the boot");
    smoke.boot_fails("JIRA_API_TOKEN", &[])?;

    // The real path reads the profile file and the AUTUMN_JIRA__* env vars,
    // as the fake path does. So the error names the env var of the override.
    println!("autumn_app: the real path reads the AUTUMN_JIRA__ env vars");
    smoke.boot_fails(
        "SMOKE_JIRA_TOKEN",
        &[("AUTUMN_JIRA__API_TOKEN__TOKEN_ENV", "SMOKE_JIRA_TOKEN")],
    )?;

    // AUTUMN_ENV selects the profile file of the real path, as it selects
    // the profile of autumn. A copy of the app dir gets
    // autumn-staging.toml, which names another token env var. So the error
    // must name that env var.
    println!("autumn_app: AUTUMN_ENV selects the profile file of the real path");
    let staging = smoke.work.join("staging");
    fs::copy_dir(&smoke.app_dir, &staging)?;
    fs::write_string(
        staging.join("autumn-staging.toml"),
        "[jira.api_token]\ntoken_env = \"STAGING_JIRA_TOKEN\"\n",
    )?;
    let staging = staging.to_string_lossy().into_owned();
    smoke.boot_fails(
        "STAGING_JIRA_TOKEN",
        &[("AUTUMN_ENV", "staging"), ("AUTUMN_MANIFEST_DIR", &staging)],
    )?;
    println!("autumn_app: OK");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_secrets_are_masked() {
        let secrets = Secrets::random().expect("random bytes");
        assert_eq!(secrets.hook.len(), 64);
        let text = format!("a {} b {}", secrets.hook, secrets.signing);
        assert!(secrets.leak_in(&text));
        let masked = secrets.mask(&text);
        assert_eq!(masked, "a *** b ***");
        assert!(!secrets.leak_in(&masked));
    }

    #[test]
    fn the_signature_is_the_hmac_of_the_body() {
        // RFC 4231 test case 2, as SHA-256 HMAC.
        let secrets = Secrets {
            hook: "Jefe".into(),
            signing: String::new(),
        };
        assert_eq!(
            secrets
                .sign(b"what do ya want for nothing?")
                .expect("a key"),
            "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}
