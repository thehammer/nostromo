//! A fake APNs for the direct sender's tests: a loopback HTTP/2 server over TLS
//! (a self-signed certificate for 127.0.0.1, ALPN `h2`). A `#[path]` include:
//! `#[path = "support/fake_apns.rs"] mod fake_apns;`.
//!
//! Answers are scripted per request (a status with Apple's `reason`, a hang, or
//! a dropped connection). Each request is recorded (method, path, headers, JSON
//! body) and its JWT's ES256 signature is checked against the test key's public
//! half. Test keys are generated at run time; no key file is committed.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use nostromo::push::apns::CertDer;
use nostromo::push::apns_key::{load_key, ApnsSigningKey};
use ring::rand::SystemRandom;
use ring::signature::{
    EcdsaKeyPair, KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED,
    ECDSA_P256_SHA256_FIXED_SIGNING,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use url::Url;

pub const KEY_ID: &str = "ABC123DEFG";
pub const TEAM_ID: &str = "TEAM123456";
pub const TOPIC: &str = "com.example.nostromo";

/// A P-256 key made for the test, as a `.p8` in a private temp dir.
pub struct TestKey {
    pub dir: tempfile::TempDir,
    pub path: PathBuf,
    pub public: Vec<u8>,
}

pub fn pem_of(der: &[u8], label: &str) -> String {
    let b64 = STANDARD.encode(der);
    let lines: Vec<&str> = b64
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

pub fn write_private(path: &std::path::Path, text: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

impl TestKey {
    pub fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join(format!("AuthKey_{KEY_ID}.p8"));
        write_private(&path, &pem_of(pkcs8.as_ref(), "PRIVATE KEY"), 0o600);
        Self {
            dir,
            path,
            public: pair.public_key().as_ref().to_vec(),
        }
    }

    pub fn load(&self) -> ApnsSigningKey {
        load_key(
            &self.path,
            self.dir.path(),
            nostromo::push::apns_key::current_euid(),
        )
        .expect("test key loads")
        .with_ids(KEY_ID, TEAM_ID)
    }
}

/// A self-signed certificate for 127.0.0.1.
#[derive(Clone)]
pub struct Identity {
    pub cert: Vec<u8>,
    key: Vec<u8>,
}

impl Identity {
    pub fn new() -> Self {
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = rcgen::CertificateParams::default();
        params.subject_alt_names = vec![rcgen::SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST))];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        params.is_ca = rcgen::IsCa::ExplicitNoCa;
        let cert = params.self_signed(&pair).unwrap();
        Self {
            cert: cert.der().to_vec(),
            key: pair.serialize_der(),
        }
    }

    pub fn root(&self) -> CertDer {
        CertDer(self.cert.clone())
    }
}

#[derive(Debug, Clone)]
pub enum Answer {
    /// A status and Apple's `reason` word (none for 200).
    Status(u16, Option<&'static str>),
    /// Accept the request and never answer.
    Hang,
    /// Break the connection without answering.
    Drop,
}

pub fn ok() -> Answer {
    Answer::Status(200, None)
}

pub fn refuse(status: u16, reason: &'static str) -> Answer {
    Answer::Status(status, Some(reason))
}

#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: serde_json::Value,
    pub body_len: usize,
    /// The bearer JWT's ES256 signature verified against the test key.
    pub jwt_signature_ok: bool,
    pub jwt_header: serde_json::Value,
    pub jwt_claims: serde_json::Value,
}

impl Recorded {
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map(String::as_str).unwrap_or("")
    }

    pub fn jwt(&self) -> String {
        self.header("authorization")
            .strip_prefix("bearer ")
            .unwrap_or("")
            .to_string()
    }

    pub fn iat(&self) -> i64 {
        self.jwt_claims["iat"].as_i64().unwrap_or(-1)
    }
}

#[derive(Default)]
struct Shared {
    script: VecDeque<Answer>,
    default: Option<Answer>,
    requests: Vec<Recorded>,
}

pub struct FakeApns {
    pub addr: SocketAddr,
    shared: Arc<Mutex<Shared>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeApns {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeApns {
    /// Serve with `identity`; JWTs are verified against `public` (the test key's point).
    pub async fn start(identity: &Identity, public: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![rustls::pki_types::CertificateDer::from(
                    identity.cert.clone(),
                )],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key.clone())),
            )
            .unwrap();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let shared = Arc::new(Mutex::new(Shared::default()));
        let state = shared.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                let state = state.clone();
                let public = public.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let service = service_fn(move |req| handle(req, state.clone(), public.clone()));
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(tls), service)
                        .await;
                });
            }
        });
        Self { addr, shared, task }
    }

    pub fn url(&self) -> Url {
        Url::parse(&format!("https://127.0.0.1:{}", self.addr.port())).unwrap()
    }

    /// Queue answers, one per request; 200 once they run out.
    pub fn script(&self, answers: Vec<Answer>) {
        self.shared.lock().unwrap().script.extend(answers);
    }

    /// The answer once the script runs out (default 200).
    pub fn set_default(&self, answer: Answer) {
        self.shared.lock().unwrap().default = Some(answer);
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.shared.lock().unwrap().requests.clone()
    }

    pub fn request_count(&self) -> usize {
        self.shared.lock().unwrap().requests.len()
    }
}

#[derive(Debug)]
struct Dropped;

impl std::fmt::Display for Dropped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("connection dropped by the fake")
    }
}

impl std::error::Error for Dropped {}

async fn handle(
    req: Request<Incoming>,
    state: Arc<Mutex<Shared>>,
    public: Vec<u8>,
) -> Result<Response<Full<Bytes>>, Dropped> {
    let (parts, body) = req.into_parts();
    let bytes = body
        .collect()
        .await
        .map(|b| b.to_bytes())
        .unwrap_or_default();
    let headers: HashMap<String, String> = parts
        .headers
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let jwt = headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("bearer "))
        .unwrap_or("")
        .to_string();
    let mut segs = jwt.split('.');
    let (h, c, s) = (segs.next(), segs.next(), segs.next());
    let decode = |part: Option<&str>| {
        part.and_then(|p| URL_SAFE_NO_PAD.decode(p).ok())
            .unwrap_or_default()
    };
    let signature_ok = match (h, c, s) {
        (Some(h), Some(c), Some(_)) => UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &public)
            .verify(format!("{h}.{c}").as_bytes(), &decode(s))
            .is_ok(),
        _ => false,
    };
    let recorded = Recorded {
        method: parts.method.to_string(),
        path: parts.uri.path().to_string(),
        headers,
        body: serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        body_len: bytes.len(),
        jwt_signature_ok: signature_ok,
        jwt_header: serde_json::from_slice(&decode(h)).unwrap_or_default(),
        jwt_claims: serde_json::from_slice(&decode(c)).unwrap_or_default(),
    };
    let answer = {
        let mut st = state.lock().unwrap();
        st.requests.push(recorded);
        st.script
            .pop_front()
            .or_else(|| st.default.clone())
            .unwrap_or_else(ok)
    };
    match answer {
        Answer::Status(status, reason) => {
            let body = reason
                .map(|r| serde_json::json!({ "reason": r }).to_string())
                .unwrap_or_default();
            Ok(Response::builder()
                .status(status)
                .body(Full::new(Bytes::from(body)))
                .unwrap())
        }
        Answer::Hang => std::future::pending().await,
        Answer::Drop => Err(Dropped),
    }
}
