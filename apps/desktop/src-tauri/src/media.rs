//! Serve authorized playback files through per-process loopback capabilities.
//! This also lets the video element read the microphone-only MP4 view.
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use vsm_video::mp4_tracks::MicrophoneView;

const MAX_FILES: usize = 64;
const MAX_CLIENTS: usize = 4;
const MAX_HEADERS: usize = 8192;

#[derive(Default)]
pub struct Media {
    server: Mutex<Option<Server>>,
}
impl Media {
    #[cfg(any(test, target_os = "linux"))]
    pub fn source(&self, path: &Path) -> Result<String> {
        self.register(Resource::open(path, false)?)
    }

    pub fn video_source(&self, path: &Path) -> Result<Option<String>> {
        let resource = Resource::open(path, true)?;
        if cfg!(target_os = "linux") || resource.view.hides_tracks() {
            return self.register(resource).map(Some);
        }
        Ok(None)
    }

    fn register(&self, resource: Resource) -> Result<String> {
        let mut server = self.server.lock().unwrap();
        if server.is_none() {
            *server = Some(Server::start()?);
        }
        server.as_mut().unwrap().register(resource)
    }
}
struct Resource {
    file: Mutex<File>,
    length: u64,
    mime: &'static str,
    view: MicrophoneView,
}
impl Resource {
    fn open(path: &Path, microphone: bool) -> Result<Self> {
        let mime = match path.extension().and_then(|ext| ext.to_str()) {
            Some("wav") => "audio/wav",
            Some("mp4") => "video/mp4",
            Some("m4a") => "audio/mp4",
            _ => anyhow::bail!("Unsupported playback file type"),
        };
        let mut file = File::open(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() > 0,
            "Playback file is empty or not a regular file"
        );
        let view = if microphone {
            MicrophoneView::from_file(&mut file).unwrap_or_default()
        } else {
            MicrophoneView::default()
        };
        Ok(Self {
            file: Mutex::new(file),
            length: metadata.len(),
            mime,
            view,
        })
    }
}
struct Shared {
    resources: Mutex<BTreeMap<u64, Arc<Resource>>>,
    prefix: String,
    host: String,
    stop: AtomicBool,
    clients: AtomicUsize,
}
struct Server {
    shared: Arc<Shared>,
    next: u64,
    worker: Option<JoinHandle<()>>,
}
impl Server {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let nonce: String = random_nonce()?
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let shared = Arc::new(Shared {
            resources: Mutex::new(BTreeMap::new()),
            prefix: format!("/vsm-media/{nonce}/"),
            host: address.to_string(),
            stop: AtomicBool::new(false),
            clients: AtomicUsize::new(0),
        });
        let state = shared.clone();
        let worker = thread::Builder::new()
            .name("vsm-media-listener".into())
            .spawn(move || {
                let mut clients: Vec<JoinHandle<()>> = Vec::new();
                while !state.stop.load(Ordering::Acquire) {
                    clients.retain(|worker| !worker.is_finished());
                    match listener.accept() {
                        Ok((stream, peer)) => {
                            if !peer.ip().is_loopback() {
                                continue;
                            }
                            if state
                                .clients
                                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                                    (count < MAX_CLIENTS).then_some(count + 1)
                                })
                                .is_err()
                            {
                                continue;
                            }
                            struct Client(Arc<Shared>);
                            impl Drop for Client {
                                fn drop(&mut self) {
                                    self.0.clients.fetch_sub(1, Ordering::AcqRel);
                                }
                            }
                            let guard = Client(state.clone());
                            if let Ok(worker) = thread::Builder::new()
                                .name("vsm-media-read".into())
                                .spawn(move || {
                                    let guard = guard;
                                    let _ = serve(stream, &guard.0);
                                })
                            {
                                clients.push(worker);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10))
                        }
                        Err(_) => break,
                    }
                }
                for client in clients {
                    let _ = client.join();
                }
            })?;
        Ok(Self {
            shared,
            next: 0,
            worker: Some(worker),
        })
    }
    fn register(&mut self, resource: Resource) -> Result<String> {
        self.next = self
            .next
            .checked_add(1)
            .context("Playback capability limit")?;
        let mut resources = self.shared.resources.lock().unwrap();
        resources.insert(self.next, Arc::new(resource));
        while resources.len() > MAX_FILES {
            resources.pop_first();
        }
        Ok(format!(
            "http://{}{}{}",
            self.shared.host, self.shared.prefix, self.next
        ))
    }
}

fn random_nonce() -> Result<[u8; 32]> {
    let mut nonce = [0; 32];
    #[cfg(target_os = "linux")]
    File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(
                handle: *mut std::ffi::c_void,
                buffer: *mut u8,
                len: u32,
                flags: u32,
            ) -> i32;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                nonce.as_mut_ptr(),
                nonce.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        ensure!(
            status >= 0,
            "Cannot generate a playback capability: {status:#x}"
        );
    }
    Ok(nonce)
}
impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn range(value: Option<&str>, length: u64) -> Option<(u64, u64)> {
    if length == 0 {
        return None;
    }
    let Some(value) = value else {
        return Some((0, length - 1));
    };
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let count: u64 = end.parse().ok()?;
        return (count > 0).then(|| (length.saturating_sub(count), length - 1));
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        length - 1
    } else {
        end.parse::<u64>().ok()?.min(length - 1)
    };
    (start < length && end >= start).then_some((start, end))
}
fn allowed_origin(origin: &str) -> bool {
    matches!(
        origin,
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    )
}
fn headers(
    stream: &mut TcpStream,
    status: &str,
    extra: &str,
    origin: Option<&str>,
) -> std::io::Result<()> {
    let cors = origin
        .map(|origin| format!("Access-Control-Allow-Origin: {origin}\r\nVary: Origin\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{cors}{extra}\r\n"
    )
}
fn serve(mut stream: TcpStream, state: &Shared) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut request = Vec::new();
    let mut buffer = [0u8; 1024];
    let header_end = loop {
        ensure!(
            !state.stop.load(Ordering::Acquire) && Instant::now() < deadline,
            "Media request timed out"
        );
        let count = stream.read(&mut buffer)?;
        ensure!(count > 0, "Media connection closed");
        request.extend_from_slice(&buffer[..count]);
        if request.len() > MAX_HEADERS {
            headers(
                &mut stream,
                "431 Request Header Fields Too Large",
                "Content-Length: 0\r\n",
                None,
            )?;
            return Ok(());
        }
        if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            break end;
        }
    };
    let request = std::str::from_utf8(&request[..header_end])?;
    let mut lines = request.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split_ascii_whitespace();
    let method = first.next().unwrap_or_default();
    let path = first.next().unwrap_or_default();
    let mut host = None;
    let mut origin = None;
    let mut requested = None;
    for line in lines {
        let (key, value) = line.split_once(':').context("Invalid media header")?;
        let value = value.trim();
        if key.eq_ignore_ascii_case("host") {
            ensure!(host.is_none(), "Duplicate host");
            host = Some(value);
        }
        if key.eq_ignore_ascii_case("origin") {
            ensure!(origin.is_none(), "Duplicate origin");
            origin = Some(value);
        }
        if key.eq_ignore_ascii_case("range") {
            ensure!(requested.is_none(), "Duplicate range");
            requested = Some(value);
        }
    }
    if host != Some(state.host.as_str()) || origin.is_some_and(|origin| !allowed_origin(origin)) {
        headers(&mut stream, "403 Forbidden", "Content-Length: 0\r\n", None)?;
        return Ok(());
    }
    let resource = path
        .strip_prefix(&state.prefix)
        .and_then(|id| id.parse::<u64>().ok())
        .and_then(|id| state.resources.lock().unwrap().get(&id).cloned());
    let Some(resource) = resource else {
        headers(
            &mut stream,
            "404 Not Found",
            "Content-Length: 0\r\n",
            origin,
        )?;
        return Ok(());
    };
    if method == "OPTIONS" {
        headers(
            &mut stream,
            "204 No Content",
            "Content-Length: 0\r\nAccess-Control-Allow-Methods: GET, HEAD\r\nAccess-Control-Allow-Headers: Range\r\n",
            origin,
        )?;
        return Ok(());
    }
    if !matches!(method, "GET" | "HEAD") {
        headers(
            &mut stream,
            "405 Method Not Allowed",
            "Content-Length: 0\r\nAllow: GET, HEAD, OPTIONS\r\n",
            origin,
        )?;
        return Ok(());
    }
    let Some((start, end)) = range(requested, resource.length) else {
        headers(
            &mut stream,
            "416 Range Not Satisfiable",
            &format!(
                "Content-Length: 0\r\nContent-Range: bytes */{}\r\n",
                resource.length
            ),
            origin,
        )?;
        return Ok(());
    };
    let mut extra = format!(
        "Content-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nAccess-Control-Expose-Headers: Content-Range, Accept-Ranges\r\n",
        resource.mime,
        end - start + 1
    );
    if requested.is_some() {
        extra += &format!("Content-Range: bytes {start}-{end}/{}\r\n", resource.length);
    }
    headers(
        &mut stream,
        if requested.is_some() {
            "206 Partial Content"
        } else {
            "200 OK"
        },
        &extra,
        origin,
    )?;
    if method == "HEAD" {
        return Ok(());
    }
    let mut offset = start;
    let mut buffer = [0u8; 65536];
    while offset <= end && !state.stop.load(Ordering::Acquire) {
        let amount = (end - offset + 1).min(buffer.len() as u64) as usize;
        let read = {
            let mut file = resource.file.lock().unwrap();
            file.seek(SeekFrom::Start(offset))?;
            file.read(&mut buffer[..amount])?
        };
        ensure!(read > 0, "Playback file ended early");
        resource.view.apply(offset, &mut buffer[..read]);
        let mut written = 0;
        while written < read && !state.stop.load(Ordering::Acquire) {
            match stream.write(&buffer[written..read]) {
                Ok(0) => anyhow::bail!("Media connection closed"),
                Ok(count) => written += count,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    // A paused media element may stop reading. Keep the partial
                    // write position and remain interruptible during shutdown.
                }
                Err(error) => return Err(error.into()),
            }
        }
        offset += written as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };
    struct Root(std::path::PathBuf);
    impl Root {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "vsm-media-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn request(url: &str, method: &str, extra: &str, origin: &str) -> Vec<u8> {
        let (host, path) = url
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        let mut socket = TcpStream::connect(host).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            socket,
            "{method} /{path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\n{extra}\r\n"
        )
        .unwrap();
        let mut bytes = Vec::new();
        socket.read_to_end(&mut bytes).unwrap();
        bytes
    }
    fn split(bytes: &[u8]) -> (&str, &[u8]) {
        let at = bytes
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap();
        (std::str::from_utf8(&bytes[..at]).unwrap(), &bytes[at + 4..])
    }
    #[test]
    fn byte_ranges_cover_open_suffix_clamped_and_invalid_requests() {
        for (header, expected) in [
            (None, Some((0, 9))),
            (Some("bytes=2-4"), Some((2, 4))),
            (Some("bytes=7-"), Some((7, 9))),
            (Some("bytes=-3"), Some((7, 9))),
            (Some("bytes=0-999"), Some((0, 9))),
            (Some("bytes=10-"), None),
            (Some("bytes=-0"), None),
            (Some("bytes=4-2"), None),
            (Some("bytes=0-1,4-5"), None),
        ] {
            assert_eq!(range(header, 10), expected, "{header:?}");
        }
    }
    #[test]
    fn server_checks_capabilities_origins_and_methods_and_serves_ranges() {
        let root = Root::new();
        let path = root.0.join("a.wav");
        fs::write(&path, b"0123456789").unwrap();
        let media = Media::default();
        let url = media.source(&path).unwrap();
        let bytes = request(&url, "GET", "Range: bytes=2-5\r\n", "tauri://localhost");
        let (head, body) = split(&bytes);
        assert!(head.contains("206 Partial Content"));
        assert!(head.contains("Content-Range: bytes 2-5/10"));
        assert_eq!(body, b"2345");
        let bytes = request(&url, "HEAD", "", "tauri://localhost");
        let (head, body) = split(&bytes);
        assert!(head.contains("Content-Length: 10"));
        assert!(body.is_empty());
        assert!(
            split(&request(&url, "GET", "", "https://foreign.example"))
                .0
                .contains("403 Forbidden")
        );
        assert!(
            split(&request(
                &format!("{url}../a.wav"),
                "GET",
                "",
                "tauri://localhost"
            ))
            .0
            .contains("404 Not Found")
        );
        assert!(
            split(&request(&url, "POST", "", "tauri://localhost"))
                .0
                .contains("405 Method Not Allowed")
        );
        assert!(
            split(&request(
                &url,
                "GET",
                "Range: bytes=99-\r\n",
                "tauri://localhost"
            ))
            .0
            .contains("416 Range Not Satisfiable")
        );
        assert!(
            split(&request(&url, "OPTIONS", "", "tauri://localhost"))
                .0
                .contains("204 No Content")
        );
        for _ in 0..MAX_FILES {
            media.source(&path).unwrap();
        }
        assert!(
            split(&request(&url, "GET", "", "tauri://localhost"))
                .0
                .contains("404 Not Found")
        );
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn large_file_seek_uses_64_bit_offsets_without_loading_the_file() {
        let root = Root::new();
        let path = root.0.join("large.mp4");
        let mut file = File::create(&path).unwrap();
        let length = 5u64 * 1024 * 1024 * 1024;
        file.set_len(length).unwrap();
        file.seek(SeekFrom::Start(length - 16)).unwrap();
        file.write_all(b"0123456789abcdef").unwrap();
        let media = Media::default();
        let url = media.source(&path).unwrap();
        let bytes = request(&url, "GET", "Range: bytes=-16\r\n", "tauri://localhost");
        let (head, body) = split(&bytes);
        assert!(head.contains("206 Partial Content"));
        assert_eq!(body, b"0123456789abcdef");
    }

    #[test]
    fn paused_reader_resumes_without_truncation_or_repeated_bytes() {
        let root = Root::new();
        let path = root.0.join("pause.mp4");
        let data: Vec<u8> = (0..8 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        fs::write(&path, &data).unwrap();
        let media = Media::default();
        let url = media.source(&path).unwrap();
        let (host, target) = url
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        let mut socket = TcpStream::connect(host).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(socket, "GET /{target} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        thread::sleep(Duration::from_millis(1500));
        let mut bytes = Vec::new();
        socket.read_to_end(&mut bytes).unwrap();
        assert_eq!(split(&bytes).1, data);
    }
}
