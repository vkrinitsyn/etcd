// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! [tls] TLS of a node that serves its own port (`EtcdNode::serve`, the binary's), by etcd's
//! settings. One port serves clients and peers, so one certificate does:
//!
//! - `https://` in `listen_client_urls` serves TLS with `cert_file` and `key_file`; without them,
//!   or with them and no `https://`, the node does not start - never plain text by surprise.
//! - `client_cert_auth` or `trusted_ca_file`: every caller shows a certificate `trusted_ca_file` signed.
//! - `peer_client_cert_auth` or `peer_trusted_ca_file`: a call that names a peer (`x-peer`) comes on
//!   a connection whose certificate `peer_trusted_ca_file` (else `trusted_ca_file`) signed. The
//!   cluster's `peer_token` is asked as before.
//! - An `https://` peer is dialled with that CA and no other, by the name in its URL, and is shown
//!   `peer_cert_file` (else `cert_file`).
//!
//! A TLS setting this server cannot follow is refused by name, not read and dropped.

use crate::cli::EtcdConfig;
use tonic::transport::Endpoint;

/// The first listen url asks for TLS: the one `serve` binds
pub(crate) fn asked(listen: &str) -> bool {
    listen.trim_start().starts_with("https://")
}

/// The settings that are given and that nothing here can follow
fn unsupported(cfg: &EtcdConfig) -> Vec<&'static str> {
    let set = |s: &str| !s.trim().is_empty();
    [
        ("client_crl_file", set(&cfg.client_crl_file)),
        ("client_cert_allowed_hostname", set(&cfg.client_cert_allowed_hostname)),
        ("auto_tls", cfg.auto_tls),
        ("peer_cert_allowed_cn", set(&cfg.peer_cert_allowed_cn)),
        ("peer_cert_allowed_hostname", set(&cfg.peer_cert_allowed_hostname)),
        ("peer_auto_tls", cfg.peer_auto_tls),
        ("peer_crl_file", set(&cfg.peer_crl_file)),
        ("cipher_suites", set(&cfg.cipher_suites)),
        // both versions are served: neither may be left out
        ("tls_min_version", !matches!(cfg.tls_min_version.trim(), "" | "TLS1.2")),
        ("tls_max_version", !matches!(cfg.tls_max_version.trim(), "" | "TLS1.3")),
    ].into_iter().filter(|(_, given)| *given).map(|(name, _)| name).collect()
}

/// The settings that ask for a TLS port
fn port_settings(cfg: &EtcdConfig) -> Vec<&'static str> {
    [
        ("cert_file", !cfg.cert_file.is_empty()),
        ("key_file", !cfg.key_file.is_empty()),
        ("client_cert_auth", cfg.client_cert_auth),
        ("trusted_ca_file", !cfg.trusted_ca_file.is_empty()),
        ("peer_client_cert_auth", cfg.peer_client_cert_auth),
    ].into_iter().filter(|(_, given)| *given).map(|(name, _)| name).collect()
}

/// What `serve` does with its port: `None` plain text, as asked; an error for settings that would
/// leave it plain, or that are not followed
pub(crate) fn server(cfg: &EtcdConfig) -> Result<Option<Port>, String> {
    let refused = unsupported(cfg);
    if !refused.is_empty() {
        return Err(tr!("tls.unsupported", names = refused.join(", ")));
    }
    if !asked(&cfg.listen_client_urls) {
        let given = port_settings(cfg);
        return if given.is_empty() { Ok(None) } else {
            Err(tr!("tls.not_https", names = given.join(", "), url = cfg.listen_client_urls))
        };
    }
    on::server(cfg).map(Some)
}

pub(crate) use on::{PeerTls, Port};

#[cfg(not(feature = "tls"))]
mod on {
    use super::*;

    /// no TLS in this build: never made
    pub(crate) enum Port {}

    pub(super) fn server(cfg: &EtcdConfig) -> Result<Port, String> {
        Err(tr!("tls.no_feature", url = cfg.listen_client_urls))
    }

    /// How this node dials its peers: as their url says, by the embedder's build
    #[derive(Clone, Default)]
    pub(crate) struct PeerTls;

    impl PeerTls {
        pub(crate) fn of(_: &EtcdConfig) -> Result<PeerTls, String> {
            Ok(PeerTls)
        }

        pub(crate) fn endpoint(&self, url: &str) -> Result<Endpoint, String> {
            url.parse::<Endpoint>().map_err(|e| e.to_string())
        }
    }
}

#[cfg(feature = "tls")]
mod on {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    use rustls::pki_types::{CertificateDer, UnixTime, pem::PemObject};
    use rustls::server::{WebPkiClientVerifier, danger::ClientCertVerifier};
    use tonic::transport::{Certificate, ClientTlsConfig, Identity, ServerTlsConfig};
    use tonic::{Request, Status};

    /// A handshake a client begins and does not end is dropped after
    const HANDSHAKE: Duration = Duration::from_secs(10);

    /// The port's TLS, and what a peer's call must show
    #[derive(Clone)]
    pub(crate) struct Port {
        pub(crate) config: ServerTlsConfig,
        gate: PeerGate,
    }

    /// Whether a call naming a peer must come with a certificate, and of which CA
    #[derive(Clone)]
    enum PeerGate {
        Open,
        /// any the handshake took: there is one CA
        Any,
        /// two CAs: a client's certificate makes no peer
        Of(Arc<dyn ClientCertVerifier>),
    }

    /// The process's TLS provider, unless one is set (the bridge's, an embedder's)
    fn provider() {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
    }

    fn read(name: &str, path: &str) -> Result<Vec<u8>, String> {
        std::fs::read(path).map_err(|e| tr!("tls.file", name = name, path = path, err = e))
    }

    /// The CA certificates of a file: at least one, else each caller would be refused with no word why
    fn ca(name: &str, path: &str) -> Result<Vec<u8>, String> {
        let pem = read(name, path)?;
        match CertificateDer::pem_slice_iter(&pem).collect::<Result<Vec<_>, _>>() {
            Ok(c) if !c.is_empty() => Ok(pem),
            Ok(_) => Err(tr!("tls.file", name = name, path = path, err = "no certificate in it")),
            Err(e) => Err(tr!("tls.file", name = name, path = path, err = format!("{:?}", e))),
        }
    }

    fn identity(cert: (&str, &str), key: (&str, &str)) -> Result<Identity, String> {
        for ((name, path), other) in [(cert, key.0), (key, cert.0)] {
            if path.is_empty() {
                return Err(tr!("tls.no_cert", name = name, other = other));
            }
        }
        Ok(Identity::from_pem(read(cert.0, cert.1)?, read(key.0, key.1)?))
    }

    /// The file a peer's certificate is checked by: `peer_trusted_ca_file`, else `trusted_ca_file`
    fn peer_ca(cfg: &EtcdConfig) -> Result<Option<Vec<u8>>, String> {
        match (cfg.peer_trusted_ca_file.as_str(), cfg.trusted_ca_file.as_str()) {
            ("", "") => Ok(None),
            ("", path) => ca("trusted_ca_file", path).map(Some),
            (path, _) => ca("peer_trusted_ca_file", path).map(Some),
        }
    }

    pub(super) fn server(cfg: &EtcdConfig) -> Result<Port, String> {
        provider();
        let mut config = ServerTlsConfig::new().timeout(HANDSHAKE)
            .identity(identity(("cert_file", &cfg.cert_file), ("key_file", &cfg.key_file))?);
        let peers = peer_ca(cfg)?;
        let clients = if cfg.trusted_ca_file.is_empty() { None } else { Some(ca("trusted_ca_file", &cfg.trusted_ca_file)?) };
        if cfg.client_cert_auth && clients.is_none() {
            return Err(tr!("tls.no_ca", what = "client_cert_auth", name = "trusted_ca_file"));
        }
        if cfg.peer_client_cert_auth && peers.is_none() {
            return Err(tr!("tls.no_ca", what = "peer_client_cert_auth", name = "peer_trusted_ca_file"));
        }
        let mut gate = PeerGate::Open;
        if let Some(peers) = peers {
            let mut roots = peers.clone();
            if cfg.peer_client_cert_auth || !cfg.peer_trusted_ca_file.is_empty() {
                gate = PeerGate::Any;
            }
            if let Some(clients) = &clients && *clients != peers {
                gate = PeerGate::Of(verifier(&peers)?);
                roots.push(b'\n');
                roots.extend(clients);
            }
            config = config.client_ca_root(Certificate::from_pem(roots)).client_auth_optional(clients.is_none());
        }
        Ok(Port { config, gate })
    }

    fn verifier(pem: &[u8]) -> Result<Arc<dyn ClientCertVerifier>, String> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add_parsable_certificates(CertificateDer::pem_slice_iter(pem).filter_map(|c| c.ok()));
        WebPkiClientVerifier::builder(roots.into()).build()
            .map_err(|e| tr!("tls.file", name = "peer_trusted_ca_file", path = "", err = e))
    }

    impl Port {
        /// A call before any service sees it: one naming a peer without the certificate asked of peers is refused
        pub(crate) fn admit(&self, call: Request<()>) -> Result<Request<()>, Status> {
            if matches!(self.gate, PeerGate::Open) || call.metadata().get(crate::etcdpb::XPEER).is_none() {
                return Ok(call);
            }
            let shown = call.peer_certs().filter(|c| !c.is_empty());
            let good = match (&self.gate, &shown) {
                (_, None) => false,
                (PeerGate::Of(ca), Some(c)) => ca.verify_client_cert(&c[0], &c[1..], UnixTime::now()).is_ok(),
                _ => true,
            };
            if good { Ok(call) } else { Err(Status::unauthenticated(tr!("tls.peer_cert"))) }
        }
    }

    /// How this node dials an `https://` peer: the CA its certificate is checked by, and what it is
    /// shown. None: no CA, and no `https://` peer is dialled
    #[derive(Clone, Default)]
    pub(crate) struct PeerTls(Option<ClientTlsConfig>);

    impl PeerTls {
        /// An `https://` peer in the settings and no CA for it: an error at the start, not a node alone
        pub(crate) fn of(cfg: &EtcdConfig) -> Result<PeerTls, String> {
            let Some(ca) = peer_ca(cfg)? else {
                return match cfg.peers().iter().find(|u| asked(u)) {
                    Some(url) => Err(tr!("tls.no_ca", what = url, name = "peer_trusted_ca_file")),
                    None => Ok(PeerTls(None)),
                };
            };
            provider();
            let mut tls = ClientTlsConfig::new().ca_certificate(Certificate::from_pem(ca));
            if !cfg.peer_cert_file.is_empty() || !cfg.peer_key_file.is_empty() {
                tls = tls.identity(identity(("peer_cert_file", &cfg.peer_cert_file), ("peer_key_file", &cfg.peer_key_file))?);
            } else if !cfg.cert_file.is_empty() {
                tls = tls.identity(identity(("cert_file", &cfg.cert_file), ("key_file", &cfg.key_file))?);
            }
            Ok(PeerTls(Some(tls)))
        }

        pub(crate) fn endpoint(&self, url: &str) -> Result<Endpoint, String> {
            let e = url.parse::<Endpoint>().map_err(|e| e.to_string())?;
            if !asked(url) {
                return Ok(e);
            }
            match &self.0 {
                Some(tls) => e.tls_config(tls.clone()).map_err(|e| crate::tls::why(&e)),
                None => Err(tr!("tls.no_ca", what = url, name = "peer_trusted_ca_file")),
            }
        }
    }
}

/// An error with the ones it came from: tonic's own text is "transport error"
#[cfg(feature = "tls")]
pub(crate) fn why(e: &dyn std::error::Error) -> String {
    let (mut s, mut at) = (e.to_string(), e.source());
    while let Some(e) = at {
        s = format!("{}: {}", s, e);
        at = e.source();
    }
    s
}

#[cfg(test)]
#[path = "tls_test.rs"]
mod tests;
