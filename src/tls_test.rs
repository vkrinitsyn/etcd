// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
use super::*;

fn cfg(listen: &str, f: impl FnOnce(&mut EtcdConfig)) -> EtcdConfig {
    let mut c = EtcdConfig::with_defaults();
    c.cluster = "11111111-1111-5111-8111-111111111111".into();
    c.listen_client_urls = listen.into();
    f(&mut c);
    c
}

fn refused(c: EtcdConfig) -> String {
    server(&c).err().expect("refused")
}

/// [tls] no TLS setting and no https://: the plain port, as before
#[test]
fn a_plain_port_stays_plain() {
    for listen in ["localhost:2379", "http://127.0.0.1:2379", ""] {
        assert!(server(&cfg(listen, |_| {})).unwrap().is_none(), "{}", listen);
    }
    assert!(server(&EtcdConfig::default()).unwrap().is_none(), "an embedder's default");
    // the CA of https:// peers, on a node not yet moved to https:// itself
    assert!(server(&cfg("http://127.0.0.1:2379", |c| c.peer_trusted_ca_file = "ca.pem".into())).unwrap().is_none());
}

/// [tls] a setting that would leave the port plain, or that is not followed, stops the start by its name
#[test]
fn a_setting_is_followed_or_refused_by_name() {
    let e = refused(cfg("http://127.0.0.1:2379", |c| {
        c.cert_file = "c.pem".into();
        c.client_cert_auth = true;
    }));
    assert!(e.starts_with("ETCD-E238 ") && e.contains("cert_file, client_cert_auth") && e.contains("http://127.0.0.1:2379"), "{}", e);
    let given: [(&str, fn(&mut EtcdConfig)); 10] = [
        ("client_crl_file", |c| c.client_crl_file = "x".into()),
        ("client_cert_allowed_hostname", |c| c.client_cert_allowed_hostname = "x".into()),
        ("auto_tls", |c| c.auto_tls = true),
        ("peer_cert_allowed_cn", |c| c.peer_cert_allowed_cn = "x".into()),
        ("peer_cert_allowed_hostname", |c| c.peer_cert_allowed_hostname = "x".into()),
        ("peer_auto_tls", |c| c.peer_auto_tls = true),
        ("peer_crl_file", |c| c.peer_crl_file = "x".into()),
        ("cipher_suites", |c| c.cipher_suites = "x".into()),
        ("tls_min_version", |c| c.tls_min_version = "TLS1.3".into()),
        ("tls_max_version", |c| c.tls_max_version = "TLS1.2".into()),
    ];
    for (name, set) in given {
        for listen in ["http://127.0.0.1:1", "https://127.0.0.1:1"] {
            let e = refused(cfg(listen, set));
            assert!(e.starts_with("ETCD-E237 ") && e.contains(name), "{} {}: {}", listen, name, e);
        }
    }
}

/// [tls] without the feature an https:// port is refused, not served as plain text
#[cfg(not(feature = "tls"))]
#[test]
fn a_build_without_tls_says_so() {
    let e = refused(cfg("https://127.0.0.1:2379", |_| {}));
    assert!(e.starts_with("ETCD-E239 ") && e.contains("https://127.0.0.1:2379"), "{}", e);
}

#[cfg(feature = "tls")]
mod served {
    use super::*;
    use crate::cluster::EtcdNode;
    use crate::etcdpb::etcdserverpb::{PutRequest, RangeRequest, kv_client::KvClient};
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity};

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    impl Dir {
        fn at(&self, f: &str) -> String {
            self.0.join(f).display().to_string()
        }
        fn pem(&self, f: &str) -> Vec<u8> {
            std::fs::read(self.0.join(f)).unwrap()
        }
        fn identity(&self, name: &str) -> Identity {
            Identity::from_pem(self.pem(&format!("{}.pem", name)), self.pem(&format!("{}.key", name)))
        }
    }

    fn openssl(dir: &Path, args: &[&str]) -> bool {
        std::process::Command::new("openssl").args(args).current_dir(dir)
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// Two CAs, `peers` and `clients`, each with a certificate of its own for localhost and 127.0.0.1:
    /// `node` and `user`. None without the openssl tool: the test says so and passes
    fn certs(name: &str) -> Option<Dir> {
        let dir = Dir(std::env::temp_dir().join(format!("etcds-tls-{}-{}", name, std::process::id())));
        std::fs::create_dir_all(&dir.0).unwrap();
        std::fs::write(dir.0.join("san.cnf"), "subjectAltName=DNS:localhost,IP:127.0.0.1\n").unwrap();
        let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
        let made = [("peers", "node"), ("clients", "user")].iter().all(|(ca, leaf)| {
            let f = |n: &str, ext: &str| format!("{}.{}", n, ext);
            openssl(&dir.0, &[&["req", "-x509"], &ec[..], &["-keyout", &f(ca, "key"), "-out", &f(ca, "pem"), "-days", "2", "-subj", &format!("/CN={}", ca)]].concat())
                && openssl(&dir.0, &[&["req"], &ec[..], &["-keyout", &f(leaf, "key"), "-out", &f(leaf, "csr"), "-subj", &format!("/CN={}", leaf)]].concat())
                && openssl(&dir.0, &["x509", "-req", "-in", &f(leaf, "csr"), "-CA", &f(ca, "pem"), "-CAkey", &f(ca, "key"), "-CAcreateserial",
                    "-out", &f(leaf, "pem"), "-days", "2", "-extfile", "san.cnf"])
        });
        if !made {
            eprintln!("no openssl tool: not run");
        }
        made.then_some(dir)
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    /// A node serving TLS on a free port, `f` its other settings, and its url
    async fn node(dir: &Dir, f: impl FnOnce(&mut EtcdConfig)) -> (EtcdNode, String) {
        let url = format!("https://127.0.0.1:{}", free_port());
        let c = cfg(&url, |c| {
            c.cert_file = dir.at("node.pem");
            c.key_file = dir.at("node.key");
            f(c);
        });
        let n = EtcdNode::init(c, slog::Logger::root(slog::Discard, slog::o!()), #[cfg(feature = "tracer")] None).await.unwrap();
        n.serve().await.unwrap();
        (n, url)
    }

    async fn client(url: &str, ca: Vec<u8>, show: Option<Identity>) -> Result<KvClient<Channel>, String> {
        let mut tls = ClientTlsConfig::new().ca_certificate(Certificate::from_pem(ca));
        if let Some(i) = show {
            tls = tls.identity(i);
        }
        let e = Endpoint::from_shared(url.to_string()).unwrap().tls_config(tls).unwrap();
        let mut last = String::new();
        for _ in 0..40 {
            match e.connect().await {
                Ok(c) => return Ok(KvClient::new(c)),
                Err(e) => last = why(&e),
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err(last)
    }

    fn put(k: &str, v: &str) -> PutRequest {
        PutRequest { key: k.into(), value: v.into(), ..Default::default() }
    }

    /// `put` as a call that names a peer
    fn as_peer(k: &str) -> tonic::Request<PutRequest> {
        let mut r = tonic::Request::new(put(k, "v"));
        r.metadata_mut().insert(crate::etcdpb::XPEER, "555".parse().unwrap());
        r
    }

    /// [tls] an https:// port answers TLS by its certificate - and nothing else: not plain text, not a
    /// client that trusts another CA
    #[tokio::test]
    async fn an_https_port_serves_tls_and_nothing_else() {
        let Some(d) = certs("serves") else { return };
        let (n, url) = node(&d, |_| {}).await;
        let mut kv = client(&url, d.pem("peers.pem"), None).await.unwrap();
        kv.put(put("/a", "1")).await.unwrap();
        assert_eq!(n.kv_get(b"/a").await.as_deref(), Some(&b"1"[..]));
        let e = client(&url, d.pem("clients.pem"), None).await.unwrap_err();
        assert!(e.contains("certificate"), "another CA: {}", e);
        let plain = async { KvClient::connect(url.replace("https", "http")).await.ok()?.put(put("/b", "2")).await.ok() };
        assert!(plain.await.is_none(), "plain text on a TLS port");
        assert!(n.kv_get(b"/b").await.is_none());
        // no peer CA: x-peer is as it was, the token's matter
        kv.put(as_peer("/c")).await.unwrap();
    }

    /// [tls] trusted_ca_file asks every caller for a certificate, whatever client_cert_auth says
    #[tokio::test]
    async fn a_trusted_ca_asks_every_client() {
        let Some(d) = certs("clients") else { return };
        let (_n, url) = node(&d, |c| c.trusted_ca_file = d.at("clients.pem")).await;
        let mut kv = client(&url, d.pem("peers.pem"), Some(d.identity("user"))).await.unwrap();
        kv.put(put("/a", "1")).await.unwrap();
        for show in [None, Some(d.identity("node"))] {
            let refused = match client(&url, d.pem("peers.pem"), show).await {
                Err(_) => true,
                Ok(mut kv) => kv.put(put("/b", "2")).await.is_err(),
            };
            assert!(refused, "no certificate of clients.pem");
        }
    }

    /// [tls] with a CA of the peers' own, a call naming a peer needs its certificate: none, or a client's, makes no peer
    #[tokio::test]
    async fn a_peers_call_needs_a_peers_certificate() {
        let Some(d) = certs("gate") else { return };
        let ca = d.pem("peers.pem");
        // the peers' CA alone: a client shows nothing, a peer its certificate
        let (_a, url) = node(&d, |c| c.peer_trusted_ca_file = d.at("peers.pem")).await;
        let mut plain = client(&url, ca.clone(), None).await.unwrap();
        plain.put(put("/a", "1")).await.unwrap();
        let e = plain.put(as_peer("/b")).await.unwrap_err();
        assert!(e.code() == tonic::Code::Unauthenticated && e.message().starts_with("ETCD-E243 "), "{}", e);
        client(&url, ca.clone(), Some(d.identity("node"))).await.unwrap().put(as_peer("/b")).await.unwrap();
        // two CAs
        let (_b, url) = node(&d, |c| {
            c.trusted_ca_file = d.at("clients.pem");
            c.peer_trusted_ca_file = d.at("peers.pem");
        }).await;
        let mut user = client(&url, ca.clone(), Some(d.identity("user"))).await.unwrap();
        user.put(put("/a", "1")).await.unwrap();
        let e = user.put(as_peer("/b")).await.unwrap_err();
        assert!(e.code() == tonic::Code::Unauthenticated && e.message().starts_with("ETCD-E243 "), "a client's: {}", e);
        client(&url, ca, Some(d.identity("node"))).await.unwrap().put(as_peer("/b")).await.unwrap();
    }

    /// [tls] two nodes over https://, each checking the other: a write reaches the other, both ways
    #[tokio::test]
    async fn two_nodes_peer_over_tls() {
        let Some(d) = certs("peers") else { return };
        let both = |c: &mut EtcdConfig| {
            c.peer_trusted_ca_file = d.at("peers.pem");
            c.peer_client_cert_auth = true;
            c.peer_token = "together".into();
        };
        let (a, a_url) = node(&d, both).await;
        client(&a_url, d.pem("peers.pem"), None).await.unwrap();
        let (b, b_url) = node(&d, |c| {
            both(c);
            c.initial_advertise_peer_urls = a_url.clone();
        }).await;
        let mut on_a = client(&a_url, d.pem("peers.pem"), None).await.unwrap();
        let mut on_b = client(&b_url, d.pem("peers.pem"), None).await.unwrap();
        // a learns of b by its announce, and dials it once it serves
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        for (kv, key, other) in [(&mut on_b, "/from-b", &a), (&mut on_a, "/from-a", &b)] {
            loop {
                kv.put(put(key, "v")).await.unwrap();
                if other.kv_get(key.as_bytes()).await.is_some() {
                    break;
                }
                assert!(tokio::time::Instant::now() < deadline, "{} reached no peer", key);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        let got = on_a.range(RangeRequest { key: "/from-b".into(), ..Default::default() }).await.unwrap().into_inner();
        assert_eq!(got.kvs[0].value, b"v");
    }

    /// [tls] a file that is missing, holds no certificate, or a key of another certificate: named, before the port opens
    #[tokio::test]
    async fn a_bad_file_is_named_at_the_start() {
        let Some(d) = certs("files") else { return };
        let on = |f: &dyn Fn(&mut EtcdConfig)| cfg("https://127.0.0.1:0", |c| {
            c.cert_file = d.at("node.pem");
            c.key_file = d.at("node.key");
            f(c);
        });
        type Set<'a> = &'a dyn Fn(&mut EtcdConfig);
        let bad: [(&str, &str, Set); 6] = [
            ("ETCD-E240", "key_file", &|c| c.key_file.clear()),
            ("ETCD-E240", "cert_file", &|c| c.cert_file.clear()),
            ("ETCD-E241", "none.pem", &|c| c.cert_file = d.at("none.pem")),
            ("ETCD-E241", "trusted_ca_file", &|c| c.trusted_ca_file = d.at("node.key")),
            ("ETCD-E242", "client_cert_auth", &|c| c.client_cert_auth = true),
            ("ETCD-E242", "peer_client_cert_auth", &|c| c.peer_client_cert_auth = true),
        ];
        for (code, name, set) in bad {
            let e = refused(on(set));
            assert!(e.starts_with(code) && e.contains(name), "{} {}: {}", code, name, e);
        }
        let n = EtcdNode::init(on(&|c| c.key_file = d.at("user.key")), slog::Logger::root(slog::Discard, slog::o!()),
            #[cfg(feature = "tracer")] None).await.unwrap();
        let e = n.serve().await.unwrap_err();
        assert!(e.starts_with("ETCD-E244 "), "another certificate's key: {}", e);
    }

    /// [tls] an https:// peer and no CA to check it by is an error at the start, and of a url announced later
    #[test]
    fn an_https_peer_needs_a_ca() {
        let with = |f: &dyn Fn(&mut EtcdConfig)| PeerTls::of(&cfg("http://127.0.0.1:1", |c| {
            c.initial_advertise_peer_urls = "http://127.0.0.1:1,https://b:2379".into();
            f(c);
        }));
        let e = with(&|_| {}).err().expect("refused");
        assert!(e.starts_with("ETCD-E242 ") && e.contains("https://b:2379") && e.contains("peer_trusted_ca_file"), "{}", e);
        let Some(d) = certs("dial") else { return };
        let e = with(&|c| {
            c.peer_trusted_ca_file = d.at("peers.pem");
            c.peer_cert_file = d.at("node.pem");
        }).err().expect("a certificate and no key");
        assert!(e.starts_with("ETCD-E240 ") && e.contains("peer_key_file"), "{}", e);
        let tls = with(&|c| c.trusted_ca_file = d.at("peers.pem")).unwrap();
        assert!(tls.endpoint("https://b:2379").is_ok() && tls.endpoint("http://b:2379").is_ok());
        assert!(tls.endpoint("not a url").is_err());
        let e = PeerTls::default().endpoint("https://b:2379").unwrap_err();
        assert!(e.starts_with("ETCD-E242 "), "{}", e);
        assert!(PeerTls::default().endpoint("http://b:2379").is_ok());
    }
}
