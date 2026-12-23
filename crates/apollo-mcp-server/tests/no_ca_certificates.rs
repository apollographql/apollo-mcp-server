//! The server runs as a child process, because the environment variables apply
//! to a whole process and the CA certificates are checked once.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::json;

#[test]
fn exports_traces_over_plain_http_without_ca_certificates() {
    let collector = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/traces", collector.local_addr().unwrap());
    let (request_tx, request_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = collector.accept().unwrap();
        let mut request = [0; 1024];
        let read = stream.read(&mut request).unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        request_tx
            .send(String::from_utf8_lossy(&request[..read]).into_owned())
            .unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.yaml");
    // JSON is valid YAML, and it quotes the schema path safely.
    let config = json!({
        "endpoint": "http://127.0.0.1:1/graphql",
        "transport": { "type": "stdio" },
        "schema": {
            "source": "local",
            "path": Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/introspection/tools/testdata/schema.graphql"),
        },
        "introspection": { "introspect": { "enabled": true } },
        "telemetry": { "exporters": { "tracing": {
            "otlp": { "protocol": "http/protobuf", "endpoint": endpoint },
        } } },
    });
    std::fs::write(&config_path, config.to_string()).unwrap();

    let mut server = Command::new(env!("CARGO_BIN_EXE_apollo-mcp-server"))
        .arg(&config_path)
        .env("SSL_CERT_FILE", "/dev/null")
        .env_remove("SSL_CERT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "no-ca-certificates-test", "version": "1.0.0" },
        },
    });
    writeln!(stdin, "{initialize}").unwrap();
    let mut response = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut response)
        .unwrap();
    assert!(
        response.contains(r#""result""#),
        "initialize failed: {response:?}"
    );

    // The stdio server handles SIGTERM once its input closes. It then shuts
    // down and exports the spans it still holds.
    drop(stdin);
    let killed = Command::new("kill")
        .arg(server.id().to_string())
        .status()
        .unwrap();
    assert!(killed.success());
    assert!(server.wait().unwrap().success());

    let request = request_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("no trace export arrived");
    assert!(request.starts_with("POST /v1/traces "), "{request:?}");
}
