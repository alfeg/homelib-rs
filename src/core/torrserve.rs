//! TorrServe HTTP client and random access to files inside a torrent.

use std::{
    io::{self, Read, Seek, SeekFrom},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::json;
use ureq::{
    config::ConfigBuilder,
    tls::{RootCerts, TlsConfig, TlsProvider},
    typestate::AgentScope,
};

use super::{journal, progress::Job};

/// Large blocks matter: a ZIP directory is read in tiny pieces, and each uncached piece would be
/// its own request.
const BLOCK: u64 = 512 * 1024;
const CACHED_BLOCKS: usize = 16;
const ATTEMPTS: u32 = 3;
const DAMAGED_ATTEMPTS: u32 = 5;
const RETRY_DELAY: Duration = Duration::from_secs(3);
const DAMAGED_DELAY: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_secs(3) };
/// Marks read errors that were already retried, unlike damaged data.
const UNREACHABLE: io::ErrorKind = io::ErrorKind::NotConnected;

/// Repeats `work`, which must verify what it reads, while the data arrives damaged.
///
/// By default TorrServe passes data on before checking its hash. A peer whose files have changed
/// since the torrent was made then causes wrong bytes, which are replaced once the check fails.
pub fn reread_damaged<T>(what: &str, job: &Job, mut work: impl FnMut() -> Result<T>) -> Result<T> {
    let mut attempt = 1;
    loop {
        let error = match work() {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let unreachable =
            error.chain().any(|e| e.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == UNREACHABLE));
        if unreachable || job.is_cancelled() {
            return Err(error);
        }
        if attempt == DAMAGED_ATTEMPTS {
            return Err(error.context(
                "Из раздачи приходят повреждённые данные. Возможно, она устарела и нужна новая magnet-ссылка",
            ));
        }
        journal::error(format!(
            "Повреждённые данные, попытка {attempt} из {DAMAGED_ATTEMPTS}: {what}\n{error:#}"
        ));
        attempt += 1;
        job.sleep(DAMAGED_DELAY)?;
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TorrentFile {
    #[serde(default)]
    pub id: u32,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub length: u64,
}

#[derive(Default, Deserialize)]
struct Torrent {
    /// Current servers.
    #[serde(default)]
    file_stats: Option<Vec<TorrentFile>>,
    /// Old servers.
    #[serde(default)]
    file_stat: Option<Vec<TorrentFile>>,
    /// JSON in a string, filled for torrents known only from the server's database.
    #[serde(default)]
    data: Option<String>,
    #[serde(default)]
    active_peers: u32,
    #[serde(default)]
    total_peers: u32,
    #[serde(default)]
    bytes_read_data: u64,
}

impl Torrent {
    fn files(self) -> Vec<TorrentFile> {
        #[derive(Deserialize)]
        struct Data {
            #[serde(rename = "TorrServer")]
            server: Section,
        }
        #[derive(Deserialize)]
        struct Section {
            #[serde(rename = "Files")]
            files: Vec<TorrentFile>,
        }
        [self.file_stats, self.file_stat]
            .into_iter()
            .flatten()
            .find(|files| !files.is_empty())
            .or_else(|| Some(serde_json::from_str::<Data>(&self.data?).ok()?.server.files))
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    base: String,
}

/// How long a torrent may stay unknown after it was added.
const ADD_AGAIN: Duration = Duration::from_secs(15);

/// HTTP settings with the TLS and the certificates of the operating system.
pub fn http_config() -> ConfigBuilder<AgentScope> {
    let tls =
        TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
    ureq::Agent::config_builder().tls_config(tls)
}

impl Client {
    pub fn new(url: &str) -> Result<Self> {
        let mut base = url.trim().trim_end_matches('/').to_owned();
        if base.is_empty() {
            bail!("Укажите адрес TorrServe");
        }
        if !base.contains("://") {
            base.insert_str(0, "http://");
        }
        let agent = http_config()
            .timeout_connect(Some(Duration::from_secs(5)))
            // A cold torrent needs time to find peers before the first byte.
            .timeout_recv_response(Some(Duration::from_secs(90)))
            .timeout_recv_body(Some(Duration::from_secs(120)))
            .build()
            .new_agent();
        Ok(Self { agent, base })
    }

    pub fn url(&self) -> &str {
        &self.base
    }

    /// The server version, for example `MatriX.153`.
    pub fn echo(&self) -> Result<String> {
        let mut response = self
            .agent
            .get(format!("{}/echo", self.base))
            .config()
            .timeout_global(Some(Duration::from_secs(4)))
            .build()
            .call()
            .with_context(|| format!("TorrServe не отвечает по адресу {}", self.base))?;
        let version = response.body_mut().read_to_string()?.trim().to_owned();
        // Any web server answers something here; only TorrServe answers with a short version.
        if version.is_empty() || version.len() > 40 || version.contains('<') {
            bail!("По адресу {} отвечает не TorrServe", self.base);
        }
        Ok(version)
    }

    pub fn shutdown(&self) -> Result<()> {
        self.agent
            .get(format!("{}/shutdown", self.base))
            .config()
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .call()?;
        Ok(())
    }

    fn torrents(&self, body: serde_json::Value) -> Result<Torrent> {
        let response = self
            .agent
            .post(format!("{}/torrents", self.base))
            .config()
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .send_json(body)
            .context("TorrServe не принял запрос")?;
        // A library torrent lists thousands of files, so the default size limit is not used.
        serde_json::from_reader(response.into_body().into_reader()).context("Непонятный ответ TorrServe")
    }

    /// Adds the torrent if needed and waits for its file list, at most `timeout` if given.
    pub fn open(
        &self,
        magnet: &str,
        hash: &str,
        save: bool,
        timeout: Option<Duration>,
        job: &Job,
    ) -> Result<Vec<TorrentFile>> {
        // Adding a torrent the server already has would rename it, so it is only looked up.
        let add = || {
            self.torrents(json!({
                "action": "add", "link": magnet, "title": "HomeLib", "save_to_db": save,
            }))
        };
        if self.torrents(json!({ "action": "get", "hash": hash })).is_err() {
            add()?;
        }
        let mut asked = Instant::now();
        let mut known = false;
        let started = Instant::now();
        loop {
            job.check()?;
            if timeout.is_some_and(|timeout| started.elapsed() > timeout) {
                bail!("Раздача не найдена: нет доступных пиров. Попробуйте позже.");
            }
            // "Not found" right after adding is normal, so only the last word counts: files.
            if let Ok(torrent) = self.torrents(json!({ "action": "get", "hash": hash })) {
                let (active, total) = (torrent.active_peers, torrent.total_peers);
                let files = torrent.files();
                if !files.is_empty() {
                    return Ok(files);
                }
                job.stage(format!("Поиск раздачи: пиров {active} из {total}"));
                known = true;
            } else {
                self.echo()?;
                // TorrServe forgets a torrent whose peers did not answer in 90 seconds. The next
                // attempt often succeeds, but only if somebody asks for it.
                if known || asked.elapsed() > ADD_AGAIN {
                    add()?;
                    asked = Instant::now();
                    known = false;
                }
            }
            job.sleep(Duration::from_secs(1))?;
        }
    }

    /// How many bytes of the torrent the server has taken from peers. Starts again when it forgets the torrent.
    pub fn downloaded(&self, hash: &str) -> Result<u64> {
        Ok(self.torrents(json!({ "action": "get", "hash": hash }))?.bytes_read_data)
    }

    pub fn reader(&self, hash: &str, file: &TorrentFile, job: &Job) -> TorrentReader {
        TorrentReader {
            client: self.clone(),
            url: format!("{}/stream?link={hash}&index={}&play", self.base, file.id),
            length: file.length,
            position: 0,
            blocks: Vec::new(),
            allowance: Arc::new(AtomicU64::new(u64::MAX)),
            job: job.clone(),
        }
    }

    fn range(&self, url: &str, start: u64, end: u64) -> Result<Vec<u8>> {
        let response = self.agent.get(url).header("Range", format!("bytes={start}-{}", end - 1)).call()?;
        if response.status() != 206 {
            bail!("TorrServe не поддержал чтение части файла (код {})", response.status());
        }
        let expected = (end - start) as usize;
        let mut bytes = Vec::with_capacity(expected);
        response.into_body().into_reader().take(expected as u64).read_to_end(&mut bytes)?;
        // A cold torrent can end a response early without an error.
        if bytes.len() != expected {
            bail!("получено {} байт из {expected}", bytes.len());
        }
        Ok(bytes)
    }
}

/// `Read + Seek` over HTTP ranges, with a small block cache, retries and cancellation.
pub struct TorrentReader {
    client: Client,
    url: String,
    length: u64,
    position: u64,
    /// Most recently used last.
    blocks: Vec<(u64, Arc<[u8]>)>,
    /// How many more blocks may be fetched.
    allowance: Arc<AtomicU64>,
    job: Job,
}

impl TorrentReader {
    /// Shared, so that the limit can be changed once the reader is owned by an archive.
    pub fn allowance(&self) -> Arc<AtomicU64> {
        self.allowance.clone()
    }

    fn block(&mut self, index: u64) -> Result<Arc<[u8]>> {
        if let Some(at) = self.blocks.iter().position(|(i, _)| *i == index) {
            let block = self.blocks.remove(at);
            self.blocks.push(block.clone());
            return Ok(block.1);
        }
        let start = index * BLOCK;
        let end = (start + BLOCK).min(self.length);
        let mut attempt = 1;
        let bytes: Arc<[u8]> = loop {
            self.job.check()?;
            match self.client.range(&self.url, start, end) {
                Ok(bytes) => break bytes.into(),
                Err(e) if attempt == ATTEMPTS => {
                    return Err(anyhow!("Не удалось прочитать данные из раздачи: {e:#}"));
                }
                Err(e) => journal::error(format!(
                    "TorrServe не отдал данные, попытка {attempt} из {ATTEMPTS}\n{e:#}"
                )),
            }
            attempt += 1;
            self.job.sleep(RETRY_DELAY)?;
        };
        self.job.receive(bytes.len() as u64);
        if self.blocks.len() == CACHED_BLOCKS {
            self.blocks.remove(0);
        }
        self.blocks.push((index, bytes.clone()));
        Ok(bytes)
    }
}

impl Read for TorrentReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.length || buffer.is_empty() {
            return Ok(0);
        }
        let index = self.position / BLOCK;
        if !self.blocks.iter().any(|(i, _)| *i == index) {
            let left = self.allowance.load(Ordering::Relaxed);
            let left = left.checked_sub(1).ok_or_else(|| io::Error::other("данные повреждены"))?;
            self.allowance.store(left, Ordering::Relaxed);
        }
        let block = self.block(index).map_err(|e| io::Error::new(UNREACHABLE, e))?;
        let rest = &block[(self.position % BLOCK) as usize..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for TorrentReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.length.checked_add_signed(offset),
        };
        self.position =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before start"))?;
        Ok(self.position)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::Mutex,
    };

    use super::*;

    /// A stand-in TorrServe with one torrent. `truncate` cuts that many first range replies short.
    pub fn fake(files: Vec<(&'static str, Vec<u8>)>, truncate: usize) -> (String, Arc<Mutex<Vec<String>>>) {
        fake_damaged(files, truncate, 0)
    }

    /// Also replaces the contents of that many first range replies.
    pub fn fake_damaged(
        files: Vec<(&'static str, Vec<u8>)>,
        truncate: usize,
        damage: usize,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let (mut truncate, mut damage, mut taken) = (truncate, damage, 0);
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut range, mut length) = (String::new(), None, 0);
                reader.read_line(&mut first).unwrap();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    let line = line.to_ascii_lowercase();
                    if let Some(value) = line.strip_prefix("range: bytes=") {
                        let (a, b) = value.trim().split_once('-').unwrap();
                        range = Some((a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
                    } else if let Some(value) = line.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                log.lock().unwrap().push(format!("{} {}", first.trim(), String::from_utf8_lossy(&body)));

                let (status, reply) = if first.starts_with("GET /echo") {
                    (200, b"MatriX.test".to_vec())
                } else if first.starts_with("POST /torrents") {
                    let list: Vec<_> = files
                        .iter()
                        .enumerate()
                        .map(|(i, (path, data))| json!({"id": i + 1, "path": path, "length": data.len()}))
                        .collect();
                    (200, json!({ "file_stats": list, "bytes_read_data": taken }).to_string().into_bytes())
                } else if let Some((_, rest)) = first.split_once("index=") {
                    let id: usize = rest.split('&').next().unwrap().parse().unwrap();
                    let (start, end) = range.unwrap();
                    let mut data = files[id - 1].1[start..=end].to_vec();
                    // Whole pieces come from peers, more than what was asked for.
                    taken += 4_000_000;
                    if damage > 0 {
                        damage -= 1;
                        data.iter_mut().for_each(|byte| *byte ^= 0x55);
                    }
                    if truncate > 0 {
                        truncate -= 1;
                        data.truncate(data.len() / 2);
                    }
                    (206, data)
                } else {
                    (404, Vec::new())
                };
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.len()
                );
                let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&reply));
            }
        });
        (url, seen)
    }

    #[test]
    fn file_lists_are_read_from_every_known_layout() {
        let file = r#"{"id":7,"path":"a.zip","length":5}"#;
        let nested = serde_json::to_string(&format!(r#"{{"TorrServer":{{"Files":[{file}]}}}}"#)).unwrap();
        for text in [
            format!(r#"{{"file_stats":[{file}]}}"#),
            format!(r#"{{"file_stat":[{file}]}}"#),
            format!(r#"{{"file_stats":[],"data":{nested}}}"#),
        ] {
            let files = serde_json::from_str::<Torrent>(&text).unwrap().files();
            assert_eq!(files, [TorrentFile { id: 7, path: "a.zip".into(), length: 5 }], "{text}");
        }
        assert!(serde_json::from_str::<Torrent>(r#"{"data":"junk"}"#).unwrap().files().is_empty());
    }

    /// Gives up on the torrent once, as TorrServe does after 90 seconds without peers.
    fn forgetful() -> (String, Arc<Mutex<usize>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let added = Arc::new(Mutex::new(0));
        let count = added.clone();
        std::thread::spawn(move || {
            let mut asked = 0;
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut head, mut length) = (String::new(), 0);
                while !head.ends_with("\r\n\r\n") && reader.read_line(&mut head).unwrap() > 0 {}
                for line in head.to_ascii_lowercase().lines() {
                    if let Some(value) = line.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let mut added = count.lock().unwrap();
                let (status, reply) = if head.starts_with("GET /echo") {
                    (200, "MatriX.test")
                } else if String::from_utf8_lossy(&body).contains(r#""add""#) {
                    *added += 1;
                    asked = 0;
                    (200, "{}")
                } else {
                    asked += 1;
                    match (*added, asked) {
                        (1, 1) => (200, "{}"),
                        (2, _) => (200, r#"{"file_stats":[{"id":1,"path":"a.zip","length":5}]}"#),
                        _ => (404, ""),
                    }
                };
                let length = reply.len();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{reply}"
                );
            }
        });
        (url, added)
    }

    #[test]
    fn a_torrent_the_server_gave_up_on_is_added_again() {
        let (url, added) = forgetful();
        let client = Client::new(&url).unwrap();
        let timeout = Some(Duration::from_secs(8));
        let files = client.open("magnet:?x", "h", false, timeout, &Job::default()).unwrap();
        assert_eq!((files.len(), *added.lock().unwrap()), (1, 2));
    }

    #[test]
    fn reader_seeks_caches_and_retries_short_replies() {
        let data: Vec<u8> = (0..BLOCK as usize * 2 + 100).map(|i| (i % 251) as u8).collect();
        let (url, seen) = fake(vec![("a.bin", data.clone())], 1);
        let client = Client::new(&url).unwrap();
        assert_eq!(client.echo().unwrap(), "MatriX.test");
        let job = Job::default();
        let files = client.open("magnet:?x", "h", false, None, &job).unwrap();
        assert!(!seen.lock().unwrap().iter().any(|r| r.contains("add")), "a known torrent is left alone");
        let mut reader = client.reader("h", &files[0], &job);

        let mut all = Vec::new();
        reader.read_to_end(&mut all).unwrap();
        assert!(all == data);
        reader.seek(SeekFrom::End(-10)).unwrap();
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, data[data.len() - 10..]);
        let ranges = seen.lock().unwrap().iter().filter(|r| r.contains("/stream")).count();
        assert_eq!(ranges, 4, "three blocks and one retry");

        job.cancel();
        assert!(client.reader("h", &files[0], &job).read(&mut [0; 1]).is_err());
    }
}
