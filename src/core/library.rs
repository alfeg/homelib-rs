//! Getting the catalogues: from the local cache, a user-supplied INPX, or the torrent.

use std::{
    fs::{self, File},
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result};

use super::{
    catalog::{Builder, Catalog, Source},
    config::{Config, Library, data_dir, parse_info_hash},
    inpx::{self, Inpx},
    journal,
    progress::Job,
    server::tempfile_in,
    torrserve::{Client, reread_damaged},
};

/// Whether the list of books of this library is already on disk.
pub fn is_cached(library: &Library) -> bool {
    catalog_hash(library).is_ok_and(|hash| cache_path(&hash).exists())
}

fn catalog_hash(library: &Library) -> Result<String> {
    parse_info_hash(library.catalog_magnet().unwrap_or_default())
}

fn cache_path(hash: &str) -> PathBuf {
    data_dir().join("inpx").join(format!("{hash}.inpx"))
}

/// What can be shown without the network.
#[derive(Default)]
pub struct Opened {
    /// The books of every library that could be opened, `None` without any.
    pub catalog: Option<Catalog>,
    /// Libraries whose list of books has to be fetched first.
    pub missing: Vec<Library>,
    /// Why some of the others are not there.
    pub errors: Vec<String>,
}

/// Opens the libraries the user wants to see, as one catalogue.
pub fn open_local(config: &Config, job: &Job) -> Result<Opened> {
    let mut opened = Opened::default();
    let mut builder = Builder::new(0);
    let several = config.shown().count() > 1;
    for library in config.shown() {
        let title = library.title();
        job.stage(if several {
            format!("Чтение списка книг: {title}")
        } else {
            "Чтение списка книг с диска".into()
        });
        match load_local(library, job) {
            Ok(Some(inpx)) => {
                let source = Source {
                    title,
                    magnet: library.magnet.as_str().into(),
                    restore: library.restore,
                    ..Default::default()
                };
                let before = builder.len();
                inpx::append(&mut builder, &inpx, source, job)?;
                journal::note(format!(
                    "Открыта библиотека {}\nКниг: {}, кроме тех, что есть в библиотеках выше",
                    library.title(),
                    builder.len() - before
                ));
            }
            Ok(None) => opened.missing.push(library.clone()),
            Err(e) => {
                job.check()?;
                journal::error(format!("Не открыта библиотека {title}\n{e:#}"));
                opened.errors.push(if several { format!("{title}: {e:#}") } else { format!("{e:#}") });
            }
        }
    }
    opened.catalog = (!builder.is_empty()).then(|| builder.finish());
    Ok(opened)
}

fn load_local(library: &Library, job: &Job) -> Result<Option<Inpx>> {
    let custom = library.inpx_path.trim();
    if !custom.is_empty() && !library.has_separate_catalog() {
        return load(Path::new(custom), job).map(Some);
    }
    let cached = cache_path(&catalog_hash(library)?);
    if !cached.exists() {
        return Ok(None);
    }
    match load(&cached, job) {
        Ok(inpx) => Ok(Some(inpx)),
        Err(e) if job.is_cancelled() => Err(e),
        // The cache can always be fetched again.
        Err(e) => {
            journal::error(format!(
                "Сохранённый каталог повреждён, нужно скачать заново: {}\n{e:#}",
                library.title()
            ));
            Ok(None)
        }
    }
}

/// Fetches the INPX from the torrent and replaces the cached copy. `save` keeps the torrent in the list of
/// the server, `timeout` limits the search for somebody who shares it.
pub fn fetch(
    library: &Library,
    client: &Client,
    save: bool,
    timeout: Option<Duration>,
    job: &Job,
) -> Result<()> {
    let hash = catalog_hash(library)?;
    let magnet = library.catalog_magnet().unwrap_or_default();
    job.stage("Поиск раздачи");
    let files = client.open(magnet, &hash, save, timeout, job)?;
    let file = files
        .iter()
        .find(|f| f.path.to_ascii_lowercase().ends_with(".inpx"))
        .context("В раздаче нет каталога INPX. Если он в другой раздаче, укажите её magnet-ссылку в поле «Каталог INPX отдельно»")?;

    let path = cache_path(&hash);
    fs::create_dir_all(path.parent().unwrap())?;
    reread_damaged(&format!("каталог {}", library.title()), job, || {
        job.stage("Скачивание списка книг");
        let mut reader = client.reader(&hash, file, job);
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
        // Loading verifies checksums; only a good catalogue replaces the cached one.
        load(partial.path(), job)?;
        partial.persist(&path)
    })
}

fn load(path: &Path, job: &Job) -> Result<Inpx> {
    let file = File::open(path).with_context(|| format!("Не удалось открыть {}", path.display()))?;
    inpx::load(BufReader::new(file), job)
}
