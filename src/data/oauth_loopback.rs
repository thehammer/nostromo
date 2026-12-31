//! The loopback half of a browser sign-in (authorization code + PKCE), shared
//! by the Google and Microsoft clients: bind a listener on loopback, make the
//! `state` and PKCE values, and wait for the browser's redirect.
//!
//! Exchanging the code is the caller's job. Nothing here logs or echoes a
//! request value, and the types that hold secrets have no `Debug`.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;
use tracing::debug;

/// Longest request head the listener reads.
const MAX_REQUEST_HEAD: usize = 8 * 1024;
/// How long one connection may take to send its request head.
const CONNECTION_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// How many ports to try for one that is free on both loopback addresses.
const PORT_ATTEMPTS: usize = 5;

/// The form of the redirect URI, as registered with the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Redirect {
    /// `http://127.0.0.1:<port>/oauth2/callback` (Google).
    Ipv4Callback,
    /// `http://localhost:<port>`, so the callback arrives at `/`. Entra ignores
    /// the port of a `localhost` redirect but matches its path.
    Localhost,
}

/// A bound listener waiting for one sign-in. Dropping it, or the future of
/// [`wait`](Self::wait), closes the port.
pub(crate) struct Loopback {
    v4: TcpListener,
    /// Only for [`Redirect::Localhost`], when the host has IPv6.
    v6: Option<TcpListener>,
    port: u16,
    path: &'static str,
    redirect_uri: String,
    state: String,
    challenge: String,
    verifier: String,
    deadline: Instant,
}

/// What the provider sent back.
pub(crate) enum Answer {
    Code(String),
    Error {
        error: String,
        description: Option<String>,
    },
}

/// The redirect that carried the right `state`. The port is already closed.
pub(crate) struct Callback {
    pub answer: Answer,
    /// The redirect URI and PKCE verifier the token exchange needs.
    pub redirect_uri: String,
    pub verifier: String,
    /// Answers the browser tab, once the caller knows how the sign-in ended.
    pub reply: Reply,
}

/// The browser tab still waiting for its page.
pub(crate) struct Reply(TcpStream);

impl Reply {
    /// `message` must be a fixed string or built from validated values.
    pub(crate) async fn send(mut self, message: &str) {
        respond(&mut self.0, 200, "OK", message).await;
    }
}

impl Loopback {
    /// Bind the listener. The sign-in must finish within `ttl`.
    pub(crate) async fn bind(redirect: Redirect, ttl: Duration) -> io::Result<Self> {
        let (v4, v6, host, path) = match redirect {
            Redirect::Ipv4Callback => (
                TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?,
                None,
                "127.0.0.1",
                "/oauth2/callback",
            ),
            Redirect::Localhost => {
                let (v4, v6) = bind_both().await?;
                (v4, v6, "localhost", "/")
            }
        };
        let port = v4.local_addr()?.port();
        let suffix = if path == "/" { "" } else { path };
        let (challenge, verifier) = oauth2::PkceCodeChallenge::new_random_sha256();
        Ok(Self {
            v4,
            v6,
            port,
            path,
            redirect_uri: format!("http://{host}:{port}{suffix}"),
            state: oauth2::CsrfToken::new_random().secret().to_owned(),
            challenge: challenge.as_str().to_owned(),
            verifier: verifier.secret().to_owned(),
            deadline: Instant::now() + ttl,
        })
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    pub(crate) fn state(&self) -> &str {
        &self.state
    }

    /// The S256 PKCE challenge for the authorization URL.
    pub(crate) fn challenge(&self) -> &str {
        &self.challenge
    }

    /// Wait for the redirect. `None` when the deadline passes first. Either way
    /// the port is closed on return.
    pub(crate) async fn wait(self) -> Option<Callback> {
        loop {
            let accepted = tokio::time::timeout_at(self.deadline, self.accept()).await;
            let mut stream = match accepted {
                Ok(Ok(stream)) => stream,
                Ok(Err(e)) => {
                    debug!("loopback accept failed: {:?}", e.kind());
                    // Back off so a persistent error (e.g. EMFILE) cannot busy-spin.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                Err(_) => return None,
            };
            if let Some(answer) = self.read_callback(&mut stream).await {
                return Some(Callback {
                    answer,
                    redirect_uri: self.redirect_uri,
                    verifier: self.verifier,
                    reply: Reply(stream),
                });
            }
        }
    }

    async fn accept(&self) -> io::Result<TcpStream> {
        let accepted = match &self.v6 {
            Some(v6) => tokio::select! {
                v4 = self.v4.accept() => v4,
                v6 = v6.accept() => v6,
            },
            None => self.v4.accept().await,
        };
        accepted.map(|(stream, _)| stream)
    }

    /// Read one request. `None` means it was not the callback: it has been
    /// answered and the wait goes on.
    async fn read_callback(&self, stream: &mut TcpStream) -> Option<Answer> {
        let Some(head) = read_request_head(stream).await else {
            respond(stream, 400, "Bad request", "Bad request.").await;
            return None;
        };
        let request_line = head.lines().next().unwrap_or("");
        let mut parts = request_line.split(' ');
        let (method, target, version) = (parts.next(), parts.next(), parts.next());
        let (Some("GET"), Some(target), Some(version)) = (method, target, version) else {
            respond(stream, 404, "Not found", "Not found.").await;
            return None;
        };
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if !version.starts_with("HTTP/1.") || path != self.path {
            respond(stream, 404, "Not found", "Not found.").await;
            return None;
        }

        let mut params: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        if params.get("state") != Some(&self.state) {
            // A stray or forged hit: refuse it and keep waiting for the real one.
            respond(
                stream,
                400,
                "Bad request",
                "This sign-in link does not match. Please use the link from Nostromo.",
            )
            .await;
            return None;
        }
        if let Some(error) = params.remove("error") {
            return Some(Answer::Error {
                error,
                description: params.remove("error_description"),
            });
        }
        let Some(code) = params.remove("code") else {
            respond(stream, 400, "Bad request", "Missing sign-in code.").await;
            return None;
        };
        Some(Answer::Code(code))
    }
}

/// The same port on `127.0.0.1` and `[::1]`, because a browser may try either
/// for `localhost`. A port someone else holds on `[::1]` is given up, so they
/// cannot receive the callback.
async fn bind_both() -> io::Result<(TcpListener, Option<TcpListener>)> {
    for _ in 0..PORT_ATTEMPTS {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        match TcpListener::bind((Ipv6Addr::LOCALHOST, v4.local_addr()?.port())).await {
            Ok(v6) => return Ok((v4, Some(v6))),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
            Err(e) if has_no_ipv6(&e) => return Ok((v4, None)),
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AddrInUse.into())
}

fn has_no_ipv6(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::AddrNotAvailable || e.raw_os_error() == Some(libc::EAFNOSUPPORT)
}

async fn read_request_head(stream: &mut TcpStream) -> Option<String> {
    let read = async {
        let mut buf = Vec::with_capacity(1024);
        let mut chunk = [0u8; 1024];
        while buf.len() < MAX_REQUEST_HEAD && !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        buf.truncate(MAX_REQUEST_HEAD);
        Some(String::from_utf8_lossy(&buf).into_owned())
    };
    tokio::time::timeout(CONNECTION_READ_TIMEOUT, read)
        .await
        .ok()
        .flatten()
}

/// Write a small static HTML page and close.
async fn respond(stream: &mut TcpStream, status: u16, status_text: &str, message: &str) {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Nostromo</title></head><body><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}
