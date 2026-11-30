use anyhow::{bail, Context, Result};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Local HTTP CONNECT proxy that pins one host to a fixed address.
///
/// reqwest has no per-request resolver override, so the sync client is pointed at
/// this loopback proxy through the standard proxy variables. TLS still runs
/// end-to-end to the original hostname (correct SNI and certificate); only the
/// TCP destination for the pinned host changes.
pub struct FixedRoute {
    stop: Arc<AtomicBool>,
    url: String,
}

impl FixedRoute {
    pub fn start(host: &str, port: u16, ip: IpAddr) -> Result<Self> {
        let listener =
            TcpListener::bind("127.0.0.1:0").context("Cannot bind the local route proxy")?;
        let local = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let target = host.to_ascii_lowercase();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        thread::spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let target = target.clone();
                        thread::spawn(move || {
                            if let Err(error) = tunnel(stream, &target, port, ip) {
                                eprintln!("trelay: route proxy: {error:#}");
                            }
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        });
        let url = format!("http://{local}");
        // SAFETY: set before the sync client builds its HTTP client. The
        // browser child is normally an existing process and does not inherit it.
        unsafe {
            std::env::set_var("HTTPS_PROXY", &url);
            std::env::set_var("HTTP_PROXY", &url);
            std::env::set_var("ALL_PROXY", &url);
            std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
            std::env::set_var("no_proxy", "127.0.0.1,localhost");
        }
        eprintln!("trelay: routing {host}:{port} to {ip} through {local}");
        Ok(Self { stop, url })
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for FixedRoute {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn tunnel(mut client: TcpStream, target: &str, port: u16, ip: IpAddr) -> Result<()> {
    client.set_read_timeout(Some(Duration::from_secs(15)))?;
    let mut head = Vec::new();
    let mut buffer = [0u8; 2048];
    loop {
        let read = client.read(&mut buffer)?;
        if read == 0 {
            bail!("client closed before CONNECT");
        }
        head.extend_from_slice(&buffer[..read]);
        if head.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if head.len() > 16 * 1024 {
            bail!("CONNECT header is too large");
        }
    }
    let text = String::from_utf8_lossy(&head);
    let request = text.lines().next().unwrap_or_default();
    eprintln!("trelay: route CONNECT {:?} ({} header bytes)", request, head.len());
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let authority = parts.next().unwrap_or_default();
    if method != "CONNECT" {
        client.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")?;
        return Ok(());
    }
    let (host, requested_port) = authority
        .rsplit_once(':')
        .context("CONNECT has no host:port")?;
    let requested_port: u16 = requested_port.parse().context("invalid CONNECT port")?;
    if requested_port != port {
        client.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")?;
        return Ok(());
    }

    let pinned = host.eq_ignore_ascii_case(target);
    let mut upstream = if pinned {
        TcpStream::connect(SocketAddr::new(ip, port))
            .with_context(|| format!("cannot connect to {ip}:{port}"))?
    } else {
        let mut last = None;
        let mut connected = None;
        for address in (host, port).to_socket_addrs()? {
            match TcpStream::connect(address) {
                Ok(stream) => {
                    connected = Some(stream);
                    break;
                }
                Err(error) => last = Some(error),
            }
        }
        connected.with_context(|| {
            format!(
                "cannot connect to {host}:{port}{}",
                last.map(|error| format!(": {error}")).unwrap_or_default()
            )
        })?
    };

    client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    client.set_read_timeout(None)?;
    upstream.set_read_timeout(None)?;

    let mut client_reader = client.try_clone()?;
    let mut upstream_writer = upstream.try_clone()?;
    let forward = thread::spawn(move || {
        let copied = std::io::copy(&mut client_reader, &mut upstream_writer);
        eprintln!("trelay: route client->server {:?}", copied);
    });
    let copied = std::io::copy(&mut upstream, &mut client);
    eprintln!("trelay: route server->client {:?}", copied);
    let _ = forward.join();
    Ok(())
}
