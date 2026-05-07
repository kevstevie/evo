//! Test fixture: hold an MCP Pool open until terminated. Used by S4 to
//! verify that SIGINT to the holding process actually triggers Pool cleanup.
//!
//! Args: <serena_dir> <workspace_dir> <run_dir>
//! Output (stdout, line-buffered):
//!   ready <port>           — emitted once the pool is up
//!   bye                    — emitted just before exit (proves Drop ran)

use ralphlike::mcp::{self, McpServerConfig, McpTransport, Pool};
use std::io::Write;
use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let serena_dir = args.next().expect("usage: pool_holder <serena> <ws> <rd>");
    let workspace = PathBuf::from(args.next().expect("workspace arg"));
    let run_dir = PathBuf::from(args.next().expect("run_dir arg"));

    let cfg = vec![McpServerConfig {
        name: "serena".into(),
        command: vec![
            "uv".into(),
            "run".into(),
            "--directory".into(),
            serena_dir,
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
    }];

    // Pretend we're inside an orchestrated run so the signal handler has
    // a run_id to surface on SIGINT/SIGTERM/SIGHUP.
    mcp::set_active_run_id("smoke-test-0001");

    let pool = Pool::start(&cfg, &workspace, &run_dir).expect("pool start");
    let body = std::fs::read_to_string(pool.config_path().unwrap()).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    let url = parsed["mcpServers"]["serena"]["url"].as_str().unwrap();
    let port: u16 = url
        .trim_start_matches("http://127.0.0.1:")
        .trim_end_matches("/mcp")
        .parse()
        .unwrap();
    println!("ready {port}");
    std::io::stdout().flush().unwrap();

    // Sleep until the test signals us. Without an explicit signal handler,
    // SIGINT will terminate the process and Drop will *not* run — that's the
    // bug the S4 harness is looking for.
    std::thread::sleep(std::time::Duration::from_secs(120));

    println!("bye");
    drop(pool);
}
