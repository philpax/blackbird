//! A mock Subsonic HTTP server.
//!
//! The server listens on a local port and answers each request with the
//! response registered for its endpoint, recording every request it receives.
//! Responses are usually Subsonic envelopes, but can also be raw HTTP
//! responses (binary data, or an error page from a proxy in front of the
//! server). Unregistered endpoints get a Subsonic error. A server can also be spawned
//! that accepts and records requests but never answers them, which keeps a
//! client's requests in flight for as long as the server lives.

use std::{
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

use crate::envelope;

/// A request received by a [`MockServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The endpoint, without the `rest/` prefix (e.g. `ping`).
    pub endpoint: String,
    /// The raw query string, without the leading `?`.
    pub query: String,
}

impl Request {
    /// Whether the query string holds the given `key=value` pair.
    fn has_param(&self, param: &str) -> bool {
        self.query.split('&').any(|p| p == param)
    }
}

/// Serves canned Subsonic responses on a background thread until dropped.
pub struct MockServer {
    base_url: String,
    address: SocketAddr,
    shared: Arc<Shared>,
    accept_thread: Option<JoinHandle<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Behaviour {
    Respond,
    NeverRespond,
}

#[derive(Default)]
struct Shared {
    routes: Mutex<Vec<Route>>,
    requests: Mutex<Vec<Request>>,
    /// Connections kept open without answering, or without answering in
    /// full. Dropping them closes the connections.
    held_connections: Mutex<Vec<TcpStream>>,
    shutting_down: AtomicBool,
}

struct Route {
    endpoint: String,
    required_param: Option<String>,
    reply: Reply,
}

#[derive(Clone)]
struct Reply {
    /// The status code and reason, e.g. `200 OK`.
    status: String,
    content_type: String,
    gzip: bool,
    body: Vec<u8>,
    /// How much of the body is sent, if the connection stalls partway.
    stalls_after: Option<usize>,
}

impl Reply {
    /// A Subsonic response with the JSON `body`, sent with `200 OK` whether
    /// the body is a success or a Subsonic error.
    fn envelope(body: String) -> Self {
        Self {
            status: "200 OK".to_string(),
            content_type: "application/json".to_string(),
            gzip: false,
            body: body.into_bytes(),
            stalls_after: None,
        }
    }
}

impl MockServer {
    /// Spawns a server that answers requests with the registered responses,
    /// and with a Subsonic error for any endpoint without one.
    pub fn spawn() -> Self {
        Self::spawn_with(Behaviour::Respond)
    }

    /// Spawns a server that accepts and records requests but never answers
    /// them, so that a client's requests stay in flight until the server is
    /// dropped.
    pub fn never_responding() -> Self {
        Self::spawn_with(Behaviour::NeverRespond)
    }

    fn spawn_with(behaviour: Behaviour) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("failed to bind a test listener");
        let address = listener.local_addr().unwrap();
        let shared = Arc::new(Shared::default());

        let accept_shared = shared.clone();
        let accept_thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if accept_shared.shutting_down.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else {
                    continue;
                };
                let shared = accept_shared.clone();
                std::thread::spawn(move || handle_connection(stream, &shared, behaviour));
            }
        });

        Self {
            base_url: format!("http://{address}"),
            address,
            shared,
            accept_thread: Some(accept_thread),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Answers requests to `endpoint` (e.g. `ping`) with a successful
    /// response carrying `fields`, a JSON fragment such as `"song":[]`. A
    /// later registration for the same endpoint takes precedence.
    pub fn respond(&self, endpoint: &str, fields: &str) {
        self.add_route(endpoint, None, fields);
    }

    /// Like [`respond`](Self::respond), but only for requests whose query
    /// string holds the `key=value` pair `param`. Requests without it fall
    /// through to earlier registrations.
    pub fn respond_when(&self, endpoint: &str, param: &str, fields: &str) {
        self.add_route(endpoint, Some(param), fields);
    }

    /// Answers requests to `endpoint` with a raw HTTP response: `status`
    /// (e.g. `404 Not Found`), `content_type`, and `body`, rather than a
    /// Subsonic envelope. A later registration for the same endpoint takes
    /// precedence.
    pub fn respond_raw(&self, endpoint: &str, status: &str, content_type: &str, body: &[u8]) {
        self.push_route(
            endpoint,
            None,
            Reply {
                status: status.to_string(),
                content_type: content_type.to_string(),
                gzip: false,
                body: body.to_vec(),
                stalls_after: None,
            },
        );
    }

    pub fn respond_gzip(&self, endpoint: &str, content_type: &str, body: &[u8]) {
        self.push_route(
            endpoint,
            None,
            Reply {
                status: "200 OK".to_string(),
                content_type: content_type.to_string(),
                gzip: true,
                body: body.to_vec(),
                stalls_after: None,
            },
        );
    }

    /// Answers requests to `endpoint` with the first `sent` bytes of `body`,
    /// announcing all of it, and then keeps the connection open without
    /// sending the rest, as a slow connection would seem to.
    pub fn respond_stalling(&self, endpoint: &str, content_type: &str, body: &[u8], sent: usize) {
        self.push_route(
            endpoint,
            None,
            Reply {
                status: "200 OK".to_string(),
                content_type: content_type.to_string(),
                gzip: false,
                body: body.to_vec(),
                stalls_after: Some(sent),
            },
        );
    }

    fn add_route(&self, endpoint: &str, required_param: Option<&str>, fields: &str) {
        self.push_route(
            endpoint,
            required_param,
            Reply::envelope(envelope::ok(fields)),
        );
    }

    fn push_route(&self, endpoint: &str, required_param: Option<&str>, reply: Reply) {
        self.shared.routes.lock().unwrap().push(Route {
            endpoint: endpoint.to_string(),
            required_param: required_param.map(str::to_string),
            reply,
        });
    }

    /// The requests received so far, in order.
    pub fn requests(&self) -> Vec<Request> {
        self.shared.requests.lock().unwrap().clone()
    }

    /// The endpoints hit so far, in order.
    pub fn hit_endpoints(&self) -> Vec<String> {
        self.shared
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.endpoint.clone())
            .collect()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.shared.shutting_down.store(true, Ordering::SeqCst);
        // The accept loop only sees the flag once `accept` returns, so wake it
        // with a connection of our own.
        let _ = TcpStream::connect(self.address);
        if let Some(accept_thread) = self.accept_thread.take() {
            let _ = accept_thread.join();
        }
        self.shared.held_connections.lock().unwrap().clear();
    }
}

fn handle_connection(mut stream: TcpStream, shared: &Shared, behaviour: Behaviour) {
    let Some((request, accepts_gzip)) = read_request(&stream) else {
        return;
    };
    shared.requests.lock().unwrap().push(request.clone());

    match behaviour {
        Behaviour::NeverRespond => {
            shared.held_connections.lock().unwrap().push(stream);
        }
        Behaviour::Respond => {
            let reply = shared
                .routes
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|route| {
                    route.endpoint == request.endpoint
                        && (!route.reply.gzip || accepts_gzip)
                        && route
                            .required_param
                            .as_deref()
                            .is_none_or(|param| request.has_param(param))
                })
                .map(|route| route.reply.clone())
                .unwrap_or_else(|| Reply::envelope(envelope::not_stubbed()));
            let head = format!(
                "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n",
                reply.status,
                reply.content_type,
                reply.body.len(),
                if reply.gzip {
                    "Content-Encoding: gzip\r\n"
                } else {
                    ""
                },
            );
            let _ = stream.write_all(head.as_bytes());
            let sent = reply.stalls_after.unwrap_or(reply.body.len());
            let _ = stream.write_all(&reply.body[..sent]);
            let _ = stream.flush();
            if reply.stalls_after.is_some() {
                shared.held_connections.lock().unwrap().push(stream);
            }
        }
    }
}

/// Reads a request's line and headers. Client requests look like
/// `GET /rest/<endpoint>?<query> HTTP/1.1`.
fn read_request(stream: &TcpStream) -> Option<(Request, bool)> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    let path = request_line.split_whitespace().nth(1)?;
    let path = path.trim_start_matches('/');
    let path = path.strip_prefix("rest/").unwrap_or(path);
    let (endpoint, query) = path.split_once('?').unwrap_or((path, ""));
    let request = Request {
        endpoint: endpoint.to_string(),
        query: query.to_string(),
    };

    // Drain the headers, so that the client doesn't see a reset connection
    // before it reads the response.
    let mut accepts_gzip = false;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("accept-encoding")
        {
            accepts_gzip |= value
                .split(',')
                .any(|v| v.trim().eq_ignore_ascii_case("gzip"));
        }
    }
    Some((request, accepts_gzip))
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    /// Sends a bare HTTP request for `path` and returns the response body.
    fn get(server: &MockServer, path: &str) -> String {
        let mut stream = TcpStream::connect(server.address).unwrap();
        write!(stream, "GET /rest/{path} HTTP/1.1\r\nHost: test\r\n\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        body.to_string()
    }

    #[test]
    fn requests_get_the_latest_matching_registration() {
        let server = MockServer::spawn();
        server.respond("search3", r#""page":"any""#);
        server.respond_when("search3", "songOffset=0", r#""page":"first""#);

        assert_eq!(
            get(&server, "search3?songCount=1&songOffset=0"),
            envelope::ok(r#""page":"first""#)
        );
        assert_eq!(
            get(&server, "search3?songOffset=10"),
            envelope::ok(r#""page":"any""#)
        );

        server.respond("search3", r#""page":"replaced""#);
        assert_eq!(
            get(&server, "search3?songOffset=0"),
            envelope::ok(r#""page":"replaced""#)
        );
    }

    #[test]
    fn unregistered_endpoints_get_an_error_and_every_request_is_recorded() {
        let server = MockServer::spawn();
        server.respond("ping", "");

        assert_eq!(get(&server, "getSong?id=1"), envelope::not_stubbed());
        assert_eq!(get(&server, "ping"), envelope::ok(""));
        assert_eq!(
            server.requests(),
            [
                Request {
                    endpoint: "getSong".to_string(),
                    query: "id=1".to_string(),
                },
                Request {
                    endpoint: "ping".to_string(),
                    query: String::new(),
                },
            ]
        );
    }
}
