//! Settings file and the directories the application owns.

use std::{fs, path::PathBuf};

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
    /// Optional corrected INPX used instead of the one in the torrent.
    pub inpx_path: String,
    pub download_dir: PathBuf,
    pub dark: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server_mode: ServerMode::Managed,
            server_url: DEFAULT_SERVER_URL.into(),
            magnet: DEFAULT_MAGNET.into(),
            inpx_path: String::new(),
            download_dir: dirs::download_dir().unwrap_or_else(|| PathBuf::from(".")).join("HomeLib"),
            dark: true,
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
        fs::create_dir_all(path.parent().unwrap())?;
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        fs::rename(&temporary, &path).with_context(|| format!("Не удалось сохранить {}", path.display()))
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

/// `HOMELIB_HOME` moves every file the application owns, for portable use and for tests.
fn home() -> Option<PathBuf> {
    std::env::var_os("HOMELIB_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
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
