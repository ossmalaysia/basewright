//! A loopback CONNECT proxy owned by one command-line run.
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::process::Command;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{oneshot, Semaphore};
use tokio::time::timeout;

const CLAUDE_HOSTS: &[&str] = &[
    "api.anthropic.com",
    "console.anthropic.com",
    "platform.claude.com",
    "claude.ai",
    "statsig.anthropic.com",
];
const CODEX_HOSTS: &[&str] = &["api.openai.com", "auth.openai.com", "chatgpt.com"];
const HEADER_LIMIT: u64 = 8192;
const CONNECTION_LIMIT: usize = 16;
const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(600);

pub(crate) struct Proxy {
    port: u16,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl Proxy {
    pub(crate) fn start(claude: bool) -> Result<Self, String> {
        let hosts = if claude { CLAUDE_HOSTS } else { CODEX_HOSTS };
        Self::listen(hosts, 443).map_err(|e| format!("Could not start the CLI network proxy: {e}"))
    }

    fn listen(hosts: &'static [&'static str], upstream_port: u16) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = {
            let _runtime = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (stop, stopped) = oneshot::channel();
        let debug = std::env::var("RUST_LOG").is_ok_and(|directives| {
            directives.split(',').map(str::trim).any(|directive| {
                matches!(
                    directive,
                    "debug"
                        | "trace"
                        | "basewright::cli_proxy=debug"
                        | "basewright::cli_proxy=trace"
                )
            })
        });
        runtime.spawn(async move {
            let slots = Arc::new(Semaphore::new(CONNECTION_LIMIT));
            loop {
                match listener.accept().await {
                    Ok((socket, _)) => {
                        if let Ok(slot) = slots.clone().try_acquire_owned() {
                            tokio::spawn(async move {
                                let _slot = slot;
                                let _ = tunnel(socket, hosts, upstream_port, debug).await;
                            });
                        }
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        });
        let worker = thread::Builder::new()
            .name("cli-proxy".into())
            .spawn(move || {
                let _ = runtime.block_on(stopped);
                // Drop the listener and all tunnels, even if a DNS lookup is still pending.
                runtime.shutdown_background();
            })?;
        Ok(Self {
            port,
            stop: Some(stop),
            worker: Some(worker),
        })
    }

    #[cfg(test)]
    pub(crate) fn stand_in(port: u16) -> Self {
        Self { port, stop: None, worker: None }
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn configure(&self, cmd: &mut Command) {
        let url = format!("http://127.0.0.1:{}", self.port);
        for name in [
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "ALL_PROXY",
            "https_proxy",
            "http_proxy",
        ] {
            cmd.env(name, &url);
        }
        cmd.env("NO_PROXY", "localhost,127.0.0.1");
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

async fn request(
    client: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> io::Result<Option<Vec<u8>>> {
    let mut header = client.take(HEADER_LIMIT);
    let mut first = Vec::new();
    header.read_until(b'\n', &mut first).await?;
    let mut line = Vec::new();
    loop {
        line.clear();
        header.read_until(b'\n', &mut line).await?;
        if line == b"\r\n" {
            return Ok(Some(first));
        }
        if !line.ends_with(b"\r\n") {
            return Ok(None);
        }
    }
}

fn authority(line: &[u8]) -> Option<(&str, &str)> {
    let mut fields = std::str::from_utf8(line.strip_suffix(b"\r\n")?)
        .ok()?
        .split(' ');
    if fields.next()? != "CONNECT" {
        return None;
    }
    let (host, port) = fields.next()?.split_once(':')?;
    if !matches!(fields.next(), Some("HTTP/1.0" | "HTTP/1.1")) || fields.next().is_some() {
        return None;
    }
    let dns_name = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    dns_name.then_some((host, port))
}

fn allowed_host<'a>(
    (host, requested_port): (&str, &str),
    hosts: &[&'a str],
    port: u16,
) -> Option<&'a str> {
    if requested_port != port.to_string() {
        return None;
    }
    hosts
        .iter()
        .copied()
        .find(|allowed| allowed.eq_ignore_ascii_case(host))
}

async fn reply(client: &mut BufReader<TcpStream>, response: &[u8]) -> io::Result<()> {
    timeout(HEADER_TIMEOUT, client.write_all(response)).await?
}

async fn tunnel(socket: TcpStream, hosts: &[&str], port: u16, debug: bool) -> io::Result<()> {
    let mut client = BufReader::new(socket);
    let header = match timeout(HEADER_TIMEOUT, request(&mut client)).await {
        Ok(result) => result?,
        Err(_) => None,
    };
    let target = header.as_deref().and_then(authority);
    let allowed = target.and_then(|target| allowed_host(target, hosts, port));
    let Some(host) = allowed else {
        if let Some((host, _)) = target.filter(|_| debug) {
            eprintln!("DEBUG basewright::cli_proxy: refused CONNECT host {host}");
        }
        return reply(
            &mut client,
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
    };
    let Ok(Ok(mut upstream)) = timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port))).await
    else {
        return reply(
            &mut client,
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
    };
    reply(&mut client, b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    timeout(
        TUNNEL_TIMEOUT,
        tokio::io::copy_bidirectional(&mut client, &mut upstream),
    )
    .await??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;

    fn connect(port: u16) -> BufReader<TcpStream> {
        let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        BufReader::new(socket)
    }

    fn response(client: &mut BufReader<TcpStream>, request: &str) -> String {
        client.get_mut().write_all(request.as_bytes()).unwrap();
        let mut status = String::new();
        client.read_line(&mut status).unwrap();
        loop {
            let mut line = String::new();
            assert_ne!(client.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                return status;
            }
        }
    }

    #[test]
    fn request_parsing_enforces_the_header_and_authority_limits() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut client =
                &b"CONNECT API.OPENAI.COM:443 HTTP/1.1\r\nHost: api.openai.com\r\n\r\ntunnel bytes"
                    [..];
            let line = request(&mut client).await.unwrap().unwrap();
            assert_eq!(
                allowed_host(authority(&line).unwrap(), CODEX_HOSTS, 443),
                Some("api.openai.com")
            );
            assert_eq!(client, b"tunnel bytes");
            let large = format!(
                "CONNECT api.openai.com:443 HTTP/1.1\r\nX-Large: {}\r\n\r\n",
                "a".repeat(HEADER_LIMIT as usize)
            );
            assert!(request(&mut large.as_bytes()).await.unwrap().is_none());
        });
        for line in [
            &b"CONNECT api.openai.com:80 HTTP/1.1\r\n"[..],
            b"CONNECT api.openai.com.other.test:443 HTTP/1.1\r\n",
            b"CONNECT api.anthropic.com:443 HTTP/1.1\r\n",
            b"CONNECT api.openai.com@other.test:443 HTTP/1.1\r\n",
            b"GET http://api.openai.com:443/ HTTP/1.1\r\n",
        ] {
            assert!(authority(line)
                .and_then(|target| allowed_host(target, CODEX_HOSTS, 443))
                .is_none());
        }
    }

    #[test]
    fn tunnels_only_to_allowed_connect_authorities() {
        let echo = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = echo.local_addr().unwrap().port();
        let proxy = Proxy::listen(&["localhost"], port).unwrap();
        for request in [
            format!("CONNECT other.test:{port} HTTP/1.1\r\n\r\n"),
            format!("CONNECT localhost.other.test:{port} HTTP/1.1\r\n\r\n"),
            format!("GET http://localhost:{port}/ HTTP/1.1\r\n\r\n"),
            "CONNECT localhost:80 HTTP/1.1\r\n\r\n".into(),
            format!(
                "CONNECT localhost:{port} HTTP/1.1\r\nX-Large: {}\r\n\r\n",
                "a".repeat(HEADER_LIMIT as usize)
            ),
        ] {
            assert_eq!(
                response(&mut connect(proxy.port), &request),
                "HTTP/1.1 403 Forbidden\r\n"
            );
        }
        let echo = thread::spawn(move || {
            let (mut socket, _) = echo.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut bytes = [0; 4];
            socket.read_exact(&mut bytes).unwrap();
            socket.write_all(&bytes).unwrap();
            assert_eq!(socket.read(&mut bytes).unwrap(), 0);
        });
        let mut client = connect(proxy.port);
        assert_eq!(
            response(
                &mut client,
                &format!("CONNECT LOCALHOST:{port} HTTP/1.1\r\n\r\nping")
            ),
            "HTTP/1.1 200 Connection Established\r\n"
        );
        let mut bytes = [0; 4];
        client.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"ping");
        let proxy_port = proxy.port;
        drop(proxy);
        assert_eq!(client.read(&mut bytes).unwrap(), 0);
        echo.join().unwrap();
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, proxy_port)).is_err());
    }

    #[test]
    fn production_proxy_refuses_non_https_ports() {
        let proxy = Proxy::start(false).unwrap();
        let mut client = connect(proxy.port);
        assert_eq!(
            response(&mut client, "CONNECT api.openai.com:80 HTTP/1.1\r\n\r\n"),
            "HTTP/1.1 403 Forbidden\r\n"
        );
    }
}
