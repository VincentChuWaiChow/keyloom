//! Loopback servers that fail on demand.
use std::{
    future::poll_fn,
    io::{Cursor, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

/// An address that refuses connections. Port 1 is never assigned to a parallel test.
pub fn unreachable() -> SocketAddr {
    ([127, 0, 0, 1], 1).into()
}

/// Runs `session` on its own thread for every accepted connection.
pub fn listen(session: impl Fn(TcpStream) + Send + Sync + 'static) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let session = Arc::new(session);
    thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let session = session.clone();
            thread::spawn(move || session(socket));
        }
    });
    addr
}

pub struct Request {
    /// Request line and headers. HTTP/2 requests are written as HTTP/1.1.
    pub head: String,
    pub body: Vec<u8>,
}

/// HTTP/1.1 server. `None` closes the connection after the whole request was read, which is
/// what a client sees when the server committed the request and the response was lost.
pub fn http(handler: impl FnMut(Request) -> Option<(u16, Vec<u8>)> + Send + 'static) -> SocketAddr {
    let handler = Mutex::new(handler);
    listen(move |mut socket| {
        while let Some(request) = read_request(&mut socket) {
            // The Oracle SDK rejects a response that does not echo its request id.
            let id = (request.head.lines()).find(|l| l.starts_with("x-nosql-request-id"));
            let id = id.map_or(String::new(), |l| format!("{l}\r\n"));
            let Some((status, body)) = (handler.lock().unwrap())(request) else {
                let _ = socket.shutdown(Shutdown::Both);
                return;
            };
            let length = body.len();
            let head = format!("HTTP/1.1 {status} X\r\n{id}content-length: {length}\r\n\r\n");
            if (socket.write_all(&[head.as_bytes(), &body].concat())).is_err() {
                return;
            }
        }
    })
}

/// HTTP/2 server without TLS. It reads one whole request at a time. `answer` returns false to close
/// the connection.
pub async fn http2(
    answer: impl Fn(Request, &mut Respond) -> bool + Clone + Send + 'static,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let answer = answer.clone();
            tokio::spawn(async move {
                let handshake = h2::server::Builder::new().handshake(socket);
                let mut connection = handshake.await.unwrap();
                while let Some(Ok((request, mut respond))) = connection.accept().await {
                    let (parts, mut stream) = request.into_parts();
                    let host = parts.uri.authority().unwrap();
                    let mut head = format!(
                        "{} {} X\r\nhost: {host}\r\n",
                        parts.method,
                        parts.uri.path()
                    );
                    for (name, value) in &parts.headers {
                        head += &format!("{name}: {}\r\n", value.to_str().unwrap());
                    }
                    let mut body = vec![];
                    loop {
                        // The rest of the body arrives only while the connection is polled.
                        tokio::select! {
                            data = stream.data() => match data {
                                Some(data) => {
                                    let data = data.unwrap();
                                    stream.flow_control().release_capacity(data.len()).unwrap();
                                    body.extend(data);
                                }
                                None => break,
                            },
                            _ = poll_fn(|cx| connection.poll_closed(cx)) => return,
                        }
                    }
                    if !answer(Request { head, body }, &mut respond) {
                        return;
                    }
                }
            });
        }
    });
    addr
}
pub type Respond = h2::server::SendResponse<Cursor<Vec<u8>>>;

pub fn read_request(socket: &mut TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut byte = [0];
    while !data.ends_with(b"\r\n\r\n") {
        socket.read_exact(&mut byte).ok()?;
        data.push(byte[0]);
    }
    let head = String::from_utf8(data).ok()?;
    let length = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, v)| v.trim().parse().unwrap());
    let mut body = vec![0; length];
    socket.read_exact(&mut body).ok()?;
    Some(Request { head, body })
}

/// TCP proxy for a real engine. After `lose(marker)`, the next request containing `marker`
/// reaches the engine, and its response is dropped together with the connection.
pub struct Proxy {
    pub addr: SocketAddr,
    marker: Arc<Mutex<Option<Vec<u8>>>>,
    lost: Arc<AtomicUsize>,
}
impl Proxy {
    pub fn new(engine: &'static str) -> Self {
        let marker = Arc::new(Mutex::new(None::<Vec<u8>>));
        let lost = Arc::new(AtomicUsize::new(0));
        let (m, l) = (marker.clone(), lost.clone());
        let addr = listen(move |client| {
            let engine = TcpStream::connect(engine).unwrap();
            let doomed = Arc::new(Mutex::new(false));
            let (mut from, mut to) = (client.try_clone().unwrap(), engine.try_clone().unwrap());
            let (m, d) = (m.clone(), doomed.clone());
            thread::spawn(move || {
                pump(&mut from, &mut to, |data| {
                    let mut marker = m.lock().unwrap();
                    if marker
                        .as_ref()
                        .is_some_and(|w| data.windows(w.len()).any(|x| x == &w[..]))
                    {
                        *marker = None;
                        *d.lock().unwrap() = true;
                    }
                    true
                })
            });
            let (mut from, mut to) = (engine, client);
            pump(&mut from, &mut to, |_| {
                let drop = *doomed.lock().unwrap();
                l.fetch_add(usize::from(drop), Ordering::SeqCst);
                !drop
            });
        });
        Self { addr, marker, lost }
    }
    pub fn lose(&self, marker: &str) {
        *self.marker.lock().unwrap() = Some(marker.as_bytes().to_vec());
    }
    /// Number of responses dropped so far. Check it so a test cannot pass without a fault.
    pub fn lost(&self) -> usize {
        self.lost.load(Ordering::SeqCst)
    }
}
fn pump(from: &mut TcpStream, to: &mut TcpStream, mut forward: impl FnMut(&[u8]) -> bool) {
    let mut buffer = [0; 65536];
    while let Ok(n @ 1..) = from.read(&mut buffer) {
        if !forward(&buffer[..n]) || to.write_all(&buffer[..n]).is_err() {
            break;
        }
    }
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
}
