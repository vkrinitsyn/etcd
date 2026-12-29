// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! The standalone `etcds` binary (agent.md, "Running it standalone"): the
//! config file and flags it reads, the exit codes it reports, and the signals
//! that stop it.
#![cfg(unix)]

use std::process::{Child, Command, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_etcds");
const CLUSTER: &str = "11111111-1111-5111-8111-111111111111";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// A config file of its own for one run, removed when dropped.
struct ConfigFile(std::path::PathBuf);

impl ConfigFile {
    fn new(contents: &str) -> Self {
        let p = std::env::temp_dir().join(format!("etcds-test-{}.yml", uuid::Uuid::new_v4()));
        std::fs::write(&p, contents).unwrap();
        ConfigFile(p)
    }
    fn missing() -> Self {
        ConfigFile(std::env::temp_dir().join(format!("etcds-test-{}-absent.yml", uuid::Uuid::new_v4())))
    }
    fn arg(&self) -> String {
        self.0.display().to_string()
    }
}

impl Drop for ConfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn spawn(cfg: &ConfigFile, args: &[&str]) -> Child {
    Command::new(BIN)
        .arg("--config").arg(cfg.arg())
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the etcds binary starts")
}

/// Wait for a child that is expected to exit on its own, killing it if it does not.
fn exit_code(mut child: Child) -> (i32, String) {
    for _ in 0..200 {
        if let Some(status) = child.try_wait().unwrap() {
            let mut err = String::new();
            use std::io::Read;
            child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
            return (status.code().expect("exited, not signalled"), err);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    panic!("etcds did not exit on its own");
}

fn signal(child: &Child, sig: &str) {
    let ok = Command::new("kill").arg(format!("-{}", sig)).arg(child.id().to_string())
        .status().unwrap().success();
    assert!(ok, "kill -{} {}", sig, child.id());
}

/// Connect to a node the binary serves, waiting for it to bind.
async fn connect(port: u16) -> etcd_client::Client {
    let url = format!("http://127.0.0.1:{}", port);
    for _ in 0..100 {
        if let Ok(mut c) = etcd_client::Client::connect([url.as_str()], None).await
            && c.status().await.is_ok() {
                return c;
            }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("etcds on {} never answered", url);
}

/// The settings come from the file, the node serves the etcd API on the
/// listen url, and a termination signal stops it with exit code 0.
#[tokio::test]
async fn it_serves_from_its_config_file_and_stops_on_a_signal() {
    for (sig, level) in [("TERM", "warning"), ("INT", "info"), ("HUP", "WARN")] {
        let port = free_port();
        let cfg = ConfigFile::new(&format!(
            "listen_client_urls: 127.0.0.1:{}\ncluster: {}\nlog_level: {}\nterm: 4\n",
            port, CLUSTER, level));
        let child = spawn(&cfg, &[]);
        let mut client = connect(port).await;
        assert_eq!(client.status().await.unwrap().raft_term(), 4, "term from the file");
        client.put("k", "v", None).await.unwrap();
        assert_eq!(client.get("k", None).await.unwrap().kvs()[0].value(), b"v");

        signal(&child, sig);
        let (code, _) = exit_code(child);
        assert_eq!(code, 0, "SIG{} is an orderly stop", sig);
    }
}

/// A flag given on the command line wins over the file.
#[tokio::test]
async fn a_flag_wins_over_the_file() {
    let port = free_port();
    let cfg = ConfigFile::new(&format!(
        "listen_client_urls: 127.0.0.1:{}\ncluster: {}\nterm: 4\n", port, CLUSTER));
    let child = spawn(&cfg, &["--term", "9", "--log-level", "debug"]);
    let mut client = connect(port).await;
    assert_eq!(client.status().await.unwrap().raft_term(), 9);
    signal(&child, "TERM");
    assert_eq!(exit_code(child).0, 0);
}

/// A missing file is not an error: the flags and defaults stand.
#[tokio::test]
async fn a_missing_file_leaves_the_flags() {
    let port = free_port();
    let cfg = ConfigFile::missing();
    let listen = format!("127.0.0.1:{}", port);
    let child = spawn(&cfg, &["--listen-client-urls", &listen, "--cluster", CLUSTER,
        "--log-level", "trace"]);
    let mut client = connect(port).await;
    assert_eq!(client.status().await.unwrap().raft_term(), 1, "clap's default term");
    signal(&child, "TERM");
    assert_eq!(exit_code(child).0, 0);
}

/// A file that does not parse is refused at start, naming the file: exit 11.
#[test]
fn a_bad_config_file_exits_11() {
    let cfg = ConfigFile::new("term: [not a number\n");
    let (code, err) = exit_code(spawn(&cfg, &[]));
    assert_eq!(code, 11);
    assert!(err.contains(&cfg.arg()), "the message names the file: {}", err);
}

/// A node id that is not a UUID fails `EtcdNode::init`: exit 13.
#[test]
fn a_bad_node_id_exits_13() {
    let cfg = ConfigFile::missing();
    let (code, _) = exit_code(spawn(&cfg, &["--node", "not-a-uuid", "--log-level", "error"]));
    assert_eq!(code, 13);
}

/// A listen address that does not parse fails `serve`: exit 12.
#[test]
fn an_unparsable_listen_address_exits_12() {
    let cfg = ConfigFile::missing();
    let (code, _) = exit_code(spawn(&cfg, &["--listen-client-urls", "127.0.0.1", "--cluster", CLUSTER]));
    assert_eq!(code, 12);
}

/// A port somebody else holds: the server cannot bind, and the process exits 10.
#[test]
fn a_port_in_use_exits_10() {
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = held.local_addr().unwrap().to_string();
    let cfg = ConfigFile::missing();
    let (code, _) = exit_code(spawn(&cfg, &["--listen-client-urls", &listen, "--cluster", CLUSTER]));
    assert_eq!(code, 10);
    drop(held);
}

/// [tls] An https:// port with no certificate is not served, as plain text or at all: exit 12, the setting named.
#[test]
fn an_https_port_without_a_certificate_exits_12() {
    let cfg = ConfigFile::missing();
    let listen = format!("https://127.0.0.1:{}", free_port());
    let (code, _) = exit_code(spawn(&cfg, &["--listen-client-urls", &listen, "--cluster", CLUSTER]));
    assert_eq!(code, 12);
}

/// [tls] With a certificate the binary serves TLS: a client with its CA completes the handshake on HTTP/2, one
/// that trusts another does not. The certificate is made by the openssl tool; without it the test says so.
#[cfg(feature = "tls")]
#[test]
fn an_https_port_serves_tls() {
    let dir = std::env::temp_dir().join(format!("etcds-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let at = |f: &str| dir.join(f).display().to_string();
    let made = ["own", "other"].iter().all(|n| {
        Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "2",
                "-subj", &format!("/CN={}", n), "-addext", "subjectAltName=IP:127.0.0.1",
                "-keyout", &at(&format!("{}.key", n)), "-out", &at(&format!("{}.pem", n))])
            .stdout(Stdio::null()).stderr(Stdio::null())
            .status().is_ok_and(|s| s.success())
    });
    if made {
        let port = free_port();
        let cfg = ConfigFile::new(&format!(
            "listen_client_urls: https://127.0.0.1:{}\ncluster: {}\ncert_file: {}\nkey_file: {}\n",
            port, CLUSTER, at("own.pem"), at("own.key")));
        let child = spawn(&cfg, &[]);
        let hello = |ca: &str| {
            let out = Command::new("openssl")
                .args(["s_client", "-connect", &format!("127.0.0.1:{}", port), "-CAfile", &at(ca), "-verify_return_error", "-alpn", "h2"])
                .stdin(Stdio::null()).output().unwrap();
            (out.status.success(), String::from_utf8_lossy(&out.stdout).contains("ALPN protocol: h2"))
        };
        let up = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
        let (own, other) = (hello("own.pem"), hello("other.pem"));
        signal(&child, "TERM");
        let (code, _) = exit_code(child);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(up, "it listens");
        assert_eq!(own, (true, true), "the handshake, and HTTP/2");
        assert!(!other.0, "a client of another CA refuses it");
        assert_eq!(code, 0);
    } else {
        let _ = std::fs::remove_dir_all(&dir);
        eprintln!("no openssl tool: not run");
    }
}
