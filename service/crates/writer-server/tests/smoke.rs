//! Startup and shutdown smoke test of the `writer-server` executable.
#![cfg(unix)]

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Kills the server if the test fails before it exits.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Server {
    /// Starts the server with its data in `data_dir`, so no test reaches a
    /// writer's data.
    fn start(port: &str, data_dir: impl AsRef<OsStr>) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
            .env("WRITER_PORT", port)
            .env("WRITER_DATA_DIR", data_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("writer-server starts");
        Self(child)
    }

    fn wait(&mut self) -> (ExitStatus, String) {
        let started = Instant::now();
        let status = loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                break status;
            }
            assert!(started.elapsed() < TIMEOUT, "writer-server did not exit");
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut stderr = String::new();
        self.0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (status, stderr)
    }
}

fn unused_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn get_health(port: u16) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(
        b"GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

/// Waits until the server answers the health request.
fn wait_for_health(server: &mut Server, port: u16) -> String {
    let started = Instant::now();
    loop {
        if let Ok(response) = get_health(port) {
            break response;
        }
        if let Some(status) = server.0.try_wait().unwrap() {
            let (_, stderr) = server.wait();
            panic!("writer-server exited early with {status}: {stderr}");
        }
        assert!(
            started.elapsed() < TIMEOUT,
            "writer-server did not answer on port {port}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn terminate(server: &mut Server) -> (ExitStatus, String) {
    let killed = Command::new("kill")
        .args(["-TERM", &server.0.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    server.wait()
}

#[test]
fn serves_health_on_the_configured_port_and_exits_cleanly_on_sigterm() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let port = unused_port();
    let mut server = Server::start(&port.to_string(), &data);

    let response = wait_for_health(&mut server, port);
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(response.ends_with(r#"{"status":"ok"}"#), "{response}");
    // The data folder is created on first use, before the service listens.
    assert!(data.join("workspace/.writer/workspace.json").is_file());

    let (status, stderr) = terminate(&mut server);
    assert_eq!(status.code(), Some(0), "writer-server stderr: {stderr}");
    assert!(stderr.contains(&data.display().to_string()), "{stderr}");
}

#[test]
fn rejects_an_invalid_port_with_exit_2() {
    let dir = TempDir::new().unwrap();
    let mut server = Server::start("not-a-port", dir.path());
    let (status, stderr) = server.wait();
    assert_eq!(status.code(), Some(2));
    assert!(stderr.contains("WRITER_PORT"), "{stderr}");
}

#[test]
fn rejects_an_empty_data_folder_setting_with_exit_2() {
    let mut server = Server::start(&unused_port().to_string(), "");
    let (status, stderr) = server.wait();
    assert_eq!(status.code(), Some(2));
    assert!(stderr.contains("WRITER_DATA_DIR"), "{stderr}");
}

#[test]
fn exits_1_naming_a_data_folder_another_service_owns() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let port = unused_port();
    let mut first = Server::start(&port.to_string(), &data);
    wait_for_health(&mut first, port);

    let mut second = Server::start(&unused_port().to_string(), &data);
    let (status, stderr) = second.wait();
    assert_eq!(status.code(), Some(1));
    assert!(stderr.contains(&data.display().to_string()), "{stderr}");

    let (status, stderr) = terminate(&mut first);
    assert_eq!(status.code(), Some(0), "writer-server stderr: {stderr}");
}

#[test]
fn resolves_a_relative_data_folder_against_the_working_directory() {
    let dir = TempDir::new().unwrap();
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .current_dir(dir.path())
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", "relative/data")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut server = Server(child);
    wait_for_health(&mut server, port);
    assert!(dir.path().join("relative/data/workspace").is_dir());
    let (status, stderr) = terminate(&mut server);
    assert_eq!(status.code(), Some(0), "writer-server stderr: {stderr}");
}

fn http_request(port: u16, method: &str, path: &str, body: Option<&str>) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let payload = body.unwrap_or("");
    let request = match body {
        Some(_) => format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        ),
        None => format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
    };
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn document_language_survives_a_service_restart() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let doc_id = "c0f0a000-0000-4000-8000-000000000041";

    let port = unused_port();
    let mut server = Server::start(&port.to_string(), &data);
    wait_for_health(&mut server, port);
    let create = http_request(
        port,
        "POST",
        "/api/v1/documents",
        Some(
            r#"{"documentId":"c0f0a000-0000-4000-8000-000000000041","parentId":null,"beforeId":null,"title":"Relato","markdown":"¿Dónde está el faro?\n"}"#,
        ),
    );
    assert!(create.starts_with("HTTP/1.1 201 Created\r\n"), "{create}");
    let update = http_request(
        port,
        "PUT",
        &format!("/api/v1/documents/{doc_id}/language"),
        Some(r#"{"language":"es"}"#),
    );
    assert!(update.starts_with("HTTP/1.1 200 OK\r\n"), "{update}");
    assert!(update.contains(r#""language":"es""#), "{update}");
    let (status, stderr) = terminate(&mut server);
    assert_eq!(status.code(), Some(0), "writer-server stderr: {stderr}");

    let port = unused_port();
    let mut restarted = Server::start(&port.to_string(), &data);
    wait_for_health(&mut restarted, port);
    let after = http_request(port, "GET", &format!("/api/v1/documents/{doc_id}"), None);
    assert!(after.starts_with("HTTP/1.1 200 OK\r\n"), "{after}");
    assert!(after.contains(r#""language":"es""#), "{after}");
    let (status, stderr) = terminate(&mut restarted);
    assert_eq!(status.code(), Some(0), "writer-server stderr: {stderr}");
}

#[test]
fn defaults_to_ollama_and_supports_none_and_scripted_pair_writer_settings() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");

    // Default: Ollama provider -> service starts even with Ollama stopped;
    // readiness names Ollama and the default model.
    let port = unused_port();
    let closed_ollama_port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env_remove("WRITER_PAIR_WRITER")
        .env(
            "OLLAMA_HOST",
            format!("http://127.0.0.1:{closed_ollama_port}"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut server = Server(child);
    wait_for_health(&mut server, port);
    let status = http_request(port, "GET", "/api/v1/pair-writer", None);
    assert!(status.starts_with("HTTP/1.1 200 OK\r\n"), "{status}");
    assert!(status.contains(r#""ready":false"#), "{status}");
    assert!(status.contains(r#""provider":"ollama""#), "{status}");
    assert!(status.contains(r#""model":"gemma4:31b-mlx""#), "{status}");
    assert!(
        status.contains(r#""issue":"runtimeUnreachable""#),
        "{status}"
    );
    let (exit, stderr) = terminate(&mut server);
    assert_eq!(exit.code(), Some(0), "writer-server stderr: {stderr}");

    // Explicit WRITER_PAIR_WRITER=none -> unconfigured.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "none")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut none_server = Server(child);
    wait_for_health(&mut none_server, port);
    let status = http_request(port, "GET", "/api/v1/pair-writer", None);
    assert!(status.starts_with("HTTP/1.1 200 OK\r\n"), "{status}");
    assert!(status.contains(r#""ready":false"#), "{status}");
    assert!(status.contains(r#""issue":"notConfigured""#), "{status}");
    let (exit, stderr) = terminate(&mut none_server);
    assert_eq!(exit.code(), Some(0), "writer-server stderr: {stderr}");

    // Configured scripted provider -> readiness is true.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_SCRIPTED_FIRST_TOKEN_MS", "5")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut scripted = Server(child);
    wait_for_health(&mut scripted, port);
    let status = http_request(port, "GET", "/api/v1/pair-writer", None);
    assert!(status.contains(r#""ready":true"#), "{status}");
    assert!(status.contains(r#""provider":"scripted""#), "{status}");
    let (exit, stderr) = terminate(&mut scripted);
    assert_eq!(exit.code(), Some(0), "writer-server stderr: {stderr}");

    // Invalid WRITER_PAIR_WRITER -> exit 2 naming the variable.
    let invalid = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", unused_port().to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "unknown-provider")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut invalid = Server(invalid);
    let (exit, stderr) = invalid.wait();
    assert_eq!(exit.code(), Some(2));
    assert!(stderr.contains("WRITER_PAIR_WRITER"), "{stderr}");

    // Invalid OLLAMA_HOST -> exit 2 naming the variable.
    let invalid_host = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", unused_port().to_string())
        .env("WRITER_DATA_DIR", &data)
        .env_remove("WRITER_PAIR_WRITER")
        .env("OLLAMA_HOST", "https://remote.example:11434")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut invalid_host = Server(invalid_host);
    let (exit, stderr) = invalid_host.wait();
    assert_eq!(exit.code(), Some(2));
    assert!(stderr.contains("OLLAMA_HOST"), "{stderr}");

    // Invalid WRITER_HOST_MEMORY_GB -> exit 2 naming the variable.
    let invalid_mem = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", unused_port().to_string())
        .env("WRITER_DATA_DIR", &data)
        .env_remove("WRITER_PAIR_WRITER")
        .env("WRITER_HOST_MEMORY_GB", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut invalid_mem = Server(invalid_mem);
    let (exit, stderr) = invalid_mem.wait();
    assert_eq!(exit.code(), Some(2));
    assert!(stderr.contains("WRITER_HOST_MEMORY_GB"), "{stderr}");

    // Invalid WRITER_PROMPTS_DIR -> exit 2 naming the variable.
    let invalid_prompts = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", unused_port().to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_PROMPTS_DIR", dir.path().join("no-such-prompts-dir"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut invalid_prompts = Server(invalid_prompts);
    let (exit, stderr) = invalid_prompts.wait();
    assert_eq!(exit.code(), Some(2));
    assert!(stderr.contains("WRITER_PROMPTS_DIR"), "{stderr}");
}

#[test]
fn threads_turns_snapshots_and_audit_survive_a_service_restart() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let thread_id = "b0f0a000-0000-4000-8000-000000000051";
    let doc_id = "c0f0a000-0000-4000-8000-000000000051";

    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_SCRIPTED_FIRST_TOKEN_MS", "1")
        .env("WRITER_SCRIPTED_TOKENS_PER_SEC", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut server = Server(child);
    wait_for_health(&mut server, port);

    let created = http_request(
        port,
        "POST",
        "/api/v1/threads",
        Some(&format!(
            r#"{{"threadId":"{thread_id}","documentId":"{doc_id}","documentTitle":"Harbor","title":"Restart check"}}"#
        )),
    );
    assert!(created.starts_with("HTTP/1.1 201 Created\r\n"), "{created}");

    let streamed = http_request(
        port,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(
            r#"{"turnId":"d0f0a000-0000-4000-8000-000000000051","message":"Give me some ideas about how I can improve this text","document":{"title":"Harbor","content":"The keeper climbed the stairs twice before lighting the lamp.\n"}}"#,
        ),
    );
    assert!(streamed.starts_with("HTTP/1.1 200 OK\r\n"), "{streamed}");
    assert!(streamed.contains("event: done"), "{streamed}");

    let (exit, stderr) = terminate(&mut server);
    assert_eq!(exit.code(), Some(0), "writer-server stderr: {stderr}");

    // Restart on a new port against the same data folder.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server restarts");
    let mut restarted = Server(child);
    wait_for_health(&mut restarted, port);

    let thread_res = http_request(port, "GET", &format!("/api/v1/threads/{thread_id}"), None);
    assert!(
        thread_res.starts_with("HTTP/1.1 200 OK\r\n"),
        "{thread_res}"
    );
    assert!(thread_res.contains(r#""turnCount":1"#), "{thread_res}");

    let audit_res = http_request(
        port,
        "GET",
        &format!("/api/v1/threads/{thread_id}/audit"),
        None,
    );
    assert!(audit_res.starts_with("HTTP/1.1 200 OK\r\n"), "{audit_res}");
    assert!(
        audit_res.contains(r#""outcome":"completed""#),
        "{audit_res}"
    );

    let (exit, stderr) = terminate(&mut restarted);
    assert_eq!(exit.code(), Some(0), "writer-server stderr: {stderr}");
}

#[test]
fn model_settings_survive_a_service_restart() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");

    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_SCRIPTED_MEMORY_GB", "16")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut server = Server(child);
    wait_for_health(&mut server, port);

    let updated = http_request(
        port,
        "PUT",
        "/api/v1/pair-writer/models",
        Some(r#"{"conversation":"qwen3.8:27b-mlx"}"#),
    );
    assert!(updated.starts_with("HTTP/1.1 200 OK\r\n"), "{updated}");
    assert!(
        updated.contains(r#""model":"qwen3.8:27b-mlx""#),
        "{updated}"
    );
    assert!(updated.contains(r#""machineMemoryGb":16"#), "{updated}");

    let (exit, stderr) = terminate(&mut server);
    assert_eq!(exit.code(), Some(0), "writer-server stderr: {stderr}");

    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server restarts");
    let mut restarted = Server(child);
    wait_for_health(&mut restarted, port);

    let status = http_request(port, "GET", "/api/v1/pair-writer", None);
    assert!(status.starts_with("HTTP/1.1 200 OK\r\n"), "{status}");
    assert!(status.contains(r#""model":"qwen3.8:27b-mlx""#), "{status}");

    let (exit, stderr) = terminate(&mut restarted);
    assert_eq!(exit.code(), Some(0), "writer-server stderr: {stderr}");
    assert!(
        stderr.contains("qwen3.8:27b-mlx"),
        "startup log should report effective persisted model: {stderr}"
    );
}

#[test]
fn rejects_invalid_writer_storage_with_exit_2() {
    let dir = TempDir::new().unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", unused_port().to_string())
        .env("WRITER_DATA_DIR", dir.path())
        .env("WRITER_STORAGE", "unknown-backend")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts");
    let mut server = Server(child);
    let (status, stderr) = server.wait();
    assert_eq!(status.code(), Some(2));
    assert!(stderr.contains("WRITER_STORAGE"), "{stderr}");
}

#[test]
fn serves_persists_and_locks_workspace_and_threads_on_sqlite_backend() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("sqlite-data");
    let doc_id = "c0f0a000-0000-4000-8000-000000000071";
    let thread_id = "b0f0a000-0000-4000-8000-000000000071";

    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_STORAGE", "sqlite")
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_SCRIPTED_FIRST_TOKEN_MS", "1")
        .env("WRITER_SCRIPTED_TOKENS_PER_SEC", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server starts on sqlite");
    let mut server = Server(child);
    wait_for_health(&mut server, port);

    assert!(data.join("writer.db").is_file());
    assert!(!data.join("workspace").exists());

    // A second writer-server on the same SQLite database fails with exit 1.
    let second_child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", unused_port().to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_STORAGE", "sqlite")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("second writer-server starts");
    let mut second = Server(second_child);
    let (status, stderr) = second.wait();
    assert_eq!(status.code(), Some(1));
    assert!(stderr.contains("writer.db"), "{stderr}");

    let created = http_request(
        port,
        "POST",
        "/api/v1/documents",
        Some(&format!(
            r#"{{"documentId":"{doc_id}","parentId":null,"beforeId":null,"title":"Harbor","markdown":"The keeper lit the lamp.\n"}}"#
        )),
    );
    assert!(created.starts_with("HTTP/1.1 201 Created\r\n"), "{created}");

    let thread = http_request(
        port,
        "POST",
        "/api/v1/threads",
        Some(&format!(
            r#"{{"threadId":"{thread_id}","documentId":"{doc_id}","documentTitle":"Harbor","title":"SQLite check"}}"#
        )),
    );
    assert!(thread.starts_with("HTTP/1.1 201 Created\r\n"), "{thread}");

    let streamed = http_request(
        port,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(
            r#"{"turnId":"d0f0a000-0000-4000-8000-000000000071","message":"Give me some ideas about how I can improve this text","document":{"title":"Harbor","content":"The keeper lit the lamp.\n"}}"#,
        ),
    );
    assert!(streamed.contains("event: done"), "{streamed}");

    let (exit, stderr) = terminate(&mut server);
    assert_eq!(exit.code(), Some(0), "writer-server stderr: {stderr}");

    // Restart on SQLite and confirm document and thread survived.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_STORAGE", "sqlite")
        .env("WRITER_PAIR_WRITER", "scripted")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writer-server restarts on sqlite");
    let mut restarted = Server(child);
    wait_for_health(&mut restarted, port);

    let doc = http_request(
        port,
        "GET",
        &format!("/api/v1/documents/{doc_id}/content"),
        None,
    );
    assert!(doc.starts_with("HTTP/1.1 200 OK\r\n"), "{doc}");
    assert!(doc.contains("The keeper lit the lamp."), "{doc}");

    let th = http_request(port, "GET", &format!("/api/v1/threads/{thread_id}"), None);
    assert!(th.starts_with("HTTP/1.1 200 OK\r\n"), "{th}");
    assert!(th.contains(r#""turnCount":1"#), "{th}");

    let (exit, stderr) = terminate(&mut restarted);
    assert_eq!(exit.code(), Some(0), "writer-server stderr: {stderr}");
}

#[test]
fn copy_command_round_trips_filesystem_to_sqlite_and_back() {
    let dir = TempDir::new().unwrap();
    let fs_src = dir.path().join("fs-src");
    let sqlite_dst = dir.path().join("sqlite-dst");
    let fs_back = dir.path().join("fs-back");
    let ws_only_dst = dir.path().join("ws-only");

    let folder_id = "f0f0a000-0000-4000-8000-000000000081";
    let doc1_id = "c0f0a000-0000-4000-8000-000000000081";
    let doc2_id = "c0f0a000-0000-4000-8000-000000000082";
    let thread_id = "b0f0a000-0000-4000-8000-000000000081";

    // 1. Seed a synthetic workspace + persisted thread on filesystem.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &fs_src)
        .env("WRITER_STORAGE", "filesystem")
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_SCRIPTED_FIRST_TOKEN_MS", "1")
        .env("WRITER_SCRIPTED_TOKENS_PER_SEC", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("seed filesystem server starts");
    let mut seed = Server(child);
    wait_for_health(&mut seed, port);

    let r = http_request(
        port,
        "POST",
        "/api/v1/folders",
        Some(&format!(
            r#"{{"folderId":"{folder_id}","parentId":null,"beforeId":null,"title":"Act 1: Arrival?"}}"#
        )),
    );
    assert!(r.starts_with("HTTP/1.1 201 Created\r\n"), "{r}");

    let r = http_request(
        port,
        "POST",
        "/api/v1/documents",
        Some(&format!(
            r#"{{"documentId":"{doc1_id}","parentId":"{folder_id}","beforeId":null,"title":"Chapter one","markdown":"The keeper climbed the stairs twice before lighting the lamp.\n"}}"#
        )),
    );
    assert!(r.starts_with("HTTP/1.1 201 Created\r\n"), "{r}");

    let r = http_request(
        port,
        "POST",
        "/api/v1/documents",
        Some(&format!(
            r#"{{"documentId":"{doc2_id}","parentId":null,"beforeId":"{folder_id}","title":"Relato","markdown":"¿Dónde está el faro?\n"}}"#
        )),
    );
    assert!(r.starts_with("HTTP/1.1 201 Created\r\n"), "{r}");

    let r = http_request(
        port,
        "PUT",
        &format!("/api/v1/documents/{doc2_id}/language"),
        Some(r#"{"language":"es"}"#),
    );
    assert!(r.starts_with("HTTP/1.1 200 OK\r\n"), "{r}");

    let r = http_request(
        port,
        "POST",
        "/api/v1/threads",
        Some(&format!(
            r#"{{"threadId":"{thread_id}","documentId":"{doc1_id}","documentTitle":"Chapter one","title":"Pacing check"}}"#
        )),
    );
    assert!(r.starts_with("HTTP/1.1 201 Created\r\n"), "{r}");

    let r = http_request(
        port,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(
            r#"{"turnId":"d0f0a000-0000-4000-8000-000000000081","message":"Give me some ideas about how I can improve this text","document":{"title":"Chapter one","content":"The keeper climbed the stairs twice before lighting the lamp.\n"}}"#,
        ),
    );
    assert!(r.contains("event: done"), "{r}");

    let r = http_request(
        port,
        "POST",
        "/api/v1/commits",
        Some(r#"{"message":"Seeded checkpoint"}"#),
    );
    assert!(r.starts_with("HTTP/1.1 201 Created\r\n"), "{r}");

    let expected_workspace = http_request(port, "GET", "/api/v1/workspace", None);
    let expected_commits = http_request(port, "GET", "/api/v1/commits", None);
    let expected_doc1 = http_request(
        port,
        "GET",
        &format!("/api/v1/documents/{doc1_id}/content"),
        None,
    );
    let expected_doc2 = http_request(
        port,
        "GET",
        &format!("/api/v1/documents/{doc2_id}/content"),
        None,
    );

    // Running copy while the source server is still running fails with exit 1 (lock held).
    let locked_copy = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .args([
            "copy",
            "--from",
            "filesystem",
            "--from-dir",
            fs_src.to_str().unwrap(),
            "--to",
            "sqlite",
            "--to-dir",
            sqlite_dst.to_str().unwrap(),
        ])
        .output()
        .expect("locked copy executes");
    assert_eq!(locked_copy.status.code(), Some(1));

    let (exit, stderr) = terminate(&mut seed);
    assert_eq!(exit.code(), Some(0), "seed server stderr: {stderr}");

    let snapshot_dir =
        |root: &std::path::Path| -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
            fn walk(
                base: &std::path::Path,
                dir: &std::path::Path,
                out: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
            ) {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let entry = entry.unwrap();
                    let path = entry.path();
                    if entry.file_type().unwrap().is_dir() {
                        walk(base, &path, out);
                    } else {
                        let rel = path.strip_prefix(base).unwrap().to_path_buf();
                        out.insert(rel, std::fs::read(&path).unwrap());
                    }
                }
            }
            let mut out = std::collections::BTreeMap::new();
            walk(root, root, &mut out);
            out
        };

    // 2. Copy filesystem -> sqlite and verify source files are byte-for-byte unchanged.
    let fs_src_before = snapshot_dir(&fs_src);
    let copy_to_sql = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .args([
            "copy",
            "--from",
            "filesystem",
            "--from-dir",
            fs_src.to_str().unwrap(),
            "--to",
            "sqlite",
            "--to-dir",
            sqlite_dst.to_str().unwrap(),
        ])
        .output()
        .expect("copy to sqlite executes");
    assert_eq!(
        copy_to_sql.status.code(),
        Some(0),
        "copy stderr: {}",
        String::from_utf8_lossy(&copy_to_sql.stderr)
    );
    assert!(sqlite_dst.join("writer.db").is_file());
    assert_eq!(
        snapshot_dir(&fs_src),
        fs_src_before,
        "copy must not modify any file in the filesystem source"
    );

    // 3. Copy sqlite -> filesystem (round-trip back) and verify sqlite source is byte-for-byte unchanged.
    let sqlite_src_before = snapshot_dir(&sqlite_dst);
    let copy_back = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .args([
            "copy",
            "--from",
            "sqlite",
            "--from-dir",
            sqlite_dst.to_str().unwrap(),
            "--to",
            "filesystem",
            "--to-dir",
            fs_back.to_str().unwrap(),
        ])
        .output()
        .expect("copy back to filesystem executes");
    assert_eq!(
        copy_back.status.code(),
        Some(0),
        "copy back stderr: {}",
        String::from_utf8_lossy(&copy_back.stderr)
    );
    assert_eq!(
        snapshot_dir(&sqlite_dst),
        sqlite_src_before,
        "copy must not modify writer.db or any file in the SQLite source"
    );

    // 4. Start server on the round-tripped filesystem copy and assert exact equality.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &fs_back)
        .env("WRITER_STORAGE", "filesystem")
        .env("WRITER_PAIR_WRITER", "scripted")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("round-trip server starts");
    let mut back_server = Server(child);
    wait_for_health(&mut back_server, port);

    let body = |resp: &str| resp.split_once("\r\n\r\n").unwrap().1.to_owned();
    assert_eq!(
        body(&http_request(port, "GET", "/api/v1/workspace", None)),
        body(&expected_workspace)
    );
    assert_eq!(
        body(&http_request(port, "GET", "/api/v1/commits", None)),
        body(&expected_commits)
    );
    assert_eq!(
        body(&http_request(
            port,
            "GET",
            &format!("/api/v1/documents/{doc1_id}/content"),
            None
        )),
        body(&expected_doc1)
    );
    assert_eq!(
        body(&http_request(
            port,
            "GET",
            &format!("/api/v1/documents/{doc2_id}/content"),
            None
        )),
        body(&expected_doc2)
    );
    let back_thread = http_request(port, "GET", &format!("/api/v1/threads/{thread_id}"), None);
    assert!(
        back_thread.starts_with("HTTP/1.1 200 OK\r\n"),
        "{back_thread}"
    );
    assert!(back_thread.contains(r#""turnCount":1"#), "{back_thread}");

    let (exit, stderr) = terminate(&mut back_server);
    assert_eq!(exit.code(), Some(0), "back server stderr: {stderr}");

    // 5. Copy with --workspace-only omits threads while keeping the workspace intact.
    let copy_ws_only = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .args([
            "copy",
            "--from",
            "sqlite",
            "--from-dir",
            sqlite_dst.to_str().unwrap(),
            "--to",
            "filesystem",
            "--to-dir",
            ws_only_dst.to_str().unwrap(),
            "--workspace-only",
        ])
        .output()
        .expect("workspace-only copy executes");
    assert_eq!(copy_ws_only.status.code(), Some(0));

    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &ws_only_dst)
        .env("WRITER_STORAGE", "filesystem")
        .env("WRITER_PAIR_WRITER", "scripted")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("ws-only server starts");
    let mut ws_server = Server(child);
    wait_for_health(&mut ws_server, port);

    assert_eq!(
        body(&http_request(port, "GET", "/api/v1/workspace", None)),
        body(&expected_workspace)
    );
    assert_eq!(
        body(&http_request(port, "GET", "/api/v1/commits", None)),
        body(&expected_commits)
    );
    let missing_thread = http_request(port, "GET", &format!("/api/v1/threads/{thread_id}"), None);
    assert!(
        missing_thread.starts_with("HTTP/1.1 404 Not Found\r\n"),
        "{missing_thread}"
    );
    let (exit, stderr) = terminate(&mut ws_server);
    assert_eq!(exit.code(), Some(0), "ws-only server stderr: {stderr}");

    // 6. Missing source fails with exit 1 without creating the source directory; bad args exit 2.
    let missing_src = dir.path().join("does-not-exist");
    let missing_res = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .args([
            "copy",
            "--from",
            "sqlite",
            "--from-dir",
            missing_src.to_str().unwrap(),
            "--to",
            "filesystem",
            "--to-dir",
            dir.path().join("unused-dst").to_str().unwrap(),
        ])
        .output()
        .expect("missing source copy executes");
    assert_eq!(missing_res.status.code(), Some(1));
    assert!(!missing_src.exists());

    let bad_args = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .args(["copy", "--from", "invalid"])
        .output()
        .expect("bad args executes");
    assert_eq!(bad_args.status.code(), Some(2));

    // 7. Non-empty destination fails with exit 1 without modifying or deleting existing destination.
    let populated_before = snapshot_dir(&sqlite_dst);
    let non_empty = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .args([
            "copy",
            "--from",
            "filesystem",
            "--from-dir",
            fs_src.to_str().unwrap(),
            "--to",
            "sqlite",
            "--to-dir",
            sqlite_dst.to_str().unwrap(),
        ])
        .output()
        .expect("non-empty destination copy executes");
    assert_eq!(non_empty.status.code(), Some(1));
    assert_eq!(snapshot_dir(&sqlite_dst), populated_before);

    // 8. A failed copy removes the newly created destination so a retry is not blocked.
    let snapshots_root = fs_src.join("workspace/.writer/agent/snapshots");
    let mut tampered = false;
    for shard in std::fs::read_dir(&snapshots_root).unwrap() {
        let shard = shard.unwrap();
        if shard.file_type().unwrap().is_dir() {
            for file in std::fs::read_dir(shard.path()).unwrap() {
                let file = file.unwrap();
                if file.path().extension().is_some_and(|e| e == "md") {
                    std::fs::write(file.path(), "corrupted snapshot bytes\n").unwrap();
                    tampered = true;
                    break;
                }
            }
        }
        if tampered {
            break;
        }
    }
    assert!(tampered, "expected at least one snapshot file to corrupt");

    let failed_dst = dir.path().join("failed-sqlite-dst");
    let failed_copy = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .args([
            "copy",
            "--from",
            "filesystem",
            "--from-dir",
            fs_src.to_str().unwrap(),
            "--to",
            "sqlite",
            "--to-dir",
            failed_dst.to_str().unwrap(),
        ])
        .output()
        .expect("failed copy executes");
    assert_eq!(failed_copy.status.code(), Some(1));
    assert!(
        !failed_dst.exists(),
        "failed copy must remove the newly created destination folder"
    );
}

#[test]
fn graceful_shutdown_records_an_automatic_snapshot_of_uncommitted_work() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let doc_id = "c0f0a000-0000-4000-8000-000000000099";

    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "none")
        .env("WRITER_SNAPSHOT_IDLE_SECONDS", "0")
        .env("WRITER_SNAPSHOT_MAX_SECONDS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("server starts");
    let mut server = Server(child);
    wait_for_health(&mut server, port);

    let r = http_request(
        port,
        "POST",
        "/api/v1/documents",
        Some(&format!(
            r#"{{"documentId":"{doc_id}","parentId":null,"beforeId":null,"title":"Draft","markdown":"Uncommitted prose before exit.\n"}}"#
        )),
    );
    assert!(r.starts_with("HTTP/1.1 201 Created\r\n"), "{r}");

    // Stop gracefully: unconditional shutdown snapshot captures the uncommitted draft.
    let (exit, stderr) = terminate(&mut server);
    assert_eq!(exit.code(), Some(0), "server stderr: {stderr}");

    // Restart and verify the automatic snapshot exists in history.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "none")
        .env("WRITER_SNAPSHOT_IDLE_SECONDS", "0")
        .env("WRITER_SNAPSHOT_MAX_SECONDS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("server restarts");
    let mut restarted = Server(child);
    wait_for_health(&mut restarted, port);

    let commits = http_request(port, "GET", "/api/v1/commits", None);
    assert!(commits.starts_with("HTTP/1.1 200 OK\r\n"), "{commits}");
    assert!(commits.contains(r#""kind":"snapshot""#), "{commits}");

    let (exit, stderr) = terminate(&mut restarted);
    assert_eq!(exit.code(), Some(0), "restarted stderr: {stderr}");
}

#[test]
fn scripted_pause_window_override_applies_only_in_scripted_mode_and_preserves_defaults() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");

    // 1. Default scripted AC mode keeps ADR 0011's real 2,600 ms AC pause window.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_SCRIPTED_POWER", "ac")
        .env_remove("WRITER_SCRIPTED_PAUSE_WINDOW_MS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("scripted ac server starts");
    let mut ac_server = Server(child);
    wait_for_health(&mut ac_server, port);
    let ac_status = http_request(port, "GET", "/api/v1/pair-writer", None);
    assert!(
        ac_status.contains(r#""pauseWindowMs":2600"#),
        "expected 2600 ms AC pause window, got: {ac_status}"
    );
    let (exit, stderr) = terminate(&mut ac_server);
    assert_eq!(exit.code(), Some(0), "ac server stderr: {stderr}");

    // 2. Default scripted battery mode keeps ADR 0011's real 12,000 ms battery pause window.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_SCRIPTED_POWER", "battery")
        .env_remove("WRITER_SCRIPTED_PAUSE_WINDOW_MS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("scripted battery server starts");
    let mut batt_server = Server(child);
    wait_for_health(&mut batt_server, port);
    let batt_status = http_request(port, "GET", "/api/v1/pair-writer", None);
    assert!(
        batt_status.contains(r#""pauseWindowMs":12000"#),
        "expected 12000 ms battery pause window, got: {batt_status}"
    );
    let (exit, stderr) = terminate(&mut batt_server);
    assert_eq!(exit.code(), Some(0), "battery server stderr: {stderr}");

    // 3. WRITER_SCRIPTED_PAUSE_WINDOW_MS shortens the pause window in scripted mode.
    let port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_SCRIPTED_PAUSE_WINDOW_MS", "350")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("scripted override server starts");
    let mut fast_server = Server(child);
    wait_for_health(&mut fast_server, port);
    let fast_status = http_request(port, "GET", "/api/v1/pair-writer", None);
    assert!(
        fast_status.contains(r#""pauseWindowMs":350"#),
        "expected 350 ms scripted pause window, got: {fast_status}"
    );
    let (exit, stderr) = terminate(&mut fast_server);
    assert_eq!(exit.code(), Some(0), "fast server stderr: {stderr}");

    // 4. Invalid WRITER_SCRIPTED_PAUSE_WINDOW_MS exits 2 naming the variable.
    let invalid = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", unused_port().to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "scripted")
        .env("WRITER_SCRIPTED_PAUSE_WINDOW_MS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("invalid scripted pause server starts");
    let mut invalid = Server(invalid);
    let (exit, stderr) = invalid.wait();
    assert_eq!(exit.code(), Some(2));
    assert!(
        stderr.contains("WRITER_SCRIPTED_PAUSE_WINDOW_MS"),
        "{stderr}"
    );

    // 5. Real Ollama mode ignores WRITER_SCRIPTED_PAUSE_WINDOW_MS and keeps OS power defaults.
    let port = unused_port();
    let closed_ollama_port = unused_port();
    let child = Command::new(env!("CARGO_BIN_EXE_writer-server"))
        .env("WRITER_PORT", port.to_string())
        .env("WRITER_DATA_DIR", &data)
        .env("WRITER_PAIR_WRITER", "ollama")
        .env(
            "OLLAMA_HOST",
            format!("http://127.0.0.1:{closed_ollama_port}"),
        )
        .env("WRITER_SCRIPTED_PAUSE_WINDOW_MS", "350")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("ollama server starts");
    let mut ollama_server = Server(child);
    wait_for_health(&mut ollama_server, port);
    let ollama_status = http_request(port, "GET", "/api/v1/pair-writer", None);
    assert!(
        !ollama_status.contains(r#""pauseWindowMs":350"#),
        "ollama mode must ignore WRITER_SCRIPTED_PAUSE_WINDOW_MS: {ollama_status}"
    );
    assert!(
        ollama_status.contains(r#""pauseWindowMs":2600"#)
            || ollama_status.contains(r#""pauseWindowMs":12000"#),
        "expected real OS pause window (2600 or 12000), got: {ollama_status}"
    );
    let (exit, stderr) = terminate(&mut ollama_server);
    assert_eq!(exit.code(), Some(0), "ollama server stderr: {stderr}");
}
