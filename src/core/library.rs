//! Getting the collection: from the local cache, a user-supplied INPX, or the torrent.

use std::{
    fs::{self, File},
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};

use super::{
    catalog::Catalog,
    config::{Config, data_dir, parse_info_hash},
    inpx,
    progress::Job,
    server::{Server, tempfile_in},
    torrserve::reread_damaged,
};

/// Whether the list of books of this library is already on disk.
pub fn is_cached(config: &Config) -> bool {
    catalog_hash(config).is_ok_and(|hash| cache_path(&hash).exists())
}

fn catalog_hash(config: &Config) -> Result<String> {
    parse_info_hash(config.catalog_magnet().unwrap_or_default())
}

fn cache_path(hash: &str) -> PathBuf {
    data_dir().join("inpx").join(format!("{hash}.inpx"))
}

/// The collection if it can be opened without the network.
pub fn open_local(config: &Config, job: &Job) -> Result<Option<Catalog>> {
    let custom = config.inpx_path.trim();
    if !custom.is_empty() && !config.has_separate_catalog() {
        return parse(Path::new(custom), job).map(Some);
    }
    let cached = cache_path(&catalog_hash(config)?);
    if !cached.exists() {
        return Ok(None);
    }
    match parse(&cached, job) {
        Ok(catalog) => Ok(Some(catalog)),
        Err(e) if job.is_cancelled() => Err(e),
        // The cache can always be fetched again.
        Err(e) => {
            log::warn!("cached INPX: {e:#}");
            Ok(None)
        }
    }
}

/// Fetches the INPX from the torrent, replaces the cached copy and opens it.
pub fn fetch(config: &Config, server: &Server, job: &Job) -> Result<Catalog> {
    let hash = catalog_hash(config)?;
    let magnet = config.catalog_magnet().unwrap_or_default();
    job.stage("Поиск раздачи");
    let files = server.client.open(magnet, &hash, server.is_managed(), None, job)?;
    let file = files
        .iter()
        .find(|f| f.path.to_ascii_lowercase().ends_with(".inpx"))
        .context("В раздаче нет каталога INPX. Если он в другой раздаче, укажите её magnet-ссылку в поле «Каталог INPX отдельно»")?;

    let path = cache_path(&hash);
    fs::create_dir_all(path.parent().unwrap())?;
    reread_damaged(job, || {
        job.stage("Скачивание списка книг");
        let mut reader = server.client.reader(&hash, file, job);
        let mut partial = tempfile_in(&path)?;
        let mut buffer = vec![0; 512 * 1024];
        let mut done = 0;
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            partial.file.write_all(&buffer[..count])?;
            done += count as u64;
            job.advance(done, file.length, true);
        }
        // Parsing verifies checksums; only a good catalogue replaces the cached one.
        let catalog = parse(partial.path(), job)?;
        partial.persist(&path)?;
        Ok(catalog)
    })
}

fn parse(path: &Path, job: &Job) -> Result<Catalog> {
    job.stage("Чтение списка книг с диска");
    let file = File::open(path).with_context(|| format!("Не удалось открыть {}", path.display()))?;
    inpx::read(BufReader::new(file), job)
}
