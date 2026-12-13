//! Loopback service authentication and per-data-directory process locking.

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

#[derive(Debug)]
pub struct InstanceLock(File);

impl InstanceLock {
    pub fn acquire(directory: &Path) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("instance.lock"))?;
        file.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::AlreadyExists,
                "ATELIER is already running for this data directory",
            ),
            TryLockError::Error(error) => error,
        })?;
        Ok(Self(file))
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Clone)]
pub struct Security {
    inner: Arc<SecurityState>,
}

struct SecurityState {
    host: String,
    origin: String,
    cookie_name: String,
    tickets: Mutex<Vec<(String, Instant)>>,
    session: String,
}

impl Security {
    pub(crate) fn session_scope(&self) -> &str {
        &self.inner.cookie_name
    }
    pub fn new(address: SocketAddr, ttl: Duration) -> io::Result<(Self, String)> {
        if address.ip() != std::net::Ipv4Addr::LOCALHOST {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an IPv4 loopback bind",
            ));
        }
        let host = address.to_string();
        let ticket = random_token()?;
        let state = SecurityState {
            origin: format!("http://{host}"),
            host,
            cookie_name: format!("atelier_{}", &random_token()?[..24]),
            tickets: Mutex::new(vec![(ticket.clone(), Instant::now() + ttl)]),
            session: random_token()?,
        };
        Ok((
            Self {
                inner: Arc::new(state),
            },
            ticket,
        ))
    }

    pub fn check_host(&self, headers: &HeaderMap) -> bool {
        header_is(headers, header::HOST, &self.inner.host)
    }

    pub fn check_origin(&self, headers: &HeaderMap) -> bool {
        header_is(headers, header::ORIGIN, &self.inner.origin)
    }

    pub fn issue_startup_ticket(&self, ttl: Duration) -> io::Result<String> {
        let ticket = random_token()?;
        let mut pending = self.inner.tickets.lock().expect("startup ticket lock");
        pending.retain(|(_, expires)| Instant::now() < *expires);
        pending.push((ticket.clone(), Instant::now() + ttl));
        Ok(ticket)
    }

    pub fn exchange(&self, submitted: &str) -> Result<String, StatusCode> {
        let mut pending = self.inner.tickets.lock().expect("startup ticket lock");
        let Some(index) = pending.iter().position(|(value, expires)| {
            Instant::now() < *expires && token_matches(value, submitted)
        }) else {
            return Err(StatusCode::UNAUTHORIZED);
        };
        pending.swap_remove(index);
        let session = &self.inner.session;
        // Host checks and a process-specific cookie name isolate different loopback ports.
        Ok(format!(
            "{}={session}; Path=/api; HttpOnly; SameSite=Strict",
            self.inner.cookie_name
        ))
    }

    fn authenticated(&self, headers: &HeaderMap) -> bool {
        let mut matching = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|line| line.split(';'))
            .filter_map(|cookie| cookie.trim().split_once('='))
            .filter(|(name, _)| *name == self.inner.cookie_name)
            .map(|(_, value)| value);
        let Some(candidate) = matching.next() else {
            return false;
        };
        matching.next().is_none() && token_matches(&self.inner.session, candidate)
    }
}

fn random_token() -> io::Result<String> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn token_matches(expected: &str, provided: &str) -> bool {
    provided.len() == expected.len() && bool::from(expected.as_bytes().ct_eq(provided.as_bytes()))
}

fn header_is(headers: &HeaderMap, name: HeaderName, expected: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    values.next().is_some_and(|value| value == expected) && values.next().is_none()
}

fn json_request(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    values
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        })
        && values.next().is_none()
}

pub async fn guard(State(security): State<Security>, request: Request, next: Next) -> Response {
    let is_api = request.uri().path() == "/api" || request.uri().path().starts_with("/api/");
    let method = request.method();
    let headers = request.headers();
    if !security.check_host(headers) {
        return failure(
            StatusCode::FORBIDDEN,
            "HOST_FORBIDDEN",
            "invalid loopback host",
        );
    }

    if is_api {
        let exchange = method == Method::POST && request.uri().path() == "/api/session/exchange";
        if !exchange && !security.authenticated(headers) {
            return failure(
                StatusCode::UNAUTHORIZED,
                "SESSION_REQUIRED",
                "local session required",
            );
        }
        let changes = !matches!(*method, Method::GET | Method::HEAD);
        let has_origin = headers.contains_key(header::ORIGIN);
        if (changes || has_origin) && !security.check_origin(headers) {
            return failure(
                StatusCode::FORBIDDEN,
                "ORIGIN_FORBIDDEN",
                "same-origin request required",
            );
        }
        if changes && !json_request(headers) {
            return failure(
                StatusCode::BAD_REQUEST,
                "INVALID_CONTENT_TYPE",
                "JSON request required",
            );
        }
    }

    let mut response = next.run(request).await;
    if is_api {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }
    response
        .headers_mut()
        .insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    response
        .headers_mut()
        .insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
    response
}

pub fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "error": { "code": code, "message": message }
        })),
    )
        .into_response()
}
