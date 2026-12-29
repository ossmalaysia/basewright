//! Basewright patch: what one client may take from the server.
//!
//! Every connection has a thread of its own. It reads the whole request, body
//! included, before the request is queued, and it writes the answer. A slow or
//! silent client so holds only its own connection, never a thread that answers
//! requests.
use std::io::{Error, ErrorKind, Read, Result as IoResult, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long a socket waits for bytes before its reader looks at the clock.
/// Windows does not promise that a socket is intact after a wait that ended, so seldom there.
pub(crate) const TICK: Duration = Duration::from_secs(if cfg!(windows) { 10 } else { 1 });
/// The largest request line and headers together.
pub(crate) const HEAD_MAX: usize = 64 * 1024;
/// Bodies up to this size don't count against `Limits::bodies`.
const SMALL_BODY: usize = 64 * 1024;
/// A transfer may be slow, but not slower than this once `Limits::stall` has passed twice.
const MIN_BYTES_PER_SECOND: u64 = 1024;
/// At most this much of a refused body is read and thrown away, so that the
/// client gets to see the answer.
const DRAIN_MAX: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Limits {
    /// Connections open at the same time. More wait until one is free.
    pub connections: usize,
    /// How long a connection may stay open between requests. When few
    /// connections are left, only a moment.
    pub idle: Duration,
    /// How long the request line and headers may take in all.
    pub head: Duration,
    /// How long a body or an answer may stand still.
    pub stall: Duration,
    /// The largest body that is read. A larger one is left unread:
    /// `body_length()` tells, or the body is one byte longer than this.
    pub body: usize,
    /// Memory for all bodies being read or answered at the same time.
    pub bodies: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            connections: 1024,
            // longer than the 90 seconds for which cloudflared keeps a connection
            idle: Duration::from_secs(120),
            head: Duration::from_secs(30),
            stall: Duration::from_secs(30),
            body: 64 * 1024 * 1024,
            bodies: 256 * 1024 * 1024,
        }
    }
}

pub(crate) fn timed_out(e: &Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

fn too_slow() -> Error {
    Error::new(ErrorKind::TimedOut, "the client is too slow")
}

/// A count with a ceiling: open connections, or bytes of bodies.
pub(crate) struct Pool {
    used: Mutex<usize>,
    freed: Condvar,
    max: usize,
}

/// A share of a `Pool`, given back when dropped.
pub(crate) struct Share {
    pool: Arc<Pool>,
    size: usize,
}

impl Pool {
    pub fn new(max: usize) -> Arc<Pool> {
        Arc::new(Pool { used: Mutex::new(0), freed: Condvar::new(), max })
    }

    pub fn share(self: &Arc<Self>) -> Share {
        Share { pool: self.clone(), size: 0 }
    }

    /// Fewer than a quarter are left.
    pub fn is_tight(&self) -> bool {
        *self.used.lock().unwrap() >= self.max - self.max / 4
    }
}

impl Share {
    /// Takes `more`, waiting up to `wait` for it.
    pub fn grow(&mut self, more: usize, wait: Duration) -> bool {
        let used = self.pool.used.lock().unwrap();
        let (mut used, _) = self.pool.freed.wait_timeout_while(used, wait, |used| *used + more > self.pool.max).unwrap();
        if *used + more > self.pool.max {
            return false;
        }
        *used += more;
        self.size += more;
        true
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        *self.pool.used.lock().unwrap() -= self.size;
        self.pool.freed.notify_all();
    }
}

/// Notices a transfer that stands still or only trickles.
struct Pace {
    stall: Duration,
    start: Instant,
    last: Instant,
    bytes: u64,
}

impl Pace {
    fn new(stall: Duration) -> Pace {
        let now = Instant::now();
        Pace { stall, start: now, last: now, bytes: 0 }
    }

    /// Counts the outcome of one read or write. `None`: nothing moved yet, try again.
    fn step(&mut self, result: IoResult<usize>) -> IoResult<Option<usize>> {
        let now = Instant::now();
        let moved = match result {
            Ok(n) => {
                self.bytes += n as u64;
                self.last = now;
                Some(n)
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => None,
            Err(e) if timed_out(&e) => None,
            Err(e) => return Err(e),
        };
        let slow = now - self.start > self.stall * 2 && self.bytes < (now - self.start).as_secs() * MIN_BYTES_PER_SECOND;
        if moved != Some(0) && (slow || now - self.last >= self.stall) {
            return Err(too_slow());
        }
        Ok(moved)
    }
}

pub(crate) struct PacedReader<R> {
    inner: R,
    pace: Pace,
}

impl<R: Read> PacedReader<R> {
    pub fn new(inner: R, stall: Duration) -> Self {
        PacedReader { inner, pace: Pace::new(stall) }
    }
}

impl<R: Read> Read for PacedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> IoResult<usize> {
        loop {
            let result = self.inner.read(buf);
            if let Some(n) = self.pace.step(result)? {
                return Ok(n);
            }
        }
    }
}

/// The writer of an answer. The pace starts with the first byte: making the
/// answer may take its time.
pub(crate) struct PacedWriter<W> {
    inner: W,
    stall: Duration,
    pace: Option<Pace>,
}

impl<W: Write> PacedWriter<W> {
    pub fn new(inner: W, stall: Duration) -> Self {
        PacedWriter { inner, stall, pace: None }
    }
}

impl<W: Write> Write for PacedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> IoResult<usize> {
        let stall = self.stall;
        let pace = self.pace.get_or_insert_with(|| Pace::new(stall));
        loop {
            // the socket itself waits for `stall`
            let result = self.inner.write(buf);
            if result.as_ref().is_err_and(timed_out) {
                return Err(too_slow());
            }
            if let Some(n) = pace.step(result)? {
                return Ok(n);
            }
        }
    }
    fn flush(&mut self) -> IoResult<()> {
        self.inner.flush()
    }
}

pub(crate) enum Body {
    /// All of it, or `Limits::body` and one byte more.
    Read(Vec<u8>, Share),
    /// No memory was free for it in time.
    Busy,
}

/// Reads a body, taking memory only for what has arrived.
pub(crate) fn read_body(reader: &mut dyn Read, expected: Option<usize>, limits: &Limits, bodies: &Arc<Pool>) -> IoResult<Body> {
    let mut share = bodies.share();
    let mut body = Vec::new();
    let mut chunk = vec![0; 16 * 1024];
    let max = limits.body.saturating_add(1);
    let mut reader = PacedReader::new(reader, limits.stall);
    while body.len() < max {
        let want = chunk.len().min(max - body.len());
        let n = match reader.read(&mut chunk[..want])? {
            0 => break,
            n => n,
        };
        if body.len() + n > SMALL_BODY {
            let start = Instant::now();
            if !share.grow(n, limits.stall) {
                return Ok(Body::Busy);
            }
            // waiting for memory is not the client's fault
            let waited = start.elapsed();
            reader.pace.start += waited;
            reader.pace.last += waited;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    if expected.is_some_and(|n| n != body.len()) {
        return Err(Error::new(ErrorKind::ConnectionAborted, "the connection was closed in the middle of the body"));
    }
    Ok(Body::Read(body, share))
}

/// Reads what is left of a refused body and throws it away. True: all of it
/// is gone, and the next request can follow.
pub(crate) fn drain(reader: &mut dyn Read, stall: Duration) -> bool {
    let mut reader = PacedReader::new(reader, stall).take(DRAIN_MAX);
    std::io::copy(&mut reader, &mut std::io::sink()).is_ok() && reader.limit() > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Response, Server};
    use std::net::TcpStream;

    fn serve(limits: Limits) -> (Arc<Server>, std::net::SocketAddr) {
        let server = Arc::new(Server::http_with_handoff("127.0.0.1:0", "/live", limits).unwrap());
        let at = server.server_addr().to_ip().unwrap();
        // one thread answers requests: anything that holds it is noticed
        let answering = server.clone();
        std::thread::spawn(move || {
            while let Ok(mut request) = answering.recv() {
                let body = request.take_body().unwrap();
                let _ = match request.url() {
                    "/large" => request.respond(Response::from_data(vec![b'x'; 32 << 20])),
                    _ => request.respond(Response::from_string(body.len().to_string())),
                };
            }
        });
        (server, at)
    }

    fn quick() -> Limits {
        Limits { stall: Duration::from_secs(2), head: Duration::from_secs(2), idle: Duration::from_secs(2), ..Limits::default() }
    }

    fn connect(at: std::net::SocketAddr) -> TcpStream {
        let c = TcpStream::connect(at).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        c
    }

    fn answer(mut c: &TcpStream) -> String {
        let mut text = Vec::new();
        let _ = c.read_to_end(&mut text);
        String::from_utf8_lossy(&text).into_owned()
    }

    /// A plain request on a new connection, and how long its answer took.
    fn ask(at: std::net::SocketAddr) -> Duration {
        let start = Instant::now();
        let mut c = connect(at);
        c.write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        assert!(answer(&c).starts_with("HTTP/1.1 200"));
        start.elapsed()
    }

    #[test]
    fn a_slow_client_does_not_hold_up_the_others() {
        let (_server, at) = serve(quick());
        let mut slow = vec![];
        for head in ["POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 5000\r\n\r\nabc", "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\n\r\nabc",
            "POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab", "GET / HTT", "GET /large HTTP/1.1\r\nHost: x\r\n\r\n", ""] {
            let mut c = connect(at);
            c.write_all(head.as_bytes()).unwrap();
            slow.push(c);
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(ask(at) < Duration::from_secs(1));
        // the first three are told, all are closed
        let told: Vec<_> = slow.iter().map(answer).collect();
        for text in &told[..4] {
            assert!(text.starts_with("HTTP/1.1 408"), "{text:?}");
        }
        assert_eq!(told[5], "");
    }

    #[test]
    fn a_refused_live_stream_is_always_told() {
        // answered at once, before the connection's thread has left
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = connect(listener.local_addr().unwrap());
        c.write_all(b"GET /live HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let socket = crate::connection::Connection::from(listener.accept().unwrap().0);
        let (read, write) = crate::util::RefinedTcpStream::new(socket, None);
        crate::client::ClientConnection::new(write, read, Some("/live"), quick(), Pool::new(1), Pool::new(1 << 20)).serve(|mut request| {
            assert!(request.take_handoff_socket().is_some());
            let _ = request.respond(Response::from_string("too many").with_status_code(429));
        });
        assert!(answer(&c).starts_with("HTTP/1.1 429"));
    }

    #[test]
    fn a_trickle_is_not_enough_to_stay() {
        let (_server, at) = serve(quick());
        let mut c = connect(at);
        c.write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 90000\r\n\r\n").unwrap();
        let start = Instant::now();
        while c.write_all(b"a").is_ok() && start.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    }

    #[test]
    fn a_full_server_waits_for_a_place_and_goes_on() {
        let (_server, at) = serve(Limits { connections: 8, idle: Duration::from_secs(60), ..quick() });
        let idle: Vec<_> = (0..20).map(|_| connect(at)).collect();
        // idle ones make room after a moment, although nobody closes them
        let took = ask(at);
        assert!(took < Duration::from_secs(15), "{took:?}");
        drop(idle);
        assert!(ask(at) < Duration::from_secs(5));
    }

    #[test]
    fn bodies_arrive_whole_and_the_connection_goes_on() {
        let (_server, at) = serve(Limits { body: 100_000, ..quick() });
        let mut c = connect(at);
        for n in [0usize, 1, 1024, 1025, 65_536, 100_000] {
            c.write_all(format!("POST / HTTP/1.1\r\nHost: x\r\nContent-Length: {n}\r\n\r\n").as_bytes()).unwrap();
            c.write_all(&vec![b'a'; n]).unwrap();
        }
        // one byte more than is kept: the server can tell, and the rest is thrown away
        c.write_all(b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
        for _ in 0..30 {
            c.write_all(b"2710\r\n").unwrap();
            c.write_all(&[b'a'; 10_000]).unwrap();
            c.write_all(b"\r\n").unwrap();
        }
        c.write_all(b"0\r\n\r\nPOST / HTTP/1.1\r\nHost: x\r\nConnection: close\r\nExpect: 100-continue\r\nContent-Length: 3\r\n\r\nabc").unwrap();
        let text = answer(&c);
        let bodies: Vec<_> = text.split("HTTP/1.1 200 OK").skip(1).map(|part| part.split("\r\n\r\n").nth(1).unwrap().split("HTTP").next().unwrap()).collect();
        assert_eq!(bodies, ["0", "1", "1024", "1025", "65536", "100000", "100001", "3"], "{text}");
        assert!(text.contains("100 Continue"));
    }

    #[test]
    fn a_body_that_says_it_is_huge_takes_no_memory() {
        let (_server, at) = serve(quick());
        let mut c = connect(at);
        c.write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 999999999999999\r\n\r\nabc").unwrap();
        assert!(answer(&c).starts_with("HTTP/1.1 200"));
        assert!(ask(at) < Duration::from_secs(1));
    }

    #[test]
    fn bodies_wait_for_memory_and_then_are_refused() {
        let bodies = Pool::new(100_000);
        let limits = Limits { stall: Duration::from_millis(200), ..Limits::default() };
        let read = |n: usize| read_body(&mut std::io::repeat(b'a').take(n as u64), Some(n), &limits, &bodies).unwrap();
        let Body::Read(_, held) = read(150_000) else { panic!() };
        assert!(matches!(read(150_000), Body::Busy));
        assert!(matches!(read(60_000), Body::Read(..)));
        drop(held);
        assert!(matches!(read(150_000), Body::Read(..)));
    }

    #[test]
    fn endless_headers_are_refused() {
        let (_server, at) = serve(quick());
        let mut c = connect(at);
        let _ = c.write_all(b"GET / HTTP/1.1\r\nX: ");
        let _ = c.write_all(&vec![b'a'; HEAD_MAX - 10]);
        assert!(answer(&c).starts_with("HTTP/1.1 431"));
    }
}
