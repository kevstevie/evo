//! Long-lived MCP server pool.
//!
//! For run-scoped MCP servers (notably serena, whose LSP indexing is the
//! dominant per-stage cold-start cost), spawn each as a streamable-HTTP / SSE
//! daemon once at run start, write an `--mcp-config`-compatible JSON pointing
//! at those endpoints, and tear them down on Drop. Every stage CLI invocation
//! during the run connects to the same warm daemons instead of paying its own
//! cold-start.
//!
//! The orchestrator owns one `Pool` for the lifetime of a run. When
//! `mcp_pool` is empty in `pipeline.yaml`, `Pool::start` returns an empty
//! pool that callers treat as "use stage.mcp_config / global config as-is".

use crate::error::{RalphError, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Process-group IDs of every live daemon, keyed for the signal handler so
/// that an unhandled SIGINT/SIGTERM/SIGHUP — which bypasses Drop — can still
/// kill the daemons before the process exits. Updated by spawn_one (insert)
/// and Pool::Drop (remove). Mutex contention is rare; the signal path uses
/// `try_lock` to avoid deadlocking against an in-flight insert/remove.
static POOL_PGIDS: Mutex<Vec<i32>> = Mutex::new(Vec::new());
static HANDLER_INSTALLED: AtomicBool = AtomicBool::new(false);

/// The current run's id, registered by the orchestrator so the signal
/// handler can surface it to the user before exiting (so the user knows
/// which run id to pass to `evo resume`). None when no run is active.
static ACTIVE_RUN_ID: Mutex<Option<String>> = Mutex::new(None);

/// Register the currently-executing run's id. Subsequent SIGINT/SIGTERM/SIGHUP
/// will print it to stderr before the process exits. Call `clear_active_run_id`
/// on a clean run end so a stray signal between runs doesn't print stale info.
pub fn set_active_run_id(id: &str) {
    if let Ok(mut g) = ACTIVE_RUN_ID.lock() {
        *g = Some(id.to_string());
    }
}

pub fn clear_active_run_id() {
    if let Ok(mut g) = ACTIVE_RUN_ID.lock() {
        *g = None;
    }
}

/// Per-server declaration in `pipeline.yaml`. The launch `command` may
/// reference `{port}` (replaced with an evo-allocated free port) and
/// `{workspace}` (replaced with the run's worktree path). The `url` template
/// is the same — that's the endpoint claude CLI will be told to connect to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: Vec<String>,
    /// URL template the CLI uses to reach this server, e.g.
    /// `http://127.0.0.1:{port}/mcp`. Must include `{port}` so evo's
    /// allocated port is wired in.
    pub url: String,
    #[serde(default)]
    pub transport: McpTransport,
    #[serde(default = "default_ready_timeout_ms")]
    pub ready_timeout_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    /// Streamable HTTP transport (recommended, supported by serena).
    #[default]
    Http,
    /// Server-Sent Events transport.
    Sse,
}

impl McpTransport {
    fn as_config_type(self) -> &'static str {
        match self {
            McpTransport::Http => "http",
            McpTransport::Sse => "sse",
        }
    }
}

fn default_ready_timeout_ms() -> u64 {
    30_000
}

/// One spawned daemon plus the bookkeeping needed to write its config entry.
struct RunningServer {
    name: String,
    transport: McpTransport,
    url: String,
    child: Child,
    /// Process-group id of the spawned daemon. Equal to `child.id()` because
    /// we spawn with `process_group(0)`. Stored separately so the cleanup
    /// path doesn't have to call `child.id()` (which would still work, but
    /// keeping the explicit field documents the invariant).
    pgid: i32,
}

/// Pool of MCP daemons for a single run. `config_path()` returns the path to
/// the generated `mcp-config.json`; pass it to claude CLI as
/// `--mcp-config`. Killing happens in `Drop` so any panic / early return
/// from the orchestrator still cleans up the daemons.
pub struct Pool {
    servers: Vec<RunningServer>,
    config_path: PathBuf,
}

impl Pool {
    /// Spawn each declared server, wait until each is accepting TCP, write
    /// the MCP config, and return the pool. An empty `servers` list yields a
    /// no-op pool — call `is_empty()` to skip wiring.
    pub fn start(
        servers: &[McpServerConfig],
        workspace: &Path,
        run_dir: &Path,
    ) -> Result<Pool> {
        if servers.is_empty() {
            return Ok(Pool {
                servers: vec![],
                config_path: PathBuf::new(),
            });
        }

        // Install the SIGINT/SIGTERM/SIGHUP cleanup handler before any
        // daemon is spawned — if the very first spawn races with a signal,
        // the handler still finds the (already-registered) PGID and kills it.
        ensure_signal_handler_installed();

        let log_dir = run_dir.join(".evo");
        std::fs::create_dir_all(&log_dir).map_err(|e| RalphError::io(&log_dir, e))?;

        let mut running = Vec::with_capacity(servers.len());
        for s in servers {
            // If a later server fails to start, Drop on `running` still kills
            // the earlier ones — that's why we collect into a Vec first
            // rather than returning the spawn result directly.
            running.push(spawn_one(s, workspace, &log_dir)?);
        }

        let config_path = log_dir.join("mcp-config.json");
        write_mcp_config(&running, &config_path)?;

        Ok(Pool {
            servers: running,
            config_path,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// Path to the generated MCP config. `None` when the pool is empty.
    pub fn config_path(&self) -> Option<&Path> {
        if self.is_empty() {
            None
        } else {
            Some(&self.config_path)
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        for s in self.servers.iter_mut() {
            // Each daemon is a process group leader (see spawn_one). Send
            // SIGTERM to the whole group first so the daemon can flush; if
            // it doesn't exit promptly, escalate to SIGKILL. On non-unix,
            // fall back to plain child.kill() — best-effort either way.
            #[cfg(unix)]
            kill_process_group(&mut s.child);
            #[cfg(not(unix))]
            {
                let _ = s.child.kill();
                let _ = s.child.wait();
            }
            // Whichever path killed the daemon, take it off the signal-handler
            // registry so a later signal doesn't try to kill a reaped pid (or
            // worse, a recycled pid pointing at unrelated processes).
            unregister_pgid(s.pgid);
        }
    }
}

#[cfg(unix)]
fn kill_process_group(child: &mut Child) {
    let pid = child.id() as i32;
    // SIGTERM first — gives the daemon a chance to release its port and log
    // a clean shutdown. Negative pid → killpg semantics on Unix.
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }
    // Wait up to ~1s for graceful exit, then SIGKILL the whole group.
    let deadline = Instant::now() + Duration::from_millis(1000);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
                let _ = child.wait();
                break;
            }
        }
    }
}

#[cfg(unix)]
extern "C" fn cleanup_signal_handler(_signum: libc::c_int) {
    // Async-signal-safe: only write(2), kill(2), _exit(2). We use try_lock
    // so a signal arriving while a registry is mid-mutation skips that
    // step rather than deadlocking — a leaked daemon or missed message is
    // bad, a hung process is worse.

    // Surface the active run id so the user can `evo resume` it. This is
    // the only user-facing message the signal path emits.
    if let Ok(g) = ACTIVE_RUN_ID.try_lock() {
        if let Some(id) = g.as_deref() {
            unsafe {
                let prefix = b"\nevo: interrupted - run_id=";
                libc::write(2, prefix.as_ptr() as *const _, prefix.len());
                libc::write(2, id.as_ptr() as *const _, id.len());
                let suffix = b" (resume: evo resume ";
                libc::write(2, suffix.as_ptr() as *const _, suffix.len());
                libc::write(2, id.as_ptr() as *const _, id.len());
                libc::write(2, b")\n".as_ptr() as *const _, 2);
            }
        }
    }

    // SIGKILL (not SIGTERM) here because we're about to _exit and can't
    // wait for graceful teardown.
    if let Ok(pgids) = POOL_PGIDS.try_lock() {
        for &pgid in pgids.iter() {
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    // 130 = standard "killed by SIGINT" exit code. Not exactly right for
    // SIGTERM/SIGHUP but the cleanup matters more than the exit-code purity.
    unsafe { libc::_exit(130) };
}

#[cfg(unix)]
fn ensure_signal_handler_installed() {
    if HANDLER_INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = cleanup_signal_handler as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

#[cfg(not(unix))]
fn ensure_signal_handler_installed() {}

fn spawn_one(
    cfg: &McpServerConfig,
    workspace: &Path,
    log_dir: &Path,
) -> Result<RunningServer> {
    let port = allocate_free_port()?;
    let placeholders = HashMap::from([
        ("{port}".to_string(), port.to_string()),
        (
            "{workspace}".to_string(),
            workspace.display().to_string(),
        ),
    ]);

    let cmd = substitute_each(&cfg.command, &placeholders);
    if cmd.is_empty() {
        return Err(RalphError::Config(format!(
            "mcp_pool server '{}' has empty command",
            cfg.name
        )));
    }
    let url = substitute(&cfg.url, &placeholders);
    if !url.contains(':') || !url.contains(&port.to_string()) {
        return Err(RalphError::Config(format!(
            "mcp_pool server '{}' url '{}' does not include the allocated port {}",
            cfg.name, url, port
        )));
    }

    let log_path = log_dir.join(format!("mcp-{}.log", cfg.name));
    let log = std::fs::File::create(&log_path).map_err(|e| RalphError::io(&log_path, e))?;
    let log_dup = log.try_clone().map_err(|e| RalphError::io(&log_path, e))?;

    let mut command = Command::new(&cmd[0]);
    command
        .args(&cmd[1..])
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_dup))
        .stdin(Stdio::null());
    // Put the daemon in its own process group so we can kill the *whole
    // tree* on Drop. `uv run serena ...` forks serena as a grandchild;
    // killing only the immediate child (uv) leaves serena orphaned and
    // still bound to its port. With process_group(0), the spawned process
    // becomes the group leader and `killpg(-pid)` reaches every descendant.
    #[cfg(unix)]
    command.process_group(0);
    let child = command.spawn().map_err(|e| RalphError::Subprocess {
        cmd: format!("mcp:{} ({})", cfg.name, cmd[0]),
        code: -1,
        stderr: format!("spawn failed: {e}"),
    })?;

    // Register the new process group with the signal-handler registry so an
    // unhandled SIGINT/SIGTERM/SIGHUP still kills the daemon. Done *before*
    // the readiness probe — if the probe fails and we return Err, the
    // RunningServer's Drop won't be called (we never built one), so we need
    // the registry to handle cleanup. We add by PID == PGID (process_group(0)
    // makes the spawned child its own group leader).
    let pgid = child.id() as i32;
    register_pgid(pgid);

    if let Err(e) = wait_for_tcp_ready(port, Duration::from_millis(cfg.ready_timeout_ms)) {
        // Probe failed: kill the (potentially stuck) daemon and unregister
        // before propagating the error.
        #[cfg(unix)]
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
        unregister_pgid(pgid);
        return Err(e);
    }

    Ok(RunningServer {
        name: cfg.name.clone(),
        transport: cfg.transport,
        url,
        child,
        pgid,
    })
}

fn register_pgid(pgid: i32) {
    if let Ok(mut v) = POOL_PGIDS.lock() {
        v.push(pgid);
    }
}

fn unregister_pgid(pgid: i32) {
    if let Ok(mut v) = POOL_PGIDS.lock() {
        v.retain(|&p| p != pgid);
    }
}

fn substitute(template: &str, placeholders: &HashMap<String, String>) -> String {
    let mut s = template.to_string();
    for (k, v) in placeholders {
        s = s.replace(k, v);
    }
    s
}

fn substitute_each(args: &[String], placeholders: &HashMap<String, String>) -> Vec<String> {
    args.iter()
        .map(|a| substitute(a, placeholders))
        .collect()
}

/// Bind, then drop, an OS-assigned port. There's a tiny race window where
/// another process can grab the same port before the daemon binds it; in
/// practice this is negligible and the daemon's startup will fail loudly
/// (which surfaces via `wait_for_tcp_ready` timing out).
fn allocate_free_port() -> Result<u16> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .map_err(|e| RalphError::Config(format!("free port allocation failed: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| RalphError::Config(format!("local_addr failed: {e}")))?
        .port();
    Ok(port)
}

fn wait_for_tcp_ready(port: u16, timeout: Duration) -> Result<()> {
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let deadline = Instant::now() + timeout;
    let mut last_err: Option<std::io::Error> = None;
    while Instant::now() < deadline {
        match TcpStream::connect_timeout(&addr.into(), Duration::from_millis(500)) {
            Ok(_) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(RalphError::Config(format!(
        "MCP server on port {port} not ready within {}ms (last err: {:?})",
        timeout.as_millis(),
        last_err
    )))
}

fn write_mcp_config(servers: &[RunningServer], path: &Path) -> Result<()> {
    let mut entries = serde_json::Map::new();
    for s in servers {
        entries.insert(
            s.name.clone(),
            serde_json::json!({
                "type": s.transport.as_config_type(),
                "url": s.url,
            }),
        );
    }
    let doc = serde_json::json!({ "mcpServers": entries });
    let text =
        serde_json::to_string_pretty(&doc).map_err(|e| RalphError::json(path, e))?;
    std::fs::write(path, text).map_err(|e| RalphError::io(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_running(name: &str, port: u16, transport: McpTransport) -> RunningServer {
        // Stand-in Child: spawn `true` (POSIX no-op that exits immediately).
        // Tests that touch `child` need a real one; tests that only inspect
        // metadata can use this.
        let child = Command::new("true").spawn().unwrap();
        let pgid = child.id() as i32;
        RunningServer {
            name: name.into(),
            transport,
            url: format!("http://127.0.0.1:{port}/mcp"),
            child,
            pgid,
        }
    }

    #[test]
    fn write_mcp_config_emits_claude_compatible_schema() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mcp.json");
        let servers = vec![make_running("serena", 9876, McpTransport::Http)];
        write_mcp_config(&servers, &path).unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let serena = &parsed["mcpServers"]["serena"];
        assert_eq!(serena["type"], "http");
        assert_eq!(serena["url"], "http://127.0.0.1:9876/mcp");
    }

    #[test]
    fn write_mcp_config_supports_sse_transport() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mcp.json");
        let servers = vec![make_running("foo", 1111, McpTransport::Sse)];
        write_mcp_config(&servers, &path).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("\"type\": \"sse\""));
    }

    #[test]
    fn substitute_replaces_port_and_workspace() {
        let mut p = HashMap::new();
        p.insert("{port}".to_string(), "9000".to_string());
        p.insert("{workspace}".to_string(), "/tmp/ws".to_string());
        assert_eq!(
            substitute("--port {port} --proj {workspace}", &p),
            "--port 9000 --proj /tmp/ws"
        );
        // Substitution applies to each arg independently — argv-style.
        let argv = vec![
            "--port".to_string(),
            "{port}".to_string(),
            "--project".to_string(),
            "{workspace}".to_string(),
        ];
        let out = substitute_each(&argv, &p);
        assert_eq!(out, vec!["--port", "9000", "--project", "/tmp/ws"]);
    }

    #[test]
    fn allocate_free_port_returns_a_nonzero_port() {
        // We can't verify "bindable right after" without flakes — the OS may
        // hold the just-closed socket in TIME_WAIT briefly, so an immediate
        // user-space rebind on the same address can fail. The actual proof
        // that allocation works in practice is `pool_start_writes_config`,
        // which spawns a real listener on the allocated port.
        let port = allocate_free_port().unwrap();
        assert!(port > 0, "OS returned port 0");
    }

    #[test]
    fn wait_for_tcp_ready_times_out_when_nothing_listens() {
        // Port 1 is a privileged port that we (as a non-root test) cannot
        // bind, and nothing in user-space normally listens on it — so
        // connect() reliably gets `connection refused` and we exercise the
        // timeout/refused path. Using `allocate_free_port` here is flaky:
        // the just-released port can be grabbed by parallel tests within
        // the wait window, making it briefly listenable.
        let err = wait_for_tcp_ready(1, Duration::from_millis(300)).unwrap_err();
        assert!(format!("{err}").contains("not ready"), "got: {err}");
    }

    #[test]
    fn wait_for_tcp_ready_succeeds_when_listener_present() {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        // listener stays bound for the duration of this scope → connect succeeds
        wait_for_tcp_ready(port, Duration::from_millis(2000)).unwrap();
    }

    #[test]
    fn empty_pool_has_no_config_path() {
        let tmp = tempfile::tempdir().unwrap();
        let pool = Pool::start(&[], tmp.path(), tmp.path()).unwrap();
        assert!(pool.is_empty());
        assert!(pool.config_path().is_none());
    }

    const SERENA_DIR: &str = "/Users/hongseongmin/serena";

    /// Build a serena pool config bound to a random port (substituted by the
    /// pool itself). Used by every live test so the launch invocation is
    /// declared once.
    fn live_serena_cfg() -> Vec<McpServerConfig> {
        vec![McpServerConfig {
            name: "serena".into(),
            command: vec![
                "uv".into(),
                "run".into(),
                "--directory".into(),
                SERENA_DIR.into(),
                "serena".into(),
                "start-mcp-server".into(),
                "--transport".into(),
                "streamable-http".into(),
                "--host".into(),
                "127.0.0.1".into(),
                "--port".into(),
                "{port}".into(),
                "--project".into(),
                "{workspace}".into(),
                "--enable-web-dashboard".into(),
                "False".into(),
                "--open-web-dashboard".into(),
                "False".into(),
            ],
            url: "http://127.0.0.1:{port}/mcp".into(),
            transport: McpTransport::Http,
            ready_timeout_ms: 30_000,
        }]
    }

    fn read_config_url(pool: &Pool, name: &str) -> String {
        let body = std::fs::read_to_string(pool.config_path().unwrap()).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        parsed["mcpServers"][name]["url"].as_str().unwrap().to_string()
    }

    fn mcp_initialize(url: &str) -> std::process::Output {
        std::process::Command::new("curl")
            .args([
                "-sf", "-m", "5",
                "-X", "POST",
                "-H", "Content-Type: application/json",
                "-H", "Accept: application/json, text/event-stream",
                "-d", r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}"#,
                url,
            ])
            .output()
            .unwrap()
    }

    fn port_listening(port: u16) -> bool {
        TcpStream::connect_timeout(
            &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
            Duration::from_millis(200),
        )
        .is_ok()
    }

    fn pgrep_count(pattern: &str) -> usize {
        let out = std::process::Command::new("pgrep")
            .args(["-f", pattern])
            .output()
            .unwrap();
        if !out.status.success() {
            return 0;
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count()
    }

    fn port_from_url(url: &str) -> u16 {
        url.trim_start_matches("http://127.0.0.1:")
            .trim_end_matches("/mcp")
            .parse()
            .unwrap()
    }

    /// Count processes whose command line contains the given unique substring.
    /// Use the allocated port number to scope the match to *our* spawn tree —
    /// otherwise pgrep on "serena start-mcp-server" matches both the `uv` wrapper
    /// and the Python serena child (and any unrelated serena instance running
    /// elsewhere on the machine).
    ///
    /// The pattern leads with "port " (no dashes) because pgrep's option
    /// parser treats a leading "--" as end-of-options, swallowing the match
    /// pattern. Real cmdlines contain "--port <n>" so "port <n>" still
    /// hits exactly the right processes.
    fn pgrep_count_with_port(port: u16) -> usize {
        pgrep_count(&format!("port {port}"))
    }

    /// Live smoke: spin up a real serena daemon via Pool, verify the
    /// generated config and daemon liveness, then drop and confirm cleanup.
    /// Hidden behind --ignored because it needs serena installed at the
    /// hardcoded path. Run with:
    /// `cargo test --release -p ralphlike mcp::tests::live_serena -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_serena_pool_lifecycle() {
        if !std::path::Path::new(SERENA_DIR).exists() {
            eprintln!("skipping: {SERENA_DIR} not installed");
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("ws");
        let run_dir = tmp.path().join("run");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();

        let port_seen;
        {
            let pool = Pool::start(&live_serena_cfg(), &workspace, &run_dir).unwrap();
            let url = read_config_url(&pool, "serena");
            assert!(url.starts_with("http://127.0.0.1:"));
            port_seen = url
                .trim_start_matches("http://127.0.0.1:")
                .trim_end_matches("/mcp")
                .parse::<u16>()
                .unwrap();

            let probe = mcp_initialize(&url);
            assert!(probe.status.success(), "MCP initialize failed");
            assert!(
                String::from_utf8_lossy(&probe.stdout).contains("\"name\":\"Serena\""),
                "unexpected init response"
            );
        }

        std::thread::sleep(Duration::from_millis(500));
        assert!(
            !port_listening(port_seen),
            "daemon still listening on {port_seen} after Pool drop"
        );
    }

    /// S1: 11 sequential MCP sessions on a single warm daemon. Simulates
    /// the standard 7-stage + review→fix loop pipeline. Each session must
    /// succeed and the daemon process count must stay at 1 throughout.
    #[test]
    #[ignore]
    fn live_serena_handles_repeated_sessions() {
        if !std::path::Path::new(SERENA_DIR).exists() {
            eprintln!("skipping: {SERENA_DIR} not installed");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("ws");
        let run_dir = tmp.path().join("run");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();

        let pool = Pool::start(&live_serena_cfg(), &workspace, &run_dir).unwrap();
        let url = read_config_url(&pool, "serena");
        let port = port_from_url(&url);

        // Snapshot how many processes belong to our spawn tree (uv + serena
        // python child, both matching the unique --port). 11 sessions
        // shouldn't add any more.
        let pool_proc_count = pgrep_count_with_port(port);
        assert!(pool_proc_count >= 1, "expected at least one process for our daemon");

        // 11 = req + spec + plan + test + implement + (review + fix) × 3.
        for i in 0..11 {
            let probe = mcp_initialize(&url);
            assert!(
                probe.status.success(),
                "session {i} failed: stderr={}",
                String::from_utf8_lossy(&probe.stderr)
            );
            assert!(
                String::from_utf8_lossy(&probe.stdout).contains("\"name\":\"Serena\""),
                "session {i} response missing Serena identity"
            );
        }

        // Process count must be unchanged — if serena were forking per
        // session this would balloon. Equal counts prove the LSP/index
        // is shared across all sessions, which is the whole point of the pool.
        let after = pgrep_count_with_port(port);
        assert_eq!(
            after, pool_proc_count,
            "process count changed across 11 sessions (start={pool_proc_count}, end={after}) — daemon is forking per session"
        );
    }

    /// S2: Two pools running concurrently. Each gets its own free port and
    /// only its own daemon — Drop on one must not touch the other.
    #[test]
    #[ignore]
    fn live_serena_concurrent_pools_are_isolated() {
        if !std::path::Path::new(SERENA_DIR).exists() {
            eprintln!("skipping: {SERENA_DIR} not installed");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let ws_a = tmp.path().join("a");
        let ws_b = tmp.path().join("b");
        let rd_a = tmp.path().join("ra");
        let rd_b = tmp.path().join("rb");
        for d in [&ws_a, &ws_b, &rd_a, &rd_b] {
            std::fs::create_dir_all(d).unwrap();
        }

        let pool_a = Pool::start(&live_serena_cfg(), &ws_a, &rd_a).unwrap();
        let pool_b = Pool::start(&live_serena_cfg(), &ws_b, &rd_b).unwrap();

        let url_a = read_config_url(&pool_a, "serena");
        let url_b = read_config_url(&pool_b, "serena");
        assert_ne!(url_a, url_b, "concurrent pools collided on same URL/port");

        // Both must respond independently.
        assert!(mcp_initialize(&url_a).status.success(), "pool A unhealthy");
        assert!(mcp_initialize(&url_b).status.success(), "pool B unhealthy");

        let port_a = url_a
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches("/mcp")
            .parse::<u16>()
            .unwrap();
        let port_b = url_b
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches("/mcp")
            .parse::<u16>()
            .unwrap();

        // Drop A only — B must remain reachable.
        drop(pool_a);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!port_listening(port_a), "pool A daemon survived its Drop");
        assert!(port_listening(port_b), "pool B died when pool A dropped");

        drop(pool_b);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!port_listening(port_b), "pool B daemon survived its Drop");
    }

    /// S3: Process-tree leak audit. After Pool drop, no `serena start-mcp-server`
    /// process should remain (catches the uv-grandchild leak we just fixed).
    #[test]
    #[ignore]
    fn live_serena_drop_leaves_no_orphans() {
        if !std::path::Path::new(SERENA_DIR).exists() {
            eprintln!("skipping: {SERENA_DIR} not installed");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("ws");
        let run_dir = tmp.path().join("run");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();

        let port_used;
        {
            let pool = Pool::start(&live_serena_cfg(), &workspace, &run_dir).unwrap();
            let url = read_config_url(&pool, "serena");
            port_used = port_from_url(&url);
            assert!(mcp_initialize(&url).status.success());
            // While alive, our spawn tree must show at least one matching process.
            assert!(
                pgrep_count_with_port(port_used) >= 1,
                "no process matching our port while Pool was alive"
            );
        }
        // killpg has 1s grace + a small wait for reaping.
        std::thread::sleep(Duration::from_millis(1500));
        // Filter on our unique port so we only audit OUR spawn tree, not
        // unrelated serena instances running for other reasons on this machine.
        let leaked = pgrep_count_with_port(port_used);
        assert_eq!(
            leaked, 0,
            "{leaked} process(es) from our spawn tree leaked after Pool drop"
        );
    }

    #[test]
    fn pool_start_writes_config_for_running_servers() {
        // Use `nc -l <port>` as a stand-in MCP daemon — it just listens on
        // TCP, which is all our readiness probe checks. This exercises the
        // full spawn → probe → write_config path without depending on serena.
        if Command::new("nc").arg("-h").output().is_err() {
            eprintln!("skipping: nc not available");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("ws");
        let run_dir = tmp.path().join("run");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();

        let cfg = vec![McpServerConfig {
            name: "fake".into(),
            // -k = keep listening after connection close; -l = listen
            command: vec![
                "nc".into(),
                "-l".into(),
                "-k".into(),
                "127.0.0.1".into(),
                "{port}".into(),
            ],
            url: "http://127.0.0.1:{port}/mcp".into(),
            transport: McpTransport::Http,
            ready_timeout_ms: 5000,
        }];

        let pool = Pool::start(&cfg, &workspace, &run_dir).unwrap();
        let path = pool.config_path().expect("non-empty pool should have a path");
        let body = std::fs::read_to_string(path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let url = parsed["mcpServers"]["fake"]["url"]
            .as_str()
            .unwrap()
            .to_string();
        // Port substitution must have happened: url no longer contains {port}.
        assert!(!url.contains("{port}"), "url not substituted: {url}");
        assert!(url.starts_with("http://127.0.0.1:"));
        // Pool drops at end of scope → child gets killed.
    }
}
