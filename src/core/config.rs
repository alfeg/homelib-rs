//! Settings file and the directories the application owns.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerMode {
    /// The application downloads, starts and stops its own TorrServe.
    #[default]
    Managed,
    /// A TorrServe somebody else runs. Never stopped or cleaned up by us.
    Existing,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server_mode: ServerMode,
    pub server_url: String,
    pub magnet: String,
    /// Optional INPX used instead of the one in the torrent: a file, or the magnet link of another torrent
    /// when the one with the books has none.
    pub inpx_path: String,
    pub download_dir: PathBuf,
    pub dark: bool,
    /// Percent, one of [`TEXT_SIZES`].
    pub text_size: u32,
}

pub const TEXT_SIZES: [u32; 5] = [100, 115, 130, 150, 175];

impl Default for Config {
    fn default() -> Self {
        Self {
            server_mode: ServerMode::Managed,
            server_url: DEFAULT_SERVER_URL.into(),
            magnet: DEFAULT_MAGNET.into(),
            inpx_path: String::new(),
            download_dir: dirs::download_dir().unwrap_or_else(|| PathBuf::from(".")).join("HomeLib"),
            dark: true,
            text_size: TEXT_SIZES[0],
        }
    }
}

/// `127.0.0.1` rather than `localhost`: with VPN adapters the latter can lose ~200 ms per
/// request to a failed IPv6 attempt.
pub const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8090";

/// The library offered on first run.
pub const DEFAULT_MAGNET: &str = concat!(
    "magnet:?xt=urn:btih:3e97813a45bf53c8dbd174e51937de5a62569797",
    "&dn=fb2.Flibusta.Net&xl=588754368304",
    "&tr=http%3A%2F%2Fbt.booktracker.work%2Fann%3Fmagnet",
);

impl Config {
    /// `None` on first run. A damaged file is an error, so that it is not silently replaced.
    pub fn load() -> Result<Option<Self>> {
        let path = config_file();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("Не удалось прочитать {}", path.display())),
        };
        serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("Повреждён файл настроек {}", path.display()))
    }

    pub fn save(&self) -> Result<()> {
        let path = config_file();
        let folder = path.parent().unwrap();
        fs::create_dir_all(folder).with_context(|| format!("Не удалось создать {}", folder.display()))?;
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        fs::rename(&temporary, &path).with_context(|| format!("Не удалось сохранить {}", path.display()))
    }

    /// The next larger or smaller text, `None` at the end of the list.
    pub fn next_text_size(&self, larger: bool) -> Option<u32> {
        if larger {
            TEXT_SIZES.into_iter().find(|size| *size > self.text_size)
        } else {
            TEXT_SIZES.into_iter().rev().find(|size| *size < self.text_size)
        }
    }

    fn inpx_magnet(&self) -> Option<&str> {
        let inpx = self.inpx_path.trim();
        inpx.get(..7).is_some_and(|start| start.eq_ignore_ascii_case("magnet:")).then_some(inpx)
    }

    /// Whether the catalogue comes from another torrent than the books.
    pub fn has_separate_catalog(&self) -> bool {
        self.inpx_magnet().is_some()
    }

    /// The torrent with the catalogue. `None` when the catalogue is a file.
    pub fn catalog_magnet(&self) -> Option<&str> {
        let own = Some(self.magnet.as_str()).filter(|magnet| !magnet.is_empty());
        self.inpx_magnet().or(own.filter(|_| self.inpx_path.trim().is_empty()))
    }

    /// The same library with a newer catalogue.
    pub fn with_catalog_magnet(&self, magnet: String) -> Self {
        let mut config = self.clone();
        *if self.has_separate_catalog() { &mut config.inpx_path } else { &mut config.magnet } = magnet;
        config
    }

    /// Whether anything has to come from a torrent.
    pub fn needs_server(&self) -> bool {
        !self.magnet.is_empty() || self.has_separate_catalog()
    }

    pub fn info_hash(&self) -> Result<String> {
        parse_info_hash(&self.magnet)
    }
}

pub fn parse_info_hash(magnet: &str) -> Result<String> {
    const MARKER: &str = "xt=urn:btih:";
    let text = magnet.trim().replace("%3A", ":").replace("%3a", ":");
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("magnet:?")
        && let Some(at) = lower.find(MARKER)
    {
        let hash: String =
            lower[at + MARKER.len()..].chars().take_while(char::is_ascii_alphanumeric).collect();
        if hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(hash);
        }
    }
    bail!("Некорректная magnet-ссылка: нужен вид magnet:?xt=urn:btih:<40 символов>")
}

/// One folder for every file the application owns: `HOMELIB_HOME`, or the one next to a portable exe.
/// `None` when they belong in the user's profile.
fn home() -> Option<PathBuf> {
    let chosen = std::env::var_os("HOMELIB_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    chosen.or_else(|| cfg!(feature = "portable").then(|| portable_home(std::env::current_exe().ok())))
}

/// A folder of its own, because the exe is often started right from the downloads.
fn portable_home(exe: Option<PathBuf>) -> PathBuf {
    exe.as_deref().and_then(Path::parent).unwrap_or(Path::new(".")).join("HomeLib-data")
}

fn config_file() -> PathBuf {
    home()
        .unwrap_or_else(|| dirs::config_dir().unwrap_or_else(|| ".".into()).join("homelib-rs"))
        .join("config.json")
}

pub fn data_dir() -> PathBuf {
    home().unwrap_or_else(|| dirs::data_local_dir().unwrap_or_else(|| ".".into()).join("homelib-rs"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalogue_is_in_the_torrent_a_file_or_another_torrent() {
        let config = |magnet: &str, inpx: &str| Config {
            magnet: magnet.into(),
            inpx_path: inpx.into(),
            ..Default::default()
        };
        let own = config("magnet:?a", "");
        assert_eq!((own.catalog_magnet(), own.needs_server()), (Some("magnet:?a"), true));
        assert_eq!(own.with_catalog_magnet("magnet:?c".into()).magnet, "magnet:?c");

        let file = config("magnet:?a", "D:\\книги.inpx");
        assert_eq!((file.catalog_magnet(), file.needs_server()), (None, true));
        assert!(!config("", "D:\\книги.inpx").needs_server());

        let other = config("magnet:?a", " Magnet:?b ");
        assert_eq!(other.catalog_magnet(), Some("Magnet:?b"));
        let newer = other.with_catalog_magnet("magnet:?c".into());
        assert_eq!((newer.magnet.as_str(), newer.inpx_path.as_str()), ("magnet:?a", "magnet:?c"));
        assert!(config("", "magnet:?b").needs_server());
    }

    #[test]
    fn text_grows_and_shrinks_within_the_list() {
        let next = |text_size, larger| Config { text_size, ..Default::default() }.next_text_size(larger);
        assert_eq!((next(100, false), next(100, true)), (None, Some(115)));
        assert_eq!((next(175, false), next(175, true)), (Some(150), None));
        // Settings of an older version have no size.
        assert_eq!(serde_json::from_str::<Config>("{}").unwrap().text_size, 100);
    }

    #[test]
    fn portable_files_are_next_to_the_exe_whatever_its_name() {
        let folder = Path::new("books").join("app");
        assert_eq!(portable_home(Some(folder.join("renamed.exe"))), folder.join("HomeLib-data"));
    }

    #[test]
    fn info_hash_is_read_from_plain_and_escaped_magnets() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        for magnet in [
            format!("magnet:?xt=urn:btih:{}&tr=http%3A%2F%2Fexample", hash.to_uppercase()),
            format!(" magnet:?dn=x&xt=urn%3Abtih%3A{hash} "),
        ] {
            assert_eq!(parse_info_hash(&magnet).unwrap(), hash);
        }
        assert_eq!(Config::default().info_hash().unwrap(), "3e97813a45bf53c8dbd174e51937de5a62569797");
        assert!(parse_info_hash("").is_err());
        assert!(parse_info_hash("magnet:?xt=urn:btih:1234").is_err());
        assert!(parse_info_hash(&format!("http://x/?xt=urn:btih:{hash}")).is_err());
    }
}
