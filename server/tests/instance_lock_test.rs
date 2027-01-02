//! D-24: a data directory is owned by one server process at a time.
//!
//! The lock is an OS-level exclusive lock, so it does not depend on a PID file
//! staying in sync: it is released when the owning process exits or crashes, and
//! a second process fails at startup before touching migrations or the listener.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use server::instance_lock::{InstanceLock, LOCK_FILE_NAME};

fn lock_config(dir: &Path) -> infra::config::Config {
    let mut config = infra::config::Config::default();
    let db = dir.join("data").join("nanofile.db");
    config.database.url = format!(
        "sqlite:{}?mode=rwc",
        db.display().to_string().replace('\\', "/")
    );
    config
}

/// The lock is exclusive within one process too: a second open handle on the
/// same lock file is refused, and dropping the first holder releases it.
#[test]
fn second_lock_on_the_same_data_directory_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = lock_config(dir.path());

    let first = InstanceLock::acquire(&config).expect("first holder acquires the lock");
    assert_eq!(
        first.path(),
        dir.path().join("data").join(LOCK_FILE_NAME).as_path()
    );

    let second = InstanceLock::acquire(&config);
    let error = second.expect_err("a second holder must be refused");
    assert!(
        error.to_string().contains("another nanofile instance"),
        "the error must name the single-instance rule: {error}"
    );

    drop(first);
    let third = InstanceLock::acquire(&config).expect("dropping the holder releases the lock");
    drop(third);
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn child_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child present")
    }

    fn stop(mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

fn write_server_config(dir: &Path, port: u16) -> PathBuf {
    let fwd = |path: PathBuf| path.display().to_string().replace('\\', "/");
    let config = format!(
        "[server]\naddr = \"127.0.0.1\"\nport = {port}\nsite_url = \
         \"http://127.0.0.1:{port}\"\nsecret_key = \
         \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\ntray = false\n\n\
         [database]\nurl = \"sqlite:{}?mode=rwc\"\n\n\
         [storage]\nblock_dir = \"{}\"\ntemp_dir = \"{}\"\nthumbnail_dir = \"{}\"\navatar_dir = \"{}\"\n\n\
         [index]\nenabled = false\nindex_dir = \"{}\"\n\n\
         [gc]\nenabled = false\n\n\
         [logging]\nlevel = \"warn\"\nfile_enabled = false\n",
        fwd(dir.join("data").join("nanofile.db")),
        fwd(dir.join("blocks")),
        fwd(dir.join("tmp")),
        fwd(dir.join("thumbnails")),
        fwd(dir.join("avatars")),
        fwd(dir.join("index")),
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, config).expect("write server config");
    path
}

fn spawn_server(config: &Path, log: &Path) -> ChildGuard {
    let log_file = || {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .expect("open server log")
    };
    let child = Command::new(env!("CARGO_BIN_EXE_nanofile"))
        .arg("--config")
        .arg(config)
        .arg("server")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file()))
        .stderr(Stdio::from(log_file()))
        .spawn()
        .expect("spawn nanofile server");
    ChildGuard::new(child)
}

async fn wait_healthy(base_url: &str, server: &mut ChildGuard, timeout: Duration) -> bool {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("health client");
    let deadline = Instant::now() + timeout;
    loop {
        if server
            .child_mut()
            .try_wait()
            .expect("poll server")
            .is_some()
        {
            return false;
        }
        if let Ok(resp) = client.get(format!("{base_url}/health")).send().await
            && resp.status().is_success()
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn log_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Start a real server, then try to start a second one on the same data
/// directory. The second must fail fast with a clear error; once the first is
/// killed (as a crash would), a new process must acquire the lock and serve.
#[tokio::test]
async fn second_instance_refuses_start_and_lock_releases_on_exit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = free_port();
    let config = write_server_config(dir.path(), port);
    let base = format!("http://127.0.0.1:{port}");
    let first_log = dir.path().join("first.log");
    let mut first = spawn_server(&config, &first_log);
    assert!(
        wait_healthy(&base, &mut first, Duration::from_secs(45)).await,
        "the first server did not become healthy:\n{}",
        log_text(&first_log)
    );

    let second_log = dir.path().join("second.log");
    let mut second = spawn_server(&config, &second_log);
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = second.child_mut().try_wait().expect("poll second server") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let second_log_text = log_text(&second_log);
    second.stop();
    let status = status.unwrap_or_else(|| {
        panic!("the second server did not refuse the locked data directory:\n{second_log_text}")
    });
    assert!(
        !status.success(),
        "the second server must exit non-zero:\n{second_log_text}"
    );
    assert!(
        second_log_text.contains("another nanofile instance"),
        "the second server must explain the single-instance rule:\n{second_log_text}"
    );
    assert!(
        !second_log_text.contains("starting nanofile server"),
        "the second server must fail before it starts serving:\n{second_log_text}"
    );

    // Simulate a crash: kill the owner without a graceful shutdown. The OS
    // closes its handles, so the lock must be gone immediately.
    first.stop();
    let port2 = free_port();
    let config2 = write_server_config(dir.path(), port2);
    let base2 = format!("http://127.0.0.1:{port2}");
    let third_log = dir.path().join("third.log");
    let mut third = spawn_server(&config2, &third_log);
    assert!(
        wait_healthy(&base2, &mut third, Duration::from_secs(45)).await,
        "a new server must start once the previous owner exited:\n{}",
        log_text(&third_log)
    );
    third.stop();
}

fn add_user_before_start(config: &Path, email: &str, password: &str) {
    use std::io::Write as _;

    let mut child = Command::new(env!("CARGO_BIN_EXE_nanofile"))
        .arg("--config")
        .arg(config)
        .arg("adduser")
        .arg("--email")
        .arg(email)
        .arg("--password-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn adduser");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(format!("{password}\n").as_bytes())
        .expect("write password");
    let output = child.wait_with_output().expect("wait for adduser");
    assert!(
        output.status.success(),
        "adduser failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// AUD-SEC-06: the process-local authentication cache would let a second server
/// process keep accepting a token revoked in the first for up to 5 minutes. The
/// single-instance lock is the mitigation: a second process cannot start, so no
/// second cache exists, while the owning process clears its cache immediately on
/// the password change.
#[tokio::test]
async fn auth_cache_revocation_is_guarded_by_the_single_instance_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = free_port();
    let config = write_server_config(dir.path(), port);
    add_user_before_start(&config, "root@example.com", "password123");

    let base = format!("http://127.0.0.1:{port}");
    let first_log = dir.path().join("auth-first.log");
    let mut first = spawn_server(&config, &first_log);
    assert!(
        wait_healthy(&base, &mut first, Duration::from_secs(45)).await,
        "the first server did not become healthy:\n{}",
        log_text(&first_log)
    );

    // Log in and prime the owning process's auth cache with the token.
    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("http client");
    let login = http
        .post(format!("{base}/api2/auth-token/"))
        .form(&[
            ("username", "root@example.com"),
            ("password", "password123"),
        ])
        .send()
        .await
        .expect("login request");
    assert_eq!(login.status(), 200, "login failed");
    let token = login.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .expect("token")
        .to_string();
    let ping = http
        .get(format!("{base}/api2/account/info/"))
        .header("Authorization", format!("Token {token}"))
        .send()
        .await
        .expect("account info");
    assert_eq!(ping.status(), 200);

    // The second process is refused while the first owns the data directory:
    // there is no second authentication cache that could hold the token stale.
    let port2 = free_port();
    let second_config = write_server_config(dir.path(), port2);
    let second_log = dir.path().join("auth-second.log");
    let mut second = spawn_server(&second_config, &second_log);
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = second.child_mut().try_wait().expect("poll second server") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let second_log_text = log_text(&second_log);
    second.stop();
    let status = status.unwrap_or_else(|| {
        panic!("the second server did not refuse the locked data directory:\n{second_log_text}")
    });
    assert!(
        !status.success(),
        "the second server must fail:\n{second_log_text}"
    );
    assert!(
        second_log_text.contains("another nanofile instance"),
        "the second server must name the lock:\n{second_log_text}"
    );

    // Change the password in the owning process through the real Web form. The
    // in-process auth cache is cleared, so the primed token is rejected at once.
    let browser = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .cookie_store(true)
        .build()
        .expect("browser");
    let login = browser
        .post(format!("{base}/accounts/login/"))
        .form(&[("email", "root@example.com"), ("password", "password123")])
        .send()
        .await
        .expect("web login");
    assert!(login.status().is_redirection(), "web login failed");
    let settings = browser
        .get(format!("{base}/settings/"))
        .send()
        .await
        .expect("settings page")
        .text()
        .await
        .unwrap();
    let csrf = settings
        .split(r#"name="csrf_token" value=""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("csrf token on settings page")
        .to_string();
    let changed = browser
        .post(format!("{base}/settings/password/"))
        .form(&[
            ("old_password", "password123"),
            ("new_password", "newpassword123"),
            ("csrf_token", csrf.as_str()),
        ])
        .send()
        .await
        .expect("password change");
    assert_eq!(changed.status(), 302, "password change failed");
    let stale = http
        .get(format!("{base}/api2/account/info/"))
        .header("Authorization", format!("Token {token}"))
        .send()
        .await
        .expect("stale token request");
    assert_eq!(
        stale.status(),
        401,
        "the owning process must reject the revoked token immediately"
    );

    first.stop();
}
