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
    torrserve::{Client, TorrentFile, TorrentReader, reread_damaged},
};

/// 16 MB, far more than the directory of any library archive takes.
const DIRECTORY_BLOCKS: u64 = if cfg!(test) { 4 } else { 32 };

/// Nobody watches or cancels a book download, so it must not wait for peers forever.
/// A rare torrent took almost six minutes to be found.
const OPEN_TIMEOUT: Duration = Duration::from_secs(600);

/// So many failures in a row mean that the rest will fail too: a full disk or no peers.
const HOPELESS: usize = 5;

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
    let file = find_archive(&files, &request.archive)?;
    create_folder(dir)?;
    save_entry(&mut None, || client.reader(hash, file, job), &request.entry, &path, job)?;
    Ok(path)
}

/// What came out of [`download_all`].
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub saved: usize,
    pub failed: usize,
    /// The last thing that went wrong.
    pub error: Option<String>,
    /// Whether the rest was given up on.
    pub stopped: bool,
}

/// Saves many books one by one and tells `finished` the number of each request and whether it is saved.
/// A book that fails does not stop the others. Fails itself only when nothing could be started.
pub fn download_all(
    config: &Config,
    server: &Server,
    requests: &[Request],
    job: &Job,
    finished: impl FnMut(usize, bool),
) -> Result<Outcome> {
    let hash = config.info_hash()?;
    let client = &server.client;
    let files = client.open(&config.magnet, &hash, server.is_managed(), Some(OPEN_TIMEOUT), job)?;
    fetch_all(client, &files, &hash, &config.download_dir, requests, job, finished)
}

fn fetch_all(
    client: &Client,
    files: &[TorrentFile],
    hash: &str,
    dir: &Path,
    requests: &[Request],
    job: &Job,
    mut finished: impl FnMut(usize, bool),
) -> Result<Outcome> {
    create_folder(dir)?;
    // Books of one archive go together, so that its directory is read once.
    let mut order: Vec<usize> = (0..requests.len()).collect();
    order.sort_by_key(|i| &requests[*i].archive);
    job.stage("Скачивание книг");
    let mut outcome = Outcome::default();
    let mut done = 0;
    let mut in_a_row = 0;
    for books in order.chunk_by(|a, b| requests[*a].archive == requests[*b].archive) {
        let file = match find_archive(files, &requests[books[0]].archive) {
            Ok(file) => file,
            Err(e) => {
                outcome.failed += books.len();
                outcome.error = Some(format!("{e:#}"));
                books.iter().for_each(|i| finished(*i, false));
                done += books.len();
                continue;
            }
        };
        let mut zip = None;
        for &i in books {
            job.advance(done as u64, requests.len() as u64, false);
            if job.is_cancelled() {
                return Ok(outcome);
            }
            let path = dir.join(&requests[i].file_name);
            let result = if path.is_file() {
                Ok(())
            } else {
                save_entry(&mut zip, || client.reader(hash, file, job), &requests[i].entry, &path, job)
            };
            // An interrupted book did not fail.
            if result.is_err() && job.is_cancelled() {
                return Ok(outcome);
            }
            done += 1;
            finished(i, result.is_ok());
            match result {
                Ok(()) => {
                    outcome.saved += 1;
                    in_a_row = 0;
                }
                Err(e) => {
                    log::warn!("{}: {e:#}", requests[i].file_name);
                    outcome.failed += 1;
                    outcome.error = Some(format!("{e:#}"));
                    in_a_row += 1;
                    if in_a_row == HOPELESS || client.echo().is_err() {
                        outcome.stopped = true;
                        return Ok(outcome);
                    }
                }
            }
        }
    }
    Ok(outcome)
}

fn find_archive<'a>(files: &'a [TorrentFile], name: &str) -> Result<&'a TorrentFile> {
    files
        .iter()
        .find(|f| f.path.rsplit(['/', '\\']).next() == Some(name))
        .with_context(|| format!("В раздаче нет архива {name}"))
}

fn create_folder(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("Не удалось создать папку {}", dir.display()))
}

/// Saves one entry. `zip` keeps the archive open for the next one.
fn save_entry(
    zip: &mut Option<Archive>,
    reader: impl Fn() -> TorrentReader,
    entry: &str,
    path: &Path,
    job: &Job,
) -> Result<()> {
    let found = reread_damaged(job, || {
        let mut open = match zip.take() {
            Some(open) => open,
            None => open_archive(reader())?,
        };
        // The list of files was read without errors, so asking again would not help.
        let Some(index) = open.index_for_name(entry) else {
            *zip = Some(open);
            return Ok(false);
        };
        let mut partial = tempfile_in(path)?;
        // After an error the archive is dropped together with the damaged data it remembers.
        extract(&mut open, index, &mut partial.file)?;
        *zip = Some(open);
        partial.persist(path)?;
        Ok(true)
    })?;
    if !found {
        bail!("В архиве нет файла {entry}");
    }
    Ok(())
}

type Archive = zip::ZipArchive<TorrentReader>;

fn open_archive(archive: TorrentReader) -> Result<Archive> {
    // With a damaged end the directory would be searched for through the whole archive.
    let allowance = archive.allowance();
    allowance.store(DIRECTORY_BLOCKS, Ordering::Relaxed);
    let zip = zip::ZipArchive::new(archive).context("Не удалось прочитать архив из раздачи")?;
    allowance.store(u64::MAX, Ordering::Relaxed);
    Ok(zip)
}

fn extract(zip: &mut Archive, index: usize, output: &mut impl Write) -> Result<()> {
    // The checksum stored in the archive is verified while reading.
    io::copy(&mut zip.by_index(index)?, output).context("Не удалось извлечь книгу")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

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

    /// What the server was asked for.
    type Seen = Arc<Mutex<Vec<String>>>;

    /// Three books in two archives, one of them not in its archive, and one in an archive the torrent lacks.
    fn several() -> (Client, Vec<TorrentFile>, Seen, Vec<Request>) {
        let first = archive(&[("1.fb2", b"one"), ("2.fb2", b"two")]).into_inner();
        let second = archive(&[("3.fb2", b"three")]).into_inner();
        let (url, seen) = fake_damaged(vec![("a.zip", first), ("b.zip", second)], 0, 0);
        let client = Client::new(&url).unwrap();
        let files = client.open("magnet:?x", "h", false, None, &Job::default()).unwrap();
        let request = |archive: &str, number: &str| Request {
            archive: archive.into(),
            entry: format!("{number}.fb2"),
            file_name: format!("book {number}.fb2"),
        };
        let requests = [("a.zip", "1"), ("b.zip", "3"), ("c.zip", "9"), ("a.zip", "7"), ("a.zip", "2")];
        (client, files, seen, requests.map(|(archive, number)| request(archive, number)).into())
    }

    #[test]
    fn many_books_survive_the_ones_that_fail() {
        let (client, files, seen, mut requests) = several();
        let dir = tempfile::tempdir().unwrap();
        let mut finished = Vec::new();
        let outcome = fetch_all(&client, &files, "h", dir.path(), &requests, &Job::default(), |i, ok| {
            finished.push((i, ok))
        })
        .unwrap();
        assert_eq!((outcome.saved, outcome.failed, outcome.stopped), (3, 2, false));
        finished.sort();
        assert_eq!(finished, [(0, true), (1, true), (2, false), (3, false), (4, true)]);
        assert_eq!(fs::read(dir.path().join("book 2.fb2")).unwrap(), b"two");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3, "no partial file is left");

        // Without the failures each archive is opened once, and saved books are not read again.
        requests.retain(|request| ["1.fb2", "2.fb2"].contains(&request.entry.as_str()));
        let ranges = || seen.lock().unwrap().iter().filter(|r| r.contains("/stream")).count();
        let (other, before) = (tempfile::tempdir().unwrap(), ranges());
        for _ in 0..2 {
            let outcome =
                fetch_all(&client, &files, "h", other.path(), &requests, &Job::default(), |_, _| {});
            assert_eq!(outcome.unwrap().saved, 2);
        }
        assert_eq!(ranges() - before, 1);

        // A book the archive lacks is not asked for again and again.
        let (lacking, before) = ([requests[0].clone()], ranges());
        let lacking =
            lacking.map(|request| Request { entry: "7.fb2".into(), file_name: "7".into(), ..request });
        let outcome = fetch_all(&client, &files, "h", other.path(), &lacking, &Job::default(), |_, _| {});
        assert_eq!(outcome.unwrap().error.unwrap(), "В архиве нет файла 7.fb2");
        assert_eq!(ranges() - before, 1);
    }

    #[test]
    fn many_books_can_be_cancelled_and_hopeless_ones_are_given_up_on() {
        let (client, files, _, requests) = several();
        let dir = tempfile::tempdir().unwrap();
        let job = Job::default();
        let outcome = fetch_all(&client, &files, "h", dir.path(), &requests, &job, |_, _| job.cancel());
        assert_eq!(outcome.unwrap(), Outcome { saved: 1, ..Default::default() });
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        let missing: Vec<_> =
            (0..8).map(|i| Request { file_name: format!("{i}"), ..requests[3].clone() }).collect();
        let outcome =
            fetch_all(&client, &files, "h", dir.path(), &missing, &Job::default(), |_, _| {}).unwrap();
        assert_eq!((outcome.saved, outcome.failed, outcome.stopped), (0, HOPELESS, true));
    }
}
