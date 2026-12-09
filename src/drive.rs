//! Shows a bucket, or a folder in it, as a drive. A small WebDAV server on this computer serves it, and the
//! system's own WebDAV client mounts it: a drive letter on Windows, a volume in Finder, a place in Files on
//! Linux. Nothing has to be installed.
//!
//! The server listens on 127.0.0.1 only, answers only under a random path, and only to requests addressed
//! to 127.0.0.1 or localhost (so a web page cannot reach it by DNS rebinding). The random path is passed to
//! the system's mount command, and Linux lets any local user read other users' command lines, so there the
//! server also checks that each connection comes from a process of the same user, and drops the rest.

use crate::s3::{Progress, R, S3};
use bytes::{Buf, Bytes};
use dav_server::davpath::DavPath;
use dav_server::fakels::FakeLs;
use dav_server::fs::{DavDirEntry, DavFile, DavFileSystem, DavMetaData, FsError, FsFuture, FsResult, FsStream, OpenOptions, ReadDirMeta};
use dav_server::{DavHandler, body::Body};
use futures_util::FutureExt;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io::SeekFrom;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;

/// File managers ask about every file right after listing its folder: answers from a listing are reused this long.
const FRESH: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
struct Meta {
    len: u64,
    /// Seconds since 1970.
    modified: i64,
    dir: bool,
}

impl DavMetaData for Meta {
    fn len(&self) -> u64 {
        self.len
    }
    fn modified(&self) -> FsResult<SystemTime> {
        Ok(UNIX_EPOCH + Duration::from_secs(self.modified.max(0) as u64))
    }
    fn is_dir(&self) -> bool {
        self.dir
    }
    fn is_symlink(&self) -> bool {
        false
    }
}

struct Item {
    name: String,
    meta: Meta,
}

impl DavDirEntry for Item {
    fn name(&self) -> Vec<u8> {
        self.name.as_bytes().to_vec()
    }
    fn metadata(&self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        let meta = self.meta.clone();
        async move { Ok(Box::new(meta) as Box<dyn DavMetaData>) }.boxed()
    }
}

/// A bucket folder as a file system. Folders are key prefixes, as everywhere in S3.
#[derive(Clone)]
struct S3Fs {
    s3: Arc<S3>,
    bucket: String,
    /// The folder at the drive's root: "" for the whole bucket, else "some/folder/".
    root: String,
    /// When the drive was mapped: the date folders show, as S3 keeps none for them.
    since: i64,
    cache: Arc<Mutex<HashMap<String, (Meta, Instant)>>>,
}

fn failed(what: &str, e: String) -> FsError {
    eprintln!("drive: {what}: {e}");
    FsError::GeneralFailure
}

impl S3Fs {
    /// The key for a path, without a trailing slash ("" for the bucket root).
    fn key(&self, path: &DavPath) -> String {
        let rel = String::from_utf8_lossy(path.as_bytes());
        format!("{}{}", self.root, rel.trim_start_matches('/')).trim_end_matches('/').to_owned()
    }

    fn folder(&self) -> Meta {
        Meta { len: 0, modified: self.since, dir: true }
    }

    fn remember(&self, key: &str, meta: Meta) {
        self.cache.lock().unwrap().insert(key.to_owned(), (meta, Instant::now()));
    }

    fn forget(&self, key: &str) {
        self.cache.lock().unwrap().remove(key);
    }

    async fn lookup(&self, key: &str) -> FsResult<Meta> {
        // The drive's own root: the bucket, or the folder it shows.
        if key.len() <= self.root.trim_end_matches('/').len() {
            return Ok(self.folder());
        }
        if let Some((meta, at)) = self.cache.lock().unwrap().get(key)
            && at.elapsed() < FRESH
        {
            return Ok(meta.clone());
        }
        let meta = match self.s3.stat(&self.bucket, key).await.map_err(|e| failed("stat", e))? {
            Some((len, modified)) => Meta { len, modified, dir: false },
            None if self.s3.has_prefix(&self.bucket, &format!("{key}/")).await.map_err(|e| failed("list", e))? => self.folder(),
            None => return Err(FsError::NotFound),
        };
        self.remember(key, meta.clone());
        Ok(meta)
    }

    /// Every object under a folder key ("" for the root), recursively.
    async fn everything_in(&self, key: &str) -> FsResult<Vec<String>> {
        let prefix = if key.is_empty() { String::new() } else { format!("{key}/") };
        let all = self.s3.list_all(&self.bucket, &prefix).await.map_err(|e| failed("list", e))?;
        Ok(all.into_iter().map(|e| e.key).collect())
    }
}

impl DavFileSystem for S3Fs {
    fn open<'a>(&'a self, path: &'a DavPath, options: OpenOptions) -> FsFuture<'a, Box<dyn DavFile>> {
        async move {
            let key = self.key(path);
            if options.write {
                if options.create_new && self.lookup(&key).await.is_ok() {
                    return Err(FsError::Exists);
                }
                // Written to a temporary file, and uploaded when the client is done with it.
                static NEXT: AtomicU64 = AtomicU64::new(0);
                let temp = std::env::temp_dir().join(format!("s3fm-drive-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed)));
                let file = tokio::fs::File::create(&temp).await.map_err(|e| failed("temp file", e.to_string()))?;
                let meta = Meta { len: 0, modified: now(), dir: false };
                return Ok(Box::new(S3File { fs: self.clone(), key, meta, pos: 0, reading: None, writing: Some((temp, file)) })
                    as Box<dyn DavFile>);
            }
            let meta = self.lookup(&key).await?;
            if meta.dir {
                return Err(FsError::Forbidden);
            }
            Ok(Box::new(S3File { fs: self.clone(), key, meta, pos: 0, reading: None, writing: None }) as Box<dyn DavFile>)
        }
        .boxed()
    }

    fn read_dir<'a>(&'a self, path: &'a DavPath, _meta: ReadDirMeta) -> FsFuture<'a, FsStream<Box<dyn DavDirEntry>>> {
        async move {
            let key = self.key(path);
            let prefix = if key.is_empty() { String::new() } else { format!("{key}/") };
            let (mut items, mut token) = (Vec::new(), None);
            loop {
                let (page, next) = self.s3.list_page(&self.bucket, &prefix, true, token).await.map_err(|e| failed("list", e))?;
                for entry in page {
                    let name = entry.key[prefix.len()..].trim_end_matches('/').to_owned();
                    let meta = if entry.is_dir { self.folder() } else { Meta { len: entry.size, modified: entry.modified, dir: false } };
                    self.remember(entry.key.trim_end_matches('/'), meta.clone());
                    items.push(Ok(Box::new(Item { name, meta }) as Box<dyn DavDirEntry>));
                }
                match next {
                    Some(t) => token = Some(t),
                    None => break,
                }
            }
            Ok(Box::pin(futures_util::stream::iter(items)) as FsStream<Box<dyn DavDirEntry>>)
        }
        .boxed()
    }

    fn metadata<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, Box<dyn DavMetaData>> {
        async move { Ok(Box::new(self.lookup(&self.key(path)).await?) as Box<dyn DavMetaData>) }.boxed()
    }

    fn symlink_metadata<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, Box<dyn DavMetaData>> {
        self.metadata(path)
    }

    fn create_dir<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            let key = self.key(path);
            if self.lookup(&key).await.is_ok() {
                return Err(FsError::Exists);
            }
            self.s3.make_folder(&self.bucket, &format!("{key}/")).await.map_err(|e| failed("new folder", e))?;
            self.remember(&key, self.folder());
            Ok(())
        }
        .boxed()
    }

    fn remove_dir<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            // The client deletes what is inside first; this removes the folder's own marker, if it has one.
            let key = self.key(path);
            self.s3.delete(&self.bucket, vec![format!("{key}/")]).await.map_err(|e| failed("delete folder", e))?;
            self.forget(&key);
            Ok(())
        }
        .boxed()
    }

    fn remove_file<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            let key = self.key(path);
            self.s3.delete(&self.bucket, vec![key.clone()]).await.map_err(|e| failed("delete", e))?;
            self.forget(&key);
            Ok(())
        }
        .boxed()
    }

    fn rename<'a>(&'a self, from: &'a DavPath, to: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            let (from, to) = (self.key(from), self.key(to));
            let p = Progress::default();
            if self.lookup(&from).await?.dir {
                // S3 has no folders to rename: every object under one is copied, then the originals removed.
                let keys = self.everything_in(&from).await?;
                for key in &keys {
                    let target = format!("{to}{}", &key[from.len()..]);
                    self.s3
                        .copy((&self.bucket, key, None), (&self.bucket, &target), None, true, &p)
                        .await
                        .map_err(|e| failed("move", e))?;
                }
                self.s3.delete(&self.bucket, keys).await.map_err(|e| failed("move", e))?;
            } else {
                self.s3.copy((&self.bucket, &from, None), (&self.bucket, &to), None, true, &p).await.map_err(|e| failed("move", e))?;
                self.s3.delete(&self.bucket, vec![from.clone()]).await.map_err(|e| failed("move", e))?;
            }
            self.forget(&from);
            self.forget(&to);
            Ok(())
        }
        .boxed()
    }

    fn copy<'a>(&'a self, from: &'a DavPath, to: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            let (from, to) = (self.key(from), self.key(to));
            let p = Progress::default();
            self.s3.copy((&self.bucket, &from, None), (&self.bucket, &to), None, true, &p).await.map_err(|e| failed("copy", e))?;
            self.forget(&to);
            Ok(())
        }
        .boxed()
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// An open file: read from S3 as a stream from the current position, or written to a temporary file.
struct S3File {
    fs: S3Fs,
    key: String,
    meta: Meta,
    pos: u64,
    /// The open download: where it is up to, the stream, and bytes received but not yet handed out.
    reading: Option<(u64, tokio::sync::Mutex<aws_sdk_s3::primitives::ByteStream>, Bytes)>,
    writing: Option<(PathBuf, tokio::fs::File)>,
}

impl std::fmt::Debug for S3File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "S3File({})", self.key)
    }
}

impl Drop for S3File {
    fn drop(&mut self) {
        if let Some((temp, _)) = &self.writing {
            let _ = std::fs::remove_file(temp);
        }
    }
}

impl S3File {
    async fn write(&mut self, bytes: &[u8]) -> FsResult<()> {
        let (_, file) = self.writing.as_mut().ok_or(FsError::Forbidden)?;
        file.write_all(bytes).await.map_err(|e| failed("write", e.to_string()))?;
        self.meta.len += bytes.len() as u64;
        Ok(())
    }
}

impl DavFile for S3File {
    fn metadata(&mut self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        let meta = self.meta.clone();
        async move { Ok(Box::new(meta) as Box<dyn DavMetaData>) }.boxed()
    }

    fn write_buf(&mut self, mut buf: Box<dyn Buf + Send>) -> FsFuture<'_, ()> {
        async move {
            let bytes = buf.copy_to_bytes(buf.remaining());
            self.write(&bytes).await
        }
        .boxed()
    }

    fn write_bytes(&mut self, buf: Bytes) -> FsFuture<'_, ()> {
        async move { self.write(&buf).await }.boxed()
    }

    fn read_bytes(&mut self, count: usize) -> FsFuture<'_, Bytes> {
        async move {
            if self.pos >= self.meta.len {
                return Ok(Bytes::new());
            }
            // One download serves a whole sequential read; a seek elsewhere starts a new one from there.
            if !matches!(&self.reading, Some((at, ..)) if *at == self.pos) {
                let stream = self.fs.s3.stream(&self.fs.bucket, &self.key, self.pos).await.map_err(|e| failed("read", e))?;
                self.reading = Some((self.pos, tokio::sync::Mutex::new(stream), Bytes::new()));
            }
            let (at, stream, left) = self.reading.as_mut().ok_or(FsError::GeneralFailure)?;
            while left.is_empty() {
                match stream.get_mut().next().await {
                    Some(Ok(chunk)) => *left = chunk,
                    Some(Err(e)) => return Err(failed("read", e.to_string())),
                    None => return Ok(Bytes::new()),
                }
            }
            let out = left.split_to(count.min(left.len()));
            *at += out.len() as u64;
            self.pos += out.len() as u64;
            Ok(out)
        }
        .boxed()
    }

    fn seek(&mut self, pos: SeekFrom) -> FsFuture<'_, u64> {
        async move {
            self.pos = match pos {
                SeekFrom::Start(n) => n,
                SeekFrom::End(n) => self.meta.len.saturating_add_signed(n),
                SeekFrom::Current(n) => self.pos.saturating_add_signed(n),
            };
            Ok(self.pos)
        }
        .boxed()
    }

    fn flush(&mut self) -> FsFuture<'_, ()> {
        async move {
            let Some((temp, file)) = self.writing.as_mut() else { return Ok(()) };
            file.flush().await.map_err(|e| failed("write", e.to_string()))?;
            let temp = temp.clone();
            let fs = &self.fs;
            fs.s3.upload(&fs.bucket, &self.key, &temp, &Progress::default()).await.map_err(|e| failed("upload", e))?;
            self.meta.modified = now();
            fs.remember(&self.key, self.meta.clone());
            Ok(())
        }
        .boxed()
    }
}

/// A bucket folder being served. Dropping it stops the server.
pub struct Server {
    /// The address the system mounts, like `http://127.0.0.1:52811/3f9c…/acme-media/`.
    pub url: String,
    _stop: tokio::sync::oneshot::Sender<()>,
}

/// A random string for the server's path: other users of this computer cannot guess it.
fn token() -> String {
    let random = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", random(), random())
}

/// Starts serving `root` (a folder key, or "" for the whole bucket) of `bucket` on this computer.
pub async fn serve(s3: Arc<S3>, bucket: String, root: String) -> R<Server> {
    use hyper::service::service_fn;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    // The bucket (or folder) name ends the path, so it is what Explorer and Finder call the drive.
    let shown = root.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(&bucket).to_owned();
    let base = format!("/{}/{}", token(), encode(&shown));
    let fs = S3Fs { s3, bucket, root, since: now(), cache: Arc::default() };
    let handler = DavHandler::builder().filesystem(Box::new(fs)).locksystem(FakeLs::new()).strip_prefix(base.clone()).build_handler();
    let url = format!("http://127.0.0.1:{port}{base}/");
    let hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            let stream = tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, peer)) if same_user(peer) => stream,
                    _ => continue,
                },
                _ = &mut stopped => break,
            };
            let (handler, hosts, base) = (handler.clone(), hosts.clone(), base.clone());
            tokio::spawn(async move {
                let service = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                    let (handler, hosts, base) = (handler.clone(), hosts.clone(), base.clone());
                    async move {
                        let host = req.headers().get(hyper::header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
                        let path = req.uri().path();
                        let ours = hosts.iter().any(|h| h == host) && (path == base || path.starts_with(&format!("{base}/")));
                        if !ours {
                            let mut refused = hyper::Response::new(Body::from("Not found"));
                            *refused.status_mut() = hyper::StatusCode::NOT_FOUND;
                            return Ok::<_, std::convert::Infallible>(refused);
                        }
                        Ok(handler.handle(req).await)
                    }
                });
                let io = hyper_util::rt::TokioIo::new(stream);
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(io, service).await;
            });
        }
    });
    Ok(Server { url, _stop: stop })
}

/// Whether the process at the other end of a local connection belongs to this user. Linux only: there the
/// kernel's socket table says who owns each socket. Elsewhere other users cannot read the secret path from
/// command lines, and this is always true.
#[cfg(target_os = "linux")]
fn same_user(peer: std::net::SocketAddr) -> bool {
    use std::os::unix::fs::MetadataExt;
    let std::net::IpAddr::V4(ip) = peer.ip() else { return false };
    let Ok(me) = std::fs::metadata("/proc/self").map(|m| m.uid()) else { return false };
    // The peer's own socket is listed with its address as the local one: hex, the IP's bytes reversed.
    let [a, b, c, d] = ip.octets();
    let address = format!("{d:02X}{c:02X}{b:02X}{a:02X}:{:04X}", peer.port());
    let Ok(table) = std::fs::read_to_string("/proc/net/tcp") else { return false };
    table.lines().skip(1).any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.get(1) == Some(&address.as_str()) && fields.get(7).and_then(|uid| uid.parse::<u32>().ok()) == Some(me)
    })
}

#[cfg(not(target_os = "linux"))]
fn same_user(_peer: std::net::SocketAddr) -> bool {
    true
}

/// Percent-encodes a path segment.
fn encode(segment: &str) -> String {
    segment
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Runs a system command, returning its output or a readable error.
fn run(program: &str, args: &[&str]) -> R<String> {
    let mut command = std::process::Command::new(program);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up.
        command.creation_flags(0x0800_0000);
    }
    let out = command.output().map_err(|e| format!("could not run {program}: {e}"))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_owned();
    if out.status.success() {
        Ok(text(&out.stdout))
    } else {
        Err(format!("{program} failed: {} {}", text(&out.stdout), text(&out.stderr)).trim().to_owned())
    }
}

/// Mounts a served drive with the system's WebDAV client. Returns where it is: a drive letter like `Z:`,
/// a folder like `/Volumes/acme-media`, or the `dav://` location on Linux. Blocks while the system works.
pub fn mount(url: &str) -> R<String> {
    #[cfg(windows)]
    {
        // The first free letter from Z: down, as Windows itself does for network drives.
        let mut last = String::new();
        for letter in ('D'..='Z').rev() {
            if std::path::Path::new(&format!("{letter}:\\")).exists() {
                continue;
            }
            let drive = format!("{letter}:");
            match run("net", &["use", &drive, url, "/persistent:no"]) {
                Ok(_) => return Ok(drive),
                Err(e) => last = e,
            }
            // A letter taken by a disconnected network drive fails; anything else will fail on every letter.
            if !last.contains("85") {
                break;
            }
        }
        Err(format!("{last}\nWindows maps WebDAV drives with its WebClient service: check it is not disabled in Services."))
    }
    #[cfg(target_os = "macos")]
    {
        let script = format!("mount volume \"{url}\"");
        run("osascript", &["-e", &script])?;
        let name = url.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        let name = percent_decode(name);
        Ok(format!("/Volumes/{name}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let location = url.replacen("http://", "dav://", 1);
        run("gio", &["mount", &location])
            .map_err(|e| format!("{e}\nMounting needs GVfs (the `gio` command), as GNOME and most desktops have."))?;
        Ok(location)
    }
}

/// Opens a mounted drive in the system's file manager.
pub fn open(place: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(format!("{place}\\")).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(place).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(place).spawn();
}

/// Disconnects a mounted drive.
pub fn unmount(place: &str) -> R<()> {
    #[cfg(windows)]
    run("net", &["use", place, "/delete", "/y"])?;
    #[cfg(target_os = "macos")]
    run("diskutil", &["unmount", "force", place])?;
    #[cfg(all(unix, not(target_os = "macos")))]
    run("gio", &["mount", "-u", place])?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Windows' WebDAV client refuses files over 50 MB unless told otherwise. This raises its limit to 4 GB,
/// the most it allows; Windows asks for administrator approval first.
#[cfg(windows)]
pub fn allow_large_files() -> R<()> {
    let script = "Set-ItemProperty -Path 'HKLM:\\SYSTEM\\CurrentControlSet\\Services\\WebClient\\Parameters' \
                  -Name FileSizeLimitInBytes -Value 4294967295 -Type DWord; Restart-Service WebClient";
    let elevated = format!(
        "Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile','-Command',\"{}\"",
        script.replace('"', "\\\"")
    );
    run("powershell", &["-NoProfile", "-Command", &elevated]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One raw HTTP/1.1 request; returns the status code and the body.
    async fn http(port: u16, method: &str, path: &str, host: &str, headers: &[(&str, &str)], body: &[u8]) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
        for (name, value) in headers {
            request += &format!("{name}: {value}\r\n");
        }
        request += "\r\n";
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response).into_owned();
        let status = text.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let body = text.split_once("\r\n\r\n").map(|(_, b)| b.to_owned()).unwrap_or_default();
        (status, body)
    }

    /// Serves a bucket from a throwaway S3-compatible server and works it over WebDAV, as a mounted drive would.
    /// Same variables as the S3 tests: `cargo test drive -- --ignored`.
    #[test]
    #[ignore]
    fn drive_serves_a_bucket_over_webdav() {
        use crate::s3::{Account, Auth};
        let env = |name: &str| std::env::var(name).expect(name);
        let acct = Account {
            auth: Auth::Keys,
            access_key: env("S3PANE_TEST_KEY"),
            endpoint: env("S3PANE_TEST_ENDPOINT"),
            path_style: true,
            ..Default::default()
        };
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let s3 = Arc::new(S3::connect(acct, Some(env("S3PANE_TEST_SECRET"))).await);
            let bucket = "s3fm-drive";
            s3.create_bucket(bucket).await.unwrap();
            s3.make_folder(bucket, "docs/").await.unwrap();
            let server = serve(s3.clone(), bucket.into(), String::new()).await.unwrap();
            let url = server.url.trim_start_matches("http://127.0.0.1:");
            let (port, base) = url.split_once('/').unwrap();
            let (port, base) = (port.parse::<u16>().unwrap(), format!("/{base}"));
            let host = format!("127.0.0.1:{port}");
            assert!(base.ends_with("/s3fm-drive/"), "the bucket name ends the path: {base}");

            // The root is a folder (systems ask about it first when mounting).
            let (status, listing) = http(port, "PROPFIND", &base, &host, &[("Depth", "1")], b"").await;
            assert_eq!(status, 207, "{listing}");
            assert!(listing.contains("docs"), "{listing}");

            // Upload, list, read back.
            let (status, _) = http(port, "PUT", &format!("{base}docs/hello.txt"), &host, &[], b"hello drive").await;
            assert!(status == 201 || status == 204, "PUT gave {status}");
            let (status, listing) = http(port, "PROPFIND", &format!("{base}docs/"), &host, &[("Depth", "1")], b"").await;
            assert_eq!(status, 207);
            assert!(listing.contains("hello.txt"), "{listing}");
            let (status, body) = http(port, "GET", &format!("{base}docs/hello.txt"), &host, &[], b"").await;
            assert_eq!((status, body.as_str()), (200, "hello drive"));
            let (_, body) = http(port, "GET", &format!("{base}docs/hello.txt"), &host, &[("Range", "bytes=6-")], b"").await;
            assert_eq!(body, "drive", "reads can start part-way through");

            // Folders, rename and delete.
            let (status, _) = http(port, "MKCOL", &format!("{base}new%20folder/"), &host, &[], b"").await;
            assert_eq!(status, 201);
            assert!(s3.stat(bucket, "new folder/").await.unwrap().is_some(), "a folder marker was made");
            let target = format!("http://{host}{base}docs/renamed.txt");
            let (status, _) = http(port, "MOVE", &format!("{base}docs/hello.txt"), &host, &[("Destination", &target)], b"").await;
            assert!(status == 201 || status == 204, "MOVE gave {status}");
            assert!(s3.stat(bucket, "docs/hello.txt").await.unwrap().is_none());
            assert_eq!(s3.read(bucket, "docs/renamed.txt", 100).await.unwrap().0, b"hello drive");
            let (status, _) = http(port, "DELETE", &format!("{base}docs/renamed.txt"), &host, &[], b"").await;
            assert_eq!(status, 204);

            // Only the secret path, and only when addressed to this computer.
            let (status, _) = http(port, "GET", "/s3fm-drive/docs/", &host, &[], b"").await;
            assert_eq!(status, 404, "without the token");
            let (status, _) = http(port, "PROPFIND", &base, "evil.example", &[("Depth", "1")], b"").await;
            assert_eq!(status, 404, "from a foreign Host (DNS rebinding)");

            drop(server);
            let keys: Vec<String> = s3.list_all(bucket, "").await.unwrap().into_iter().map(|e| e.key).collect();
            s3.delete(bucket, keys).await.unwrap();
            s3.delete_bucket(bucket).await.unwrap();
        });
    }

    /// Mounts a served bucket with the system's own WebDAV client, uses it like any drive, and unmounts it.
    /// It briefly adds a drive to this computer. `cargo test system_mount -- --ignored` (same variables).
    #[test]
    #[ignore]
    fn system_mount_reads_and_writes() {
        use crate::s3::{Account, Auth};
        let env = |name: &str| std::env::var(name).expect(name);
        let acct = Account {
            auth: Auth::Keys,
            access_key: env("S3PANE_TEST_KEY"),
            endpoint: env("S3PANE_TEST_ENDPOINT"),
            path_style: true,
            ..Default::default()
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let s3 = rt.block_on(async { Arc::new(S3::connect(acct, Some(env("S3PANE_TEST_SECRET"))).await) });
        let bucket = "s3fm-mount";
        rt.block_on(s3.create_bucket(bucket)).unwrap();
        rt.block_on(s3.make_folder(bucket, "reports/")).unwrap();
        let server = rt.block_on(serve(s3.clone(), bucket.into(), String::new())).unwrap();
        let place = mount(&server.url).expect("mounted");
        println!("mounted at {place}");
        let root = if cfg!(windows) { PathBuf::from(format!("{place}\\")) } else { PathBuf::from(&place) };
        let result = std::panic::catch_unwind(|| {
            let names: Vec<String> =
                std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert!(names.contains(&"reports".to_owned()), "{names:?}");
            std::fs::write(root.join("reports").join("note.txt"), b"written through the drive").unwrap();
            assert_eq!(std::fs::read(root.join("reports").join("note.txt")).unwrap(), b"written through the drive");
        });
        unmount(&place).unwrap();
        drop(server);
        let stored = rt.block_on(s3.read(bucket, "reports/note.txt", 100));
        let keys: Vec<String> = rt.block_on(s3.list_all(bucket, "")).unwrap().into_iter().map(|e| e.key).collect();
        rt.block_on(s3.delete(bucket, keys)).unwrap();
        rt.block_on(s3.delete_bucket(bucket)).unwrap();
        result.unwrap();
        assert_eq!(stored.unwrap().0, b"written through the drive", "the file landed in the bucket");
    }

    /// A connection made by this process is recognised as this user's.
    #[test]
    fn own_connections_are_accepted() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_server, peer) = listener.accept().unwrap();
        assert_eq!(peer, client.local_addr().unwrap());
        assert!(same_user(peer));
    }

    #[test]
    fn drive_paths_are_encoded_and_unguessable() {
        assert_eq!(encode("acme media+2026"), "acme%20media%2B2026");
        let (a, b) = (token(), token());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }
}
