//! Fetching single books out of the archives in the torrent.

use std::{
    fmt, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result};
use sevenz_rust2::{ArchiveReader, Password};

use super::{
    catalog::Book,
    config::parse_info_hash,
    journal,
    progress::Job,
    restore::{self, Picture, Restored, SEVEN_ZIP},
    server::{Partial, Server, tempfile_in},
    torrserve::{Client, TorrentFile, TorrentReader, reread_damaged},
};

/// 16 MB, far more than the directory of any library archive takes.
const DIRECTORY_BLOCKS: u64 = if cfg!(test) { 4 } else { 32 };

/// 1 GB. Known 7z libraries need 256 MB for a book.
const MEMORY_LIMIT_KB: usize = 1024 * 1024;

/// Nobody watches or cancels a book download, so it must not wait for peers forever.
/// A rare torrent took almost six minutes to be found.
const OPEN_TIMEOUT: Duration = Duration::from_secs(600);

/// So many failures in a row mean that the rest of the library will fail too: a full disk or no peers.
const HOPELESS: usize = 5;

/// What is needed to fetch a book, detached from the catalogue.
#[derive(Clone, Debug)]
pub struct Request {
    /// What the user calls the library.
    pub library: String,
    /// The torrent with the archive.
    pub magnet: Arc<str>,
    pub archive: String,
    pub entry: String,
    pub file_name: String,
    /// Whether to put the book together if it was taken apart.
    pub restore: bool,
}

impl Request {
    pub fn new(book: &Book) -> Self {
        Self {
            library: book.library().into(),
            magnet: book.magnet().clone(),
            archive: book.archive().into(),
            entry: book.entry_name(),
            file_name: file_name(book),
            restore: book.restore(),
        }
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

/// Saves the book into the folder and returns its path.
pub fn download(folder: &Path, server: &Server, request: &Request, job: &Job) -> Result<PathBuf> {
    fetch(&server.client, server.is_managed(), folder, request, job)
}

fn fetch(client: &Client, save: bool, dir: &Path, request: &Request, job: &Job) -> Result<PathBuf> {
    let mut place = None;
    let result = fetch_one(client, save, dir, request, &mut place, job);
    let path = dir.join(&request.file_name);
    let (place, cost) = place.map(|(place, meter)| (place, meter.cost(&path))).unzip();
    record(request, place.as_deref(), cost.as_deref(), &result);
    result.map(|_| path)
}

/// Tells how much was downloaded for a book.
struct Meter {
    client: Client,
    hash: String,
    job: Job,
    received: u64,
    /// `None` when the server did not answer.
    downloaded: Option<u64>,
}

impl Meter {
    fn start(client: &Client, hash: &str, job: &Job) -> Self {
        Self {
            client: client.clone(),
            hash: hash.to_owned(),
            job: job.clone(),
            received: job.received(),
            downloaded: client.downloaded(hash).ok(),
        }
    }

    /// Lines for the journal. `path` is where the book is, if it is saved.
    fn cost(self, path: &Path) -> String {
        let mut lines = Vec::new();
        if let Ok(file) = path.metadata() {
            lines.push(format!("Размер книги: {}", size(file.len())));
        }
        lines.push(format!("Прочитано из раздачи: {}", size(self.job.received() - self.received)));
        // TorrServe takes whole pieces and some in advance. It counts per torrent, not per reader, so books
        // that are downloaded at the same time are in the number too.
        if let (Some(before), Some(after)) = (self.downloaded, self.client.downloaded(&self.hash).ok()) {
            let downloaded = after.checked_sub(before).unwrap_or(after);
            lines.push(format!("TorrServe скачал за это время: {}", size(downloaded)));
        }
        lines.join("\n")
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} Б"),
        1_000..1_000_000 => format!("{} КБ", bytes.div_ceil(1_000)),
        _ => format!("{:.1} МБ", bytes as f64 / 1e6).replace('.', ","),
    }
}

/// Puts the result into the journal. `place` is the path of the archive in the torrent, once it is found.
fn record(request: &Request, place: Option<&str>, cost: Option<&str>, result: &Result<Remark>) {
    let Request { library, archive, entry, file_name, .. } = request;
    let place = place.unwrap_or(archive);
    let mut source = format!("Библиотека: {library}\nАрхив в раздаче: {place}\nФайл в архиве: {entry}");
    if let Some(cost) = cost {
        source = format!("{source}\n{cost}");
    }
    match result {
        Ok(None) => journal::note(format!("Книга скачана: {file_name}\n{source}")),
        Ok(Some(remark)) => journal::note(format!("Книга скачана: {file_name}\n{remark}\n{source}")),
        Err(e) => journal::error(format!("Книга не скачана: {file_name}\nПричина: {e:#}\n{source}")),
    }
}

fn fetch_one(
    client: &Client,
    save: bool,
    dir: &Path,
    request: &Request,
    place: &mut Option<(String, Meter)>,
    job: &Job,
) -> Result<Remark> {
    let hash = &parse_info_hash(&request.magnet)?;
    let files = client.open(&request.magnet, hash, save, Some(OPEN_TIMEOUT), job)?;
    let file = find_archive(&files, &request.archive)?;
    *place = Some((file.path.clone(), Meter::start(client, hash, job)));
    create_folder(dir)?;
    Shelf::new(client, hash, &files, file, job).save(request, &dir.join(&request.file_name))
}

/// What came out of [`download_all`].
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub saved: usize,
    pub failed: usize,
    /// The last thing that went wrong.
    pub error: Option<String>,
    /// Whether some were given up on.
    pub stopped: bool,
}

/// Saves many books one by one and tells `finished` the number of each request and whether it is saved.
/// A book that fails does not stop the others. Fails itself only when there is no folder for them.
pub fn download_all(
    folder: &Path,
    server: &Server,
    requests: &[Request],
    job: &Job,
    finished: impl FnMut(usize, bool),
) -> Result<Outcome> {
    fetch_all(&server.client, server.is_managed(), folder, requests, job, finished)
}

fn fetch_all(
    client: &Client,
    save: bool,
    dir: &Path,
    requests: &[Request],
    job: &Job,
    mut finished: impl FnMut(usize, bool),
) -> Result<Outcome> {
    create_folder(dir)?;
    // Books of one archive go together, so that its directory is read once.
    let place = |i: usize| (&requests[i].magnet, &requests[i].archive);
    let mut order: Vec<usize> = (0..requests.len()).collect();
    order.sort_by_key(|i| place(*i));
    let mut outcome = Outcome::default();
    let mut done = 0;
    let mut tell = |outcome: &mut Outcome, books: &[usize], result: Result<(), String>| {
        books.iter().for_each(|i| finished(*i, result.is_ok()));
        match result {
            Ok(()) => outcome.saved += books.len(),
            Err(error) => {
                outcome.failed += books.len();
                outcome.error = Some(error);
            }
        }
    };
    for library in order.chunk_by(|a, b| place(*a).0 == place(*b).0) {
        let magnet = place(library[0]).0;
        job.stage("Поиск раздачи");
        let opened = parse_info_hash(magnet)
            .and_then(|hash| Ok((client.open(magnet, &hash, save, Some(OPEN_TIMEOUT), job)?, hash)));
        if job.is_cancelled() {
            return Ok(outcome);
        }
        let (files, hash) = match opened {
            Ok(opened) => opened,
            Err(e) => {
                let (title, count) = (&requests[library[0]].library, library.len());
                journal::error(format!(
                    "Не открыта раздача библиотеки {title}\nПричина: {e:#}\nНе скачано книг: {count}"
                ));
                tell(&mut outcome, library, Err(format!("{e:#}")));
                done += library.len();
                if client.echo().is_err() {
                    outcome.stopped = true;
                    return Ok(outcome);
                }
                continue;
            }
        };
        job.stage("Скачивание книг");
        let mut in_a_row = 0;
        for books in library.chunk_by(|a, b| place(*a) == place(*b)) {
            let file = match find_archive(&files, place(books[0]).1) {
                Ok(file) => file,
                Err(e) => {
                    let result = Err(e);
                    books.iter().for_each(|i| record(&requests[*i], None, None, &result));
                    let Err(e) = result else { unreachable!() };
                    tell(&mut outcome, books, Err(format!("{e:#}")));
                    done += books.len();
                    continue;
                }
            };
            let mut shelf = Shelf::new(client, &hash, &files, file, job);
            for &i in books {
                job.advance(done as u64, requests.len() as u64, false);
                if job.is_cancelled() {
                    return Ok(outcome);
                }
                let path = dir.join(&requests[i].file_name);
                let meter = (!path.is_file()).then(|| Meter::start(client, &hash, job));
                let result = if meter.is_some() { shelf.save(&requests[i], &path) } else { Ok(None) };
                // An interrupted book did not fail.
                if result.is_err() && job.is_cancelled() {
                    return Ok(outcome);
                }
                done += 1;
                if let Some(meter) = meter {
                    record(&requests[i], Some(&file.path), Some(&meter.cost(&path)), &result);
                }
                let Err(e) = result else {
                    tell(&mut outcome, &[i], Ok(()));
                    in_a_row = 0;
                    continue;
                };
                tell(&mut outcome, &[i], Err(format!("{e:#}")));
                // Something wrong with one book says nothing about the next ones.
                if e.is::<Hopeless>() {
                    continue;
                }
                in_a_row += 1;
                if client.echo().is_err() {
                    outcome.stopped = true;
                    return Ok(outcome);
                }
                if in_a_row == HOPELESS {
                    outcome.stopped = true;
                    break;
                }
            }
            if in_a_row == HOPELESS {
                break;
            }
        }
    }
    Ok(outcome)
}

/// Catalogues do not tell ZIP from 7z. Beside 7z books there can be folders with pictures, in ZIP
/// archives of the same names, so the archive closest to the top is the one with books.
fn find_archive<'a>(files: &'a [TorrentFile], name: &str) -> Result<&'a TorrentFile> {
    let stem = |name: &str| name.strip_suffix(".zip").or(name.strip_suffix(".7z")).map(str::to_owned);
    let wanted = stem(name);
    files
        .iter()
        .filter_map(|file| {
            let mut parts = file.path.rsplit(['/', '\\']);
            let found = parts.next()?;
            let fits = found == name || wanted.is_some() && stem(found) == wanted;
            fits.then(|| ((parts.count(), found != name), file))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, file)| file)
        .with_context(|| format!("В раздаче нет архива {name}"))
}

fn create_folder(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("Не удалось создать папку {}", dir.display()))
}

/// What asking the torrent again would not change.
#[derive(Debug)]
struct Hopeless(String);

impl fmt::Display for Hopeless {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Hopeless {}

/// Something to know about a book that is saved.
type Remark = Option<String>;

/// An archive of the torrent, which stays open between reads.
struct Source<'a> {
    client: &'a Client,
    hash: &'a str,
    file: &'a TorrentFile,
    job: &'a Job,
    archive: Option<Archive>,
}

impl<'a> Source<'a> {
    fn new(client: &'a Client, hash: &'a str, file: &'a TorrentFile, job: &'a Job) -> Self {
        Self { client, hash, file, job, archive: None }
    }

    /// Writes the entry into what `output` makes, which is made again after every damaged read.
    fn read<W: Write>(&mut self, entry: &str, output: impl Fn() -> Result<W>) -> Result<W> {
        let Self { client, hash, file, job, archive } = self;
        let mut attempt = || -> Result<W> {
            let mut current = match archive.take() {
                Some(current) => current,
                None => Archive::open(client.reader(hash, file, job), file)?,
            };
            let mut output = output()?;
            let result = current.extract(entry, &mut output);
            // After other errors the archive is dropped together with the damaged data it remembers.
            if result.as_ref().err().is_none_or(|e| e.is::<Hopeless>()) {
                *archive = Some(current);
            }
            result.map(|_| output)
        };
        reread_damaged(entry, job, || match attempt() {
            Err(e) if e.is::<Hopeless>() => Ok(Err(e)),
            result => result.map(Ok),
        })?
    }
}

/// An archive with books and, in torrents repacked for FLibrary, those with their pictures.
struct Shelf<'a> {
    books: Source<'a>,
    covers: Option<Source<'a>>,
    images: Option<Source<'a>>,
}

impl<'a> Shelf<'a> {
    fn new(
        client: &'a Client,
        hash: &'a str,
        files: &'a [TorrentFile],
        file: &'a TorrentFile,
        job: &'a Job,
    ) -> Self {
        let (folder, name) = file.path.rsplit_once('/').unwrap_or(("", &file.path));
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let pictures = |kind: &str| {
            let path = format!("{folder}/{kind}/{stem}.zip");
            let file = files.iter().find(|file| file.path == path.trim_start_matches('/'))?;
            Some(Source::new(client, hash, file, job))
        };
        Self {
            books: Source::new(client, hash, file, job),
            covers: pictures("covers"),
            images: pictures("images"),
        }
    }

    fn save(&mut self, request: &Request, path: &Path) -> Result<Remark> {
        let mut partial = self.books.read(&request.entry, || tempfile_in(path))?;
        let mut remark = None;
        if request.restore {
            if let Some(Restored { book, lost }) = self.restore(&request.entry, &partial)? {
                // Both have the same name, so the first one has to go before the second appears.
                drop(partial);
                partial = tempfile_in(path)?;
                partial.write_all(&book)?;
                remark = Some(match lost {
                    0 => "Собрана из переупакованной раздачи".to_owned(),
                    lost => format!("Собрана из переупакованной раздачи, не хватает картинок: {lost}"),
                });
            }
        } else if request.entry.to_lowercase().ends_with(".epub") && starts_with(partial.path(), SEVEN_ZIP)? {
            remark = Some(
                "Это архив 7z, а не EPUB. Читалки откроют книгу, если включить сборку книг в настройках библиотеки"
                    .to_owned(),
            );
        }
        partial.persist(path)?;
        Ok(remark)
    }

    /// The book put together, `None` when it is whole already.
    fn restore(&mut self, entry: &str, partial: &Partial) -> Result<Option<Restored>> {
        let (name, ext) = entry.rsplit_once('.').unwrap_or((entry, ""));
        let Self { covers, images, .. } = self;
        let has_pictures = covers.is_some() || images.is_some();
        let mut find = |picture: Picture| {
            let (source, entry) = match picture {
                Picture::Cover => (&mut *covers, name.to_owned()),
                Picture::Number(number) => (&mut *images, format!("{name}/{number}")),
            };
            let Some(source) = source else { return Ok(None) };
            match source.read(&entry, || Ok(Vec::new())) {
                Ok(picture) => Ok(Some(picture)),
                Err(e) if e.is::<Hopeless>() => Ok(None),
                Err(e) => Err(e),
            }
        };
        if ext.eq_ignore_ascii_case("epub") && starts_with(partial.path(), SEVEN_ZIP)? {
            restore::epub(&fs::read(partial.path())?, MEMORY_LIMIT_KB, &mut find).map(Some)
        } else if ext.eq_ignore_ascii_case("fb2") && has_pictures {
            restore::fb2(&fs::read(partial.path())?, &mut find)
        } else {
            Ok(None)
        }
    }
}

fn starts_with(path: &Path, signature: &[u8]) -> Result<bool> {
    let mut start = Vec::new();
    fs::File::open(path)?.take(signature.len() as u64).read_to_end(&mut start)?;
    Ok(start == signature)
}

enum Archive {
    Zip(zip::ZipArchive<TorrentReader>),
    SevenZ(Box<ArchiveReader<TorrentReader>>),
}

impl Archive {
    fn open(reader: TorrentReader, file: &TorrentFile) -> Result<Self> {
        const FAILED: &str = "Не удалось прочитать архив из раздачи";
        // With a damaged end the directory would be searched for through the whole archive.
        let allowance = reader.allowance();
        allowance.store(DIRECTORY_BLOCKS, Ordering::Relaxed);
        let archive = if file.path.ends_with(".7z") {
            ArchiveReader::new_with_memory_limit(reader, Password::empty(), MEMORY_LIMIT_KB)
                .map(|archive| Self::SevenZ(Box::new(archive)))
                .map_err(|e| explain(e, FAILED))?
        } else {
            Self::Zip(zip::ZipArchive::new(reader).context(FAILED)?)
        };
        allowance.store(u64::MAX, Ordering::Relaxed);
        Ok(archive)
    }

    /// The checksum stored in the archive is verified while reading.
    fn extract(&mut self, entry: &str, output: &mut impl Write) -> Result<()> {
        const FAILED: &str = "Не удалось извлечь книгу";
        // The list of files was read without errors, so the book is really not there.
        let missing = || Hopeless(format!("В архиве нет файла {entry}"));
        match self {
            Self::Zip(zip) => {
                let index = zip.index_for_name(entry).ok_or_else(missing)?;
                io::copy(&mut zip.by_index(index)?, output).context(FAILED)?;
            }
            Self::SevenZ(archive) => {
                let book = archive.read_file(entry).map_err(|e| match e {
                    sevenz_rust2::Error::FileNotFound => missing().into(),
                    e => explain(e, FAILED),
                })?;
                output.write_all(&book).context(FAILED)?;
            }
        }
        Ok(())
    }
}

/// The library hides the cause of its errors, and [`reread_damaged`] looks for it.
fn explain(error: sevenz_rust2::Error, failed: &'static str) -> anyhow::Error {
    use sevenz_rust2::Error::*;
    match error {
        Io(e, _) | MaybeBadPassword(e) => anyhow::Error::new(e).context(failed),
        UnsupportedCompressionMethod(_) | MaxMemLimited { .. } | PasswordRequired => {
            Hopeless(format!("{failed}: такие архивы 7z не поддерживаются ({error})")).into()
        }
        e => anyhow::Error::new(e).context(failed),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod, SourceReader};

    use super::*;
    use crate::core::{
        inpx::tests::{archive, line, read},
        torrserve::tests::fake_damaged,
    };

    #[test]
    fn a_book_goes_from_the_torrent_to_the_folder() {
        let row = line(&["Пушкин,А/С,", "", "Кто: \"я\"?", "", "", "42", "5", "42", "0", "fb2", "", "ru"]);
        let catalog = read(archive(&[("fb2-1.inp", row.as_bytes())]), &Job::default()).unwrap();
        let request = Request { magnet: MAGNET.into(), ..Request::new(&catalog.book(0)) };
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
            fetch(&client, false, dir.path(), request, &Job::default())
        };
        assert_eq!(fs::read(get(&request).unwrap()).unwrap(), b"<book>");
        let ranges = seen.lock().unwrap().iter().filter(|r| r.contains("/stream")).count();
        assert!(ranges <= 8, "the archive is not searched through: {ranges} blocks");

        let missing = Request { entry: "43.fb2".into(), file_name: "43.fb2".into(), ..request };
        assert!(get(&missing).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no partial file is left");
    }

    /// Each book in its own block, or all in one.
    fn seven_zip(books: &[(&str, &[u8])], method: EncoderMethod, solid: bool) -> Vec<u8> {
        let mut writer = ArchiveWriter::new(io::Cursor::new(Vec::new())).unwrap();
        writer.set_content_methods(vec![method.into()]);
        let entry = |name: &str| ArchiveEntry::new_file(name);
        if solid {
            let entries = books.iter().map(|(name, _)| entry(name)).collect();
            let readers = books.iter().map(|(_, bytes)| SourceReader::from(*bytes)).collect();
            writer.push_archive_entries(entries, readers).unwrap();
        } else {
            for (name, bytes) in books {
                writer.push_archive_entry(entry(name), Some(*bytes)).unwrap();
            }
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn books_come_from_7z_archives_too() {
        let text = "Мой дядя самых честных правил. ".repeat(2000);
        let books: [(&str, &[u8]); 3] = [("1.fb2", b"one"), ("2.fb2", text.as_bytes()), ("3.epub", b"PK")];
        for (method, solid) in
            [(EncoderMethod::PPMD, false), (EncoderMethod::LZMA2, true), (EncoderMethod::COPY, false)]
        {
            // The pictures have the name the catalogue gives to the books. The first reply is damaged.
            let pictures = archive(&[("2.fb2", b"picture")]).into_inner();
            let files = vec![("lib/covers/a.zip", pictures), ("lib/a.7z", seven_zip(&books, method, solid))];
            let (url, seen) = fake_damaged(files, 0, 1);
            let client = Client::new(&url).unwrap();
            let requests = ["2.fb2", "7.fb2", "3.epub", "1.fb2"].map(|name| Request {
                library: "Моя".into(),
                magnet: MAGNET.into(),
                archive: "a.zip".into(),
                entry: name.into(),
                file_name: name.into(),
                restore: true,
            });
            let dir = tempfile::tempdir().unwrap();
            let outcome =
                fetch_all(&client, false, dir.path(), &requests, &Job::default(), |_, _| {}).unwrap();
            assert_eq!((outcome.saved, outcome.failed), (3, 1));
            assert_eq!(outcome.error.unwrap(), "В архиве нет файла 7.fb2");
            for (name, bytes) in books {
                assert_eq!(fs::read(dir.path().join(name)).unwrap(), bytes);
            }
            let ranges = seen.lock().unwrap().iter().filter(|r| r.contains("/stream")).count();
            assert_eq!(ranges, 2, "the archive is opened again only after the damage");
        }
    }

    #[test]
    fn archives_are_found_whatever_their_type_and_folder() {
        let find = |paths: &[&str], name: &str| {
            let files: Vec<_> =
                paths.iter().map(|path| TorrentFile { id: 0, path: path.to_string(), length: 0 }).collect();
            find_archive(&files, name).ok().map(|file| file.path.clone())
        };
        let paths =
            ["lib/covers/a.zip", "lib/a.7z", "lib/images/a.zip", "lib/b.zip", "lib/b.7z", "lib/ca.zip"];
        assert_eq!(find(&paths, "a.zip").unwrap(), "lib/a.7z");
        assert_eq!(find(&paths, "a.7z").unwrap(), "lib/a.7z");
        assert_eq!(find(&paths, "b.zip").unwrap(), "lib/b.zip");
        assert_eq!(find(&["lib/x/a.zip"], "a.zip").unwrap(), "lib/x/a.zip");
        assert_eq!(find(&paths, "d.zip"), None);
    }

    const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_library_that_fails_does_not_stop_the_others() {
        let (client, _, requests) = several();
        let dir = tempfile::tempdir().unwrap();
        let other = |file_name: String, magnet: &str| Request {
            file_name,
            magnet: magnet.into(),
            ..requests[0].clone()
        };
        // First the library that is not a torrent, then one whose books cannot be saved.
        let mut wanted = vec![other("x".into(), "")];
        wanted.extend((0..8).map(|i| other(format!("no folder/{i}"), MAGNET)));
        wanted.push(other("saved".into(), &MAGNET.replace('0', "f")));
        let outcome = fetch_all(&client, false, dir.path(), &wanted, &Job::default(), |_, _| {}).unwrap();
        assert_eq!((outcome.saved, outcome.failed, outcome.stopped), (1, 1 + HOPELESS, true));
    }

    /// 8 by 4 pixels: red, and blue that is half transparent.
    const RED: &[u8] = &[
        0xff, 0x0a, 0x18, 0x70, 0x10, 0x09, 0x08, 0x00, 0x01, 0x00, 0x60, 0x00, 0x4b, 0x18, 0x8b, 0x15, 0xc2,
        0x49, 0x82, 0xe5, 0x01, 0xc4, 0x38, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x60, 0x2a, 0x00, 0x00,
        0x00, 0x00,
    ];
    const BLUE: &[u8] = &[
        0xff, 0x0a, 0x18, 0x70, 0xb0, 0x12, 0x08, 0x00, 0x10, 0x00, 0x54, 0x00, 0x4b, 0x18, 0x8b, 0x15, 0x00,
        0xd4, 0x88, 0x41, 0x8c, 0x51, 0x07, 0x10, 0x17, 0x06, 0x01, 0x17, 0x38, 0xf0, 0x3a, 0x15, 0x00,
    ];

    /// Fetches the book out of a torrent repacked for FLibrary.
    fn repacked(entry: &str, book: &[u8], restore: bool) -> Vec<u8> {
        let (name, _) = entry.rsplit_once('.').unwrap();
        let first = format!("{name}/1");
        let (url, _) = fake_damaged(
            vec![
                ("lib/a.7z", seven_zip(&[(entry, book)], EncoderMethod::PPMD, false)),
                ("lib/covers/a.zip", archive(&[(name, BLUE)]).into_inner()),
                ("lib/images/a.zip", archive(&[(&first, RED)]).into_inner()),
            ],
            0,
            0,
        );
        let dir = tempfile::tempdir().unwrap();
        let request = Request {
            library: "Моя".into(),
            magnet: MAGNET.into(),
            archive: "a.zip".into(),
            entry: entry.into(),
            file_name: entry.into(),
            restore,
        };
        fs::read(fetch(&Client::new(&url).unwrap(), false, dir.path(), &request, &Job::default()).unwrap())
            .unwrap()
    }

    #[test]
    fn a_repacked_epub_becomes_an_ordinary_one() {
        let index = br#"[{"id":"i/c.jpg","num":-1},{"id":"i/1.png","num":1},{"id":"i/2.png","num":2}]"#;
        let files: [(&str, &[u8]); 4] = [
            ("77/META-INF/container.xml", b"<container/>"),
            ("77/mimetype", b"application/epub+zip"),
            ("77/text.html", b"<html/>"),
            ("FLibraryImageIndex.json", index),
        ];
        let packed = seven_zip(&files, EncoderMethod::PPMD, true);
        assert_eq!(repacked("77.epub", &packed, false), packed, "as it is when not asked to");

        let mut zip = zip::ZipArchive::new(io::Cursor::new(repacked("77.epub", &packed, true))).unwrap();
        let names: Vec<_> = (0..zip.len()).map(|i| zip.by_index(i).unwrap().name().to_owned()).collect();
        assert_eq!(names, ["mimetype", "META-INF/container.xml", "text.html", "i/c.jpg", "i/1.png"]);
        assert_eq!(zip.by_index(0).unwrap().compression(), zip::CompressionMethod::Stored);
        let mut picture = |name: &str| {
            let mut bytes = Vec::new();
            zip.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
            let format = image::guess_format(&bytes).unwrap();
            (format, image::load_from_memory(&bytes).unwrap().to_rgb8())
        };
        let (format, red) = picture("i/1.png");
        assert_eq!(
            (format, red.dimensions(), red[(0, 0)].0),
            (image::ImageFormat::Png, (8, 4), [200, 30, 30])
        );
        let (format, blue) = picture("i/c.jpg");
        assert_eq!(format, image::ImageFormat::Jpeg);
        assert!(blue[(0, 0)].0[0] > 130, "see-through becomes light, not black: {:?}", blue[(0, 0)]);
        // The journal tells where the book came from and what it lacks.
        let wanted =
            "не хватает картинок: 1\nБиблиотека: Моя\nАрхив в раздаче: lib/a.7z\nФайл в архиве: 77.epub";
        let entry = journal::entries().into_iter().find(|entry| entry.text.contains(wanted)).unwrap();
        // One block from each of the three archives, each in a piece of its own.
        assert!(entry.text.ends_with("TorrServe скачал за это время: 12,0 МБ"), "{}", entry.text);
        assert!(entry.text.contains("\nРазмер книги: ") && entry.text.contains("\nПрочитано из раздачи: "));
    }

    #[test]
    fn a_repacked_fb2_gets_its_pictures_back() {
        let text = r##"<FictionBook><image l:href="#cover"/><image l:href='#1'/><image l:href="#1"/>
            <image l:href="#2"/><image l:href="#own.png"/><binary id="2">AA==</binary></FictionBook>"##;
        assert_eq!(repacked("5.fb2", text.as_bytes(), false), text.as_bytes());
        let book = String::from_utf8(repacked("5.fb2", text.as_bytes(), true)).unwrap();
        assert!(book.starts_with(text.strip_suffix("</FictionBook>").unwrap()));
        assert!(book.ends_with("</binary>\n</FictionBook>"));
        let added = |tag: &str| book.matches(tag).count();
        assert_eq!(added(r#"<binary id="cover" content-type="image/png">iVBOR"#), 1);
        assert_eq!(added(r#"<binary id="1" content-type="image/jpeg">/9j/"#), 1);
        assert_eq!(added("<binary"), 3);
        let whole = "<FictionBook><image l:href=\"#own.png\"/></FictionBook>";
        assert_eq!(repacked("6.fb2", whole.as_bytes(), true), whole.as_bytes());
    }

    /// What the server was asked for.
    type Seen = Arc<Mutex<Vec<String>>>;

    /// Three books in two archives, one of them not in its archive, and one in an archive the torrent lacks.
    fn several() -> (Client, Seen, Vec<Request>) {
        let first = archive(&[("1.fb2", b"one"), ("2.fb2", b"two")]).into_inner();
        let second = archive(&[("3.fb2", b"three")]).into_inner();
        let (url, seen) = fake_damaged(vec![("a.zip", first), ("b.zip", second)], 0, 0);
        let client = Client::new(&url).unwrap();
        let request = |archive: &str, number: &str| Request {
            library: "Моя".into(),
            magnet: MAGNET.into(),
            archive: archive.into(),
            entry: format!("{number}.fb2"),
            file_name: format!("book {number}.fb2"),
            restore: true,
        };
        let requests = [("a.zip", "1"), ("b.zip", "3"), ("c.zip", "9"), ("a.zip", "7"), ("a.zip", "2")];
        (client, seen, requests.map(|(archive, number)| request(archive, number)).into())
    }

    #[test]
    fn many_books_survive_the_ones_that_fail() {
        let (client, seen, mut requests) = several();
        let dir = tempfile::tempdir().unwrap();
        let mut finished = Vec::new();
        let outcome =
            fetch_all(&client, false, dir.path(), &requests, &Job::default(), |i, ok| finished.push((i, ok)))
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
            let outcome = fetch_all(&client, false, other.path(), &requests, &Job::default(), |_, _| {});
            assert_eq!(outcome.unwrap().saved, 2);
        }
        assert_eq!(ranges() - before, 1);

        // A book the archive lacks is not asked for again and again.
        let (lacking, before) = ([requests[0].clone()], ranges());
        let lacking =
            lacking.map(|request| Request { entry: "7.fb2".into(), file_name: "7".into(), ..request });
        let outcome = fetch_all(&client, false, other.path(), &lacking, &Job::default(), |_, _| {});
        assert_eq!(outcome.unwrap().error.unwrap(), "В архиве нет файла 7.fb2");
        assert_eq!(ranges() - before, 1);
    }

    #[test]
    fn many_books_can_be_cancelled_and_hopeless_ones_are_given_up_on() {
        let (client, _, requests) = several();
        let dir = tempfile::tempdir().unwrap();
        let job = Job::default();
        let outcome = fetch_all(&client, false, dir.path(), &requests, &job, |_, _| job.cancel());
        assert_eq!(outcome.unwrap(), Outcome { saved: 1, ..Default::default() });
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        let missing: Vec<_> =
            (0..8).map(|i| Request { file_name: format!("no folder/{i}"), ..requests[0].clone() }).collect();
        let outcome = fetch_all(&client, false, dir.path(), &missing, &Job::default(), |_, _| {}).unwrap();
        assert_eq!((outcome.saved, outcome.failed, outcome.stopped), (0, HOPELESS, true));
    }
}
