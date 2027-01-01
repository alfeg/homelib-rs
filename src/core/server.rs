//! Finding, installing and running TorrServe.

use std::{
    fs::{self, File},
    io::{Read, Write},
    net::{TcpListener, UdpSocket},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail};
use sha2::{Digest, Sha256};

use super::{
    config::{Config, DEFAULT_SERVER_URL, ServerMode, data_dir},
    journal,
    progress::Job,
    torrserve::{Client, http_config},
};

pub const VERSION: &str = "MatriX.153";
pub const HOMEPAGE: &str = "https://github.com/YouROK/TorrServer";
const START_ATTEMPTS: u32 = 3;

struct Release {
    asset: &'static str,
    size: u64,
    sha256: &'static str,
}

/// Pinned: the download is executed, so it must be exactly the file that was reviewed.
const RELEASE: Option<Release> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some(Release {
        asset: "TorrServer-windows-amd64.exe",
        size: 65_689_088,
        sha256: "3a20750b92ba0018fa49fac86a05e9dd06d15dd7dbe183c84664f919479eca2f",
    })
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some(Release {
        asset: "TorrServer-linux-amd64",
        size: 65_290_400,
        sha256: "4f05e0a723cd40d680c4fb3dea0d96280cf18c34be1558a2077b9f44a6cefe48",
    })
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    Some(Release {
        asset: "TorrServer-linux-arm64",
        size: 62_718_112,
        sha256: "196d0efd32bf75882770c86c68bfb9de65f500620b836925d8ccc3d0dd3c4e38",
    })
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some(Release {
        asset: "TorrServer-darwin-arm64",
        size: 63_911_698,
        sha256: "3ed6fa2e8044f136f1f65e86180ba0d8da7edeab3d4fcdff3b6509759f097d27",
    })
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    Some(Release {
        asset: "TorrServer-darwin-amd64",
        size: 66_030_048,
        sha256: "687106715f9f0aeb1ff88dce6e968cf6aeeaa187feab6da94965b3614b35a7cd",
    })
} else {
    None
};

/// Megabytes to download for the managed server; `None` when already installed.
pub fn download_size_mb() -> Option<u64> {
    let release = RELEASE?;
    (!is_installed(&binary_path(), &release)).then_some(release.size / 1_000_000)
}

/// Where the managed server and its files are kept.
pub fn folder() -> PathBuf {
    data_dir().join("torrserve")
}

/// A TorrServe already running on this computer, as `(url, version)`.
pub fn discover() -> Option<(String, String)> {
    let version = Client::new(DEFAULT_SERVER_URL).ok()?.echo().ok()?;
    Some((DEFAULT_SERVER_URL.to_owned(), version))
}

/// A usable TorrServe. A managed one is stopped by [`Server::stop`] or on drop.
pub struct Server {
    pub client: Client,
    pub version: String,
    managed: Option<Mutex<Option<Process>>>,
}

impl Server {
    pub fn connect(config: &Config, job: &Job) -> Result<Self> {
        match config.server_mode {
            ServerMode::Existing => {
                job.stage("Подключение к TorrServe");
                let client = Client::new(&config.server_url)?;
                let version = client.echo()?;
                Ok(Self { client, version, managed: None })
            }
            ServerMode::Managed => {
                let binary = install(job)?;
                job.stage("Запуск TorrServe");
                start(&binary, &folder(), free_port, job)
            }
        }
    }

    pub fn is_managed(&self) -> bool {
        self.managed.is_some()
    }

    /// Whether the server still answers.
    pub fn is_alive(&self) -> bool {
        self.client.echo().is_ok()
    }
}

impl Server {
    /// Stops a managed server even while downloads still hold it. A server the user runs is
    /// never told to stop.
    pub fn stop(&self) {
        if let Some(managed) = &self.managed
            && let Some(mut process) = managed.lock().unwrap().take()
        {
            process.stop(&self.client);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn binary_path() -> PathBuf {
    let name = format!("TorrServer-{VERSION}{}", std::env::consts::EXE_SUFFIX);
    folder().join(name)
}

fn is_installed(path: &Path, release: &Release) -> bool {
    fs::metadata(path).is_ok_and(|m| m.len() == release.size)
}

fn install(job: &Job) -> Result<PathBuf> {
    let Some(release) = RELEASE else {
        bail!("Для этой системы нет готовой сборки TorrServe. Укажите адрес существующего сервера.");
    };
    let path = binary_path();
    if is_installed(&path, &release) {
        return Ok(path);
    }
    job.stage(format!("Загрузка TorrServe {VERSION}"));
    let url = format!("https://github.com/YouROK/TorrServer/releases/download/{VERSION}/{}", release.asset);
    fs::create_dir_all(path.parent().unwrap())?;
    let agent = http_config().build().new_agent();
    let response = agent.get(&url).call().context("Не удалось скачать TorrServe с GitHub")?;
    save_verified(response.into_body().into_reader(), &path, &release, job)?;
    Ok(path)
}

/// The file appears under its final name only once its hash is right.
fn save_verified(mut source: impl Read, path: &Path, release: &Release, job: &Job) -> Result<()> {
    let mut temporary = tempfile_in(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    let mut done = 0;
    loop {
        job.check()?;
        let count = source.read(&mut buffer).context("Загрузка TorrServe прервалась")?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        temporary.file.write_all(&buffer[..count])?;
        done += count as u64;
        job.advance(done, release.size, true);
    }
    let actual: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if actual != release.sha256 {
        bail!("Загруженный TorrServe не прошёл проверку контрольной суммы");
    }
    temporary.file.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        temporary.file.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    temporary.persist(path)
}

/// A partial file next to its destination, deleted unless persisted.
pub(super) struct Partial {
    pub file: File,
    path: Option<PathBuf>,
}

pub(super) fn tempfile_in(destination: &Path) -> Result<Partial> {
    let mut name = destination.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.part", std::process::id()));
    let path = destination.with_file_name(name);
    let file = File::create(&path).with_context(|| format!("Не удалось создать {}", path.display()))?;
    Ok(Partial { file, path: Some(path) })
}

impl Partial {
    pub fn path(&self) -> &Path {
        self.path.as_deref().unwrap()
    }

    pub fn persist(mut self, destination: &Path) -> Result<()> {
        let path = self.path.take().unwrap();
        fs::rename(&path, destination).map_err(|e| {
            let _ = fs::remove_file(&path);
            anyhow::Error::from(e).context(format!("Не удалось сохранить {}", destination.display()))
        })
    }
}

impl Write for Partial {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}

/// A free port, so that a TorrServe the user runs on 8090 is never disturbed.
fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// A port for other peers, free for both TCP and UDP. Left alone, TorrServe takes any free TCP port and
/// exits if UDP cannot have the same one.
fn peer_port() -> Result<u16> {
    let seed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().subsec_micros();
    peer_ports(seed)
        .find(|port| {
            UdpSocket::bind(("0.0.0.0", *port)).is_ok() && TcpListener::bind(("0.0.0.0", *port)).is_ok()
        })
        .context("Не удалось найти свободный порт для TorrServe")
}

/// Ports to try, far from each other. Windows reserves blocks of hundreds of ports, for Hyper-V for
/// example, so neighbours fail together. They are below the range it gives to other programs.
fn peer_ports(seed: u32) -> impl Iterator<Item = u16> {
    const FIRST: u32 = 20_000;
    const COUNT: u32 = 29_000;
    (0..200).map(move |attempt| (FIRST + (seed % COUNT + attempt * 1_009) % COUNT) as u16)
}

fn start(binary: &Path, dir: &Path, mut port: impl FnMut() -> Result<u16>, job: &Job) -> Result<Server> {
    fs::create_dir_all(dir)?;
    // Two servers cannot share one database, so a second copy of the application is refused.
    let lock = File::create(dir.join("homelib.lock"))?;
    // Our own previous server may still be shutting down, so the lock gets a few seconds.
    let deadline = Instant::now() + Duration::from_secs(8);
    while lock.try_lock().is_err() {
        if Instant::now() > deadline {
            bail!("TorrServe уже запущен другим окном HomeLib. Закройте его и повторите.");
        }
        job.sleep(Duration::from_millis(200))?;
    }
    let mut attempt = 1;
    loop {
        // Another program can take the port before the server does; the server then exits.
        match launch(binary, dir, port()?, lock.try_clone()?, job)? {
            Launch::Ready(server) => return Ok(server),
            Launch::Exited(status) if attempt < START_ATTEMPTS => {
                journal::error(format!("TorrServe завершился при запуске, попытка {attempt}: {status}"));
                attempt += 1;
            }
            Launch::Exited(status) => bail!(
                "TorrServe завершился при запуске ({status}). Журнал: {}",
                dir.join("torrserve.log").display()
            ),
        }
    }
}

enum Launch {
    Ready(Server),
    Exited(ExitStatus),
}

fn launch(binary: &Path, dir: &Path, port: u16, lock: File, job: &Job) -> Result<Launch> {
    let mut command = Command::new(binary);
    command
        .args(["-i", "127.0.0.1", "-p", &port.to_string()])
        .args(["--torrentaddr", &format!(":{}", peer_port()?)])
        .arg("-d")
        .arg(dir)
        .arg("-l")
        .arg(dir.join("torrserve.log"))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let child = command.spawn().context("Не удалось запустить TorrServe")?;
    let client = Client::new(&format!("http://127.0.0.1:{port}"))?;
    let mut server = Server {
        client,
        version: String::new(),
        managed: Some(Mutex::new(Some(Process { _guard: guard::attach(&child), child, _lock: lock }))),
    };

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(version) = server.client.echo() {
            server.version = version;
            return Ok(Launch::Ready(server));
        }
        let exited = match server.managed.as_mut().and_then(|m| m.get_mut().unwrap().as_mut()) {
            Some(process) => process.child.try_wait()?,
            None => None,
        };
        if let Some(status) = exited {
            return Ok(Launch::Exited(status));
        }
        if Instant::now() > deadline {
            bail!("TorrServe не ответил за 30 секунд. Журнал: {}", dir.join("torrserve.log").display());
        }
        job.sleep(Duration::from_millis(200))?;
    }
}

struct Process {
    child: Child,
    _guard: Option<guard::Guard>,
    _lock: File,
}

impl Process {
    fn stop(&mut self, client: &Client) {
        // Ask first, so that the server closes its database cleanly.
        if client.shutdown().is_ok() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Ends the server when this process dies for any reason, including a crash.
#[cfg(windows)]
mod guard {
    use std::{
        os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
        process::Child,
    };

    use windows_sys::Win32::System::JobObjects::*;

    pub type Guard = OwnedHandle;

    pub fn attach(child: &Child) -> Option<Guard> {
        // SAFETY: the job handle is checked and then owned; `limits` outlives the call and its
        // size is passed exactly; the child handle is valid while `child` is borrowed.
        unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                log::warn!("job object: {}", std::io::Error::last_os_error());
                return None;
            }
            let job = OwnedHandle::from_raw_handle(raw);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ) != 0
                && AssignProcessToJobObject(raw, child.as_raw_handle()) != 0;
            if !ok {
                log::warn!("job object: {}", std::io::Error::last_os_error());
            }
            ok.then_some(job)
        }
    }
}

#[cfg(not(windows))]
mod guard {
    pub type Guard = ();

    pub fn attach(_: &std::process::Child) -> Option<Guard> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_ports_get_past_large_reserved_blocks() {
        for seed in [0, 5_000, 28_999, 999_999] {
            let ports: Vec<_> = peer_ports(seed).collect();
            assert!(ports.iter().all(|port| (20_000..49_000).contains(port)));
            let distinct: std::collections::HashSet<_> = ports.iter().collect();
            assert_eq!(distinct.len(), ports.len());
            // A block of a thousand ports around the first one costs only a few attempts.
            let outside = ports.iter().position(|port| port.abs_diff(ports[0]) > 1_000).unwrap();
            assert!(outside <= 3, "{outside}");
        }
        assert!(peer_port().is_ok());
    }

    #[test]
    fn only_a_download_with_the_right_hash_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.exe");
        let release = Release {
            asset: "",
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        assert!(save_verified(&b"abd"[..], &path, &release, &Job::default()).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "nothing is left behind");
        save_verified(&b"abc"[..], &path, &release, &Job::default()).unwrap();
        assert!(is_installed(&path, &release));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    #[ignore = "needs HOMELIB_HOME with TorrServe already downloaded"]
    fn a_busy_port_is_replaced() {
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = taken.local_addr().unwrap().port();
        let mut ports = vec![free_port().unwrap(), busy];
        let dir = tempfile::tempdir().unwrap();
        let server = start(&binary_path(), dir.path(), || Ok(ports.pop().unwrap()), &Job::default()).unwrap();
        assert!(ports.is_empty(), "the busy port was tried first");
        assert!(server.is_alive() && !server.client.url().ends_with(&format!(":{busy}")));
        let client = server.client.clone();
        drop(server);
        assert!(client.echo().is_err());

        let error = start(&binary_path(), dir.path(), || Ok(busy), &Job::default()).err().unwrap();
        assert!(error.to_string().contains("завершился при запуске"), "{error}");
    }
}
