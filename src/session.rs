//! The server's side of one connection: what a test puts at the far end,
//! and what the System Tests stand up in place of a `WebDAV` server.
//!
//! Not a server. One session serves one client over a [`Store`] kept in
//! memory — collections of files, and the locks held on them — answering
//! each method with the status a real server would; PROPFIND lists each
//! file with its `getetag`, another whenever it is written with other
//! bytes, and its `getcontentlength`. Users are not checked.
//! A Location talks to a real server through [`crate::Client`].

use std::collections::BTreeMap;
use std::fmt::NumBuffer;
use std::hash::{DefaultHasher, Hasher};
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use transport::Taken;
use transport::error::Result;
use transport::socket;

use codec::xml::escape;
use net::http::{Request, Response};

/// What the session serves: collections of files, and the locks on them.
///
/// A collection is keyed by its path without the trailing slash — `/orders`
/// — and the root is the empty string. Locks are keyed by the full href.
#[derive(Clone, Debug, Default)]
pub struct Store {
    pub files: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
    pub locks: BTreeMap<String, String>,
    next_token: u64,
}

impl Store {
    /// Put `bytes` as `name` in `collection`, creating the collection.
    pub fn insert(&mut self, collection: &str, name: &str, bytes: impl Into<Vec<u8>>) {
        self.files
            .entry(collection.trim_end_matches('/').to_string())
            .or_default()
            .insert(name.to_string(), bytes.into());
    }

    /// The files in `collection`, or none where it does not exist.
    #[must_use]
    pub fn files_in(&self, collection: &str) -> Option<&BTreeMap<String, Vec<u8>>> {
        self.files.get(collection.trim_end_matches('/'))
    }
}

/// What the client did, as [`Session::next_event`] reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The client listed this collection.
    Listed(String),
    /// The client stored a file; here is the Stream.
    Put(Taken),
    /// The client fetched this href.
    Got(String),
    /// The client removed this href.
    Deleted(String),
    /// The client created this collection.
    Created(String),
    /// The client locked this href and holds this token.
    Locked(String, String),
    /// The client unlocked this href.
    Unlocked(String),
    /// The client asked something the store refused, with this status.
    Refused(String, u16),
}

/// One client's connection, served over a [`Store`].
#[derive(Debug)]
pub struct Session {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    peer: SocketAddr,
    store: Store,
}

impl Session {
    /// Accept one client on `listener` over an empty store with a root
    /// collection.
    ///
    /// # Errors
    /// Where the connection could not be accepted.
    pub fn accept(listener: &TcpListener, timeout: Option<Duration>) -> Result<Self> {
        let (stream, peer) = socket::accept_tcp(listener, timeout)?;
        let (reader, writer) = socket::split(stream)?;
        let mut store = Store::default();
        store.files.entry(String::new()).or_default();
        Ok(Self {
            reader,
            writer,
            peer,
            store,
        })
    }

    /// Serve this store instead — the way one session hands its state to
    /// the next connection.
    #[must_use]
    pub fn with_store(mut self, store: Store) -> Self {
        self.store = store;
        self
    }

    /// What the store holds now.
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The store, for the next session to carry on with.
    #[must_use]
    pub fn into_store(self) -> Store {
        self.store
    }

    /// The next file the client stores, or `None` when it closed.
    ///
    /// # Errors
    /// Where the connection broke, or nothing arrived before the timeout.
    pub fn next_put(&mut self) -> Result<Option<Taken>> {
        loop {
            match self.next_event()? {
                Some(Event::Put(arrived)) => return Ok(Some(arrived)),
                Some(_) => {}
                None => return Ok(None),
            }
        }
    }

    /// Serve until the client closes.
    ///
    /// # Errors
    /// Where the connection broke, or nothing arrived before the timeout.
    pub fn serve(&mut self) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        while let Some(event) = self.next_event()? {
            events.push(event);
        }
        Ok(events)
    }

    /// The next thing the client did, or `None` when it closed.
    ///
    /// # Errors
    /// Where the connection broke, nothing arrived before the timeout, or
    /// what arrived was not HTTP.
    pub fn next_event(&mut self) -> Result<Option<Event>> {
        let Some(request) = net::http::read_request(&mut self.reader)? else {
            return Ok(None);
        };
        let (event, response) = self.answer(request);
        let response = response.header(codec::header::CONNECTION, "keep-alive");
        net::http::write_response(&mut self.writer, &response)?;
        Ok(Some(event))
    }

    fn answer(&mut self, request: Request) -> (Event, Response) {
        let href = request.path.trim_end_matches('/').to_string();
        let (collection, name) = href.rsplit_once('/').unwrap_or(("", ""));
        let (collection, name) = (collection.to_string(), name.to_string());
        let refused = |status: u16| (Event::Refused(href.clone(), status), Response::new(status));
        match request.method.as_str() {
            "PROPFIND" => self.propfind(&href, request.header_value("Depth").unwrap_or("1")),
            // Each event takes the href where its arm ends; only a refusal,
            // which may come from any arm, copies it.
            "GET" => match self.file(&collection, &name) {
                Some(bytes) => (Event::Got(href), carrying(Response::new(200), bytes)),
                None => refused(404),
            },
            "PUT" => {
                if !self.store.files.contains_key(&collection) {
                    return refused(409);
                }
                if !self.may_write(&href, &request) {
                    return refused(423);
                }
                let existed = self.file(&collection, &name).is_some();
                let origin = format!("webdav://{}{href}", self.peer);
                let put = Taken::new(origin, request.body.clone());
                self.store.insert(&collection, &name, request.body);
                (
                    Event::Put(put),
                    Response::new(if existed { 204 } else { 201 }),
                )
            }
            "DELETE" => {
                if !self.may_write(&href, &request) {
                    return refused(423);
                }
                let files = self.store.files.get_mut(&collection);
                if files.is_some_and(|files| files.remove(&name).is_some()) {
                    self.store.locks.remove(&href);
                    (Event::Deleted(href), Response::new(204))
                } else if self.store.files.remove(&href).is_some() {
                    (Event::Deleted(href), Response::new(204))
                } else {
                    refused(404)
                }
            }
            "MKCOL" => {
                if self.store.files.contains_key(&href) {
                    return refused(405);
                }
                self.store.files.insert(href.clone(), BTreeMap::new());
                (Event::Created(href), Response::new(201))
            }
            "LOCK" => self.lock(&href, &collection, &name),
            "UNLOCK" => {
                let presented = request
                    .header_value("Lock-Token")
                    .map_or_default(|value| value.trim_matches(['<', '>']));
                match self.store.locks.get(&href) {
                    None => refused(409),
                    Some(held) if held != presented => refused(403),
                    Some(_) => {
                        self.store.locks.remove(&href);
                        (Event::Unlocked(href), Response::new(204))
                    }
                }
            }
            _ => refused(405),
        }
    }

    fn file(&self, collection: &str, name: &str) -> Option<Vec<u8>> {
        self.store.files.get(collection)?.get(name).cloned()
    }

    /// Whether `href` is unlocked, or the request carries its token in `If`.
    fn may_write(&self, href: &str, request: &Request) -> bool {
        self.store.locks.get(href).is_none_or(|token| {
            request
                .header_value("If")
                .is_some_and(|value| value.contains(&format!("<{token}>")))
        })
    }

    fn propfind(&self, href: &str, depth: &str) -> (Event, Response) {
        let mut body = String::from(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">",
        );
        if let Some(files) = self.store.files.get(href) {
            self.entry(&mut body, &format!("{href}/"), None);
            if depth != "0" {
                for (name, bytes) in files {
                    self.entry(&mut body, &format!("{href}/{name}"), Some(bytes));
                }
            }
        } else {
            let (collection, name) = href.rsplit_once('/').unwrap_or(("", ""));
            let Some(bytes) = self.file(collection, name) else {
                return (Event::Refused(href.to_string(), 404), Response::new(404));
            };
            self.entry(&mut body, href, Some(&bytes));
        }
        body.push_str("</D:multistatus>");
        let response = Response::new(207).header(
            codec::header::CONTENT_TYPE,
            "application/xml; charset=utf-8",
        );
        (
            Event::Listed(href.to_string()),
            carrying(response, body.into_bytes()),
        )
    }

    /// One `response` of a multistatus written at the end of `out`: a
    /// collection where `file` is `None`, else a file of those bytes with
    /// its `getetag` and `getcontentlength`.
    fn entry(&self, out: &mut String, href: &str, file: Option<&[u8]>) {
        out.push_str("<D:response><D:href>");
        out.push_str(&escape(href));
        out.push_str("</D:href><D:propstat><D:prop>");
        match file {
            None => out.push_str("<D:resourcetype><D:collection/></D:resourcetype>"),
            Some(bytes) => {
                out.push_str("<D:resourcetype/><D:getetag>");
                out.push_str(&escape(&etag(bytes)));
                out.push_str("</D:getetag><D:getcontentlength>");
                out.push_str(bytes.len().format_into(&mut NumBuffer::new()));
                out.push_str("</D:getcontentlength>");
            }
        }
        if let Some(token) = self.store.locks.get(href.trim_end_matches('/')) {
            out.push_str("<D:lockdiscovery>");
            active_lock(out, token);
            out.push_str("</D:lockdiscovery>");
        }
        out.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>");
    }

    fn lock(&mut self, href: &str, collection: &str, name: &str) -> (Event, Response) {
        if self.file(collection, name).is_none() {
            return (Event::Refused(href.to_string(), 404), Response::new(404));
        }
        if self.store.locks.contains_key(href) {
            return (Event::Refused(href.to_string(), 423), Response::new(423));
        }
        // A token is unique among the locks held: past 2^64 locks the count
        // wraps to one given back long since.
        self.store.next_token = self.store.next_token.wrapping_add(1);
        let token = format!("opaquelocktoken:xmip-{}", self.store.next_token);
        self.store.locks.insert(href.to_string(), token.clone());
        let mut body = String::from(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:prop xmlns:D=\"DAV:\"><D:lockdiscovery>",
        );
        active_lock(&mut body, &token);
        body.push_str("</D:lockdiscovery></D:prop>");
        let response = Response::new(200)
            .header("Lock-Token", &format!("<{token}>"))
            .header(
                codec::header::CONTENT_TYPE,
                "application/xml; charset=utf-8",
            );
        (
            Event::Locked(href.to_string(), token),
            carrying(response, body.into_bytes()),
        )
    }
}

/// `response` with `body` as its body, handed over rather than copied.
fn carrying(mut response: Response, body: Vec<u8>) -> Response {
    response.body = body;
    response
}

/// A strong entity tag for `bytes`: another whenever a file is written
/// with other bytes (RFC 9110 section 8.8.3).
fn etag(bytes: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    format!("\"{}-{:016x}\"", bytes.len(), hasher.finish())
}

/// The active lock `token` names, written at the end of `out`.
fn active_lock(out: &mut String, token: &str) {
    out.push_str(
        "<D:activelock><D:locktype><D:write/></D:locktype>\
         <D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth>\
         <D:timeout>Second-600</D:timeout><D:locktoken><D:href>",
    );
    out.push_str(&escape(token));
    out.push_str("</D:href></D:locktoken></D:activelock>");
}
