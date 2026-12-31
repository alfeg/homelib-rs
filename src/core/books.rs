//! Fetching single books out of the archives in the torrent.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};

use super::{
    catalog::Book,
    config::Config,
    progress::Job,
    server::{Server, tempfile_in},
    torrserve::{Client, TorrentReader, reread_damaged},
};

/// 16 MB, far more than the directory of any library archive takes.
const DIRECTORY_BLOCKS: u64 = if cfg!(test) { 4 } else { 32 };

/// Nobody watches or cancels a book download, so it must not wait for peers forever.
/// A rare torrent took almost six minutes to be found.
const OPEN_TIMEOUT: Duration = Duration::from_secs(600);

/// What is needed to fetch a book, detached from the catalogue.
#[derive(Clone, Debug)]
pub struct Request {
    pub archive: String,
    pub entry: String,
    pub file_name: String,
}

impl Request {
    pub fn new(book: &Book) -> Self {
        Self { archive: book.archive().into(), entry: book.entry_name(), file_name: file_name(book) }
    }
}

/// `Authors - Title [file].ext`. The library file name keeps editions of one book apart.
pub fn file_name(book: &Book) -> String {
    let stem = match (book.authors(), book.title()) {
        ("", title) => title.to_owned(),
        (authors, title) => format!("{authors} - {title}"),
    };
    let stem: String = clean(&stem).chars().take(110).collect();
    format!("{} [{}].{}", stem.trim(), clean(book.file()), clean(book.ext()))
}

/// Replaces what Windows forbids in names. The result never contains a path separator.
fn clean(value: &str) -> String {
    value.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect()
}

/// Saves the book into the download folder and returns its path.
pub fn download(config: &Config, server: &Server, request: &Request, job: &Job) -> Result<PathBuf> {
    let hash = config.info_hash()?;
    fetch(&server.client, &config.magnet, &hash, server.is_managed(), &config.download_dir, request, job)
}

fn fetch(
    client: &Client,
    magnet: &str,
    hash: &str,
    save: bool,
    dir: &Path,
    request: &Request,
    job: &Job,
) -> Result<PathBuf> {
    let path = dir.join(&request.file_name);
    let files = client.open(magnet, hash, save, Some(OPEN_TIMEOUT), job)?;
    let file = files
        .iter()
        .find(|f| f.path.rsplit(['/', '\\']).next() == Some(request.archive.as_str()))
        .with_context(|| format!("В раздаче нет архива {}", request.archive))?;
    fs::create_dir_all(dir).with_context(|| format!("Не удалось создать папку {}", dir.display()))?;
    reread_damaged(job, || {
        let mut partial = tempfile_in(&path)?;
        extract(client.reader(hash, file, job), &request.entry, &mut partial.file)?;
        partial.persist(&path)
    })?;
    Ok(path)
}

fn extract(archive: TorrentReader, entry: &str, output: &mut impl Write) -> Result<()> {
    // With a damaged end the directory would be searched for through the whole archive.
    let allowance = archive.allowance();
    allowance.store(DIRECTORY_BLOCKS, Ordering::Relaxed);
    let mut zip = zip::ZipArchive::new(archive).context("Не удалось прочитать архив из раздачи")?;
    allowance.store(u64::MAX, Ordering::Relaxed);
    let Some(index) = zip.index_for_name(entry) else {
        bail!("В архиве нет файла {entry}");
    };
    // The checksum stored in the archive is verified while reading.
    io::copy(&mut zip.by_index(index)?, output).context("Не удалось извлечь книгу")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        inpx::{
            self,
            tests::{archive, line},
        },
        torrserve::tests::fake_damaged,
    };

    #[test]
    fn a_book_goes_from_the_torrent_to_the_folder() {
        let row = line(&["Пушкин,А/С,", "", "Кто: \"я\"?", "", "", "42", "5", "42", "0", "fb2", "", "ru"]);
        let catalog = inpx::read(archive(&[("fb2-1.inp", row.as_bytes())]), &Job::default()).unwrap();
        let request = Request::new(&catalog.book(0));
        assert_eq!(request.file_name, "А_С Пушкин - Кто_ _я__ [42].fb2");

        // Incompressible, so that the archive has many blocks.
        let mut state = 1u64;
        let other: Vec<u8> = (0..6_000_000)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (state >> 56) as u8
            })
            .collect();
        let books = archive(&[("41.fb2", &other), ("42.fb2", b"<book>")]).into_inner();
        // A similarly named archive must not be picked.
        // The first reply is damaged, so the book must be read again.
        let (url, seen) =
            fake_damaged(vec![("lib/x-fb2-1.zip", b"no".to_vec()), ("lib/fb2-1.zip", books)], 0, 1);
        let dir = tempfile::tempdir().unwrap();
        let get = |request: &Request| {
            let client = Client::new(&url).unwrap();
            fetch(&client, "magnet:?x", "h", false, dir.path(), request, &Job::default())
        };
        assert_eq!(fs::read(get(&request).unwrap()).unwrap(), b"<book>");
        let ranges = seen.lock().unwrap().iter().filter(|r| r.contains("/stream")).count();
        assert!(ranges <= 8, "the archive is not searched through: {ranges} blocks");

        let missing = Request { entry: "43.fb2".into(), file_name: "43.fb2".into(), ..request };
        assert!(get(&missing).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no partial file is left");
    }
}
