//! The whole collection in memory. A collection has ~700k books, so text lives in one string,
//! repeated values are stored once, and a book is a small fixed-size record.

use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    sync::Arc,
};

use super::{
    inpx::Row,
    search::{Index, IndexBuilder},
};

#[derive(Clone, Copy, Default)]
struct Span {
    start: u32,
    len: u32,
}

struct Record {
    title: Span,
    file: Span,
    series_no: Span,
    authors: u32,
    series: u32,
    genres: Span,
    date: u32,
    size: u64,
    archive: u16,
    source: u8,
    lang: u16,
    ext: u16,
    deleted: bool,
}

/// Distinct strings addressed by number.
#[derive(Default)]
pub struct Names {
    values: Vec<Box<str>>,
}

impl Names {
    pub fn get(&self, id: usize) -> &str {
        &self.values[id]
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn find(&self, value: &str) -> Option<usize> {
        self.values.iter().position(|v| **v == *value)
    }
}

/// A library some of the books are from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Source {
    pub title: String,
    /// Empty when the books cannot be fetched.
    pub magnet: Arc<str>,
    /// As in [`super::config::Library`].
    pub restore: bool,
    pub version: String,
}

pub struct Catalog {
    pub sources: Vec<Source>,
    pub(crate) genres: Names,
    pub(crate) langs: Names,
    text: String,
    records: Vec<Record>,
    genre_ids: Vec<u16>,
    authors: Names,
    series: Names,
    archives: Names,
    pub(crate) exts: Names,
    pub(crate) index: Index,
}

impl Catalog {
    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn book(&self, id: u32) -> Book<'_> {
        Book { catalog: self, record: &self.records[id as usize] }
    }

    /// The same book in other formats, one of each. Collections list every format as a book of its own.
    pub fn other_formats(&self, id: u32) -> Vec<u32> {
        let book = self.book(id);
        let title = book.title().to_lowercase();
        let mut formats = vec![book.format()];
        let mut found = Vec::new();
        for (other, record) in self.records.iter().enumerate() {
            if record.authors != book.record.authors || record.ext == book.record.ext {
                continue;
            }
            let other = other as u32;
            let candidate = self.book(other);
            let format = candidate.format();
            if !formats.contains(&format) && candidate.title().to_lowercase() == title {
                formats.push(format);
                found.push(other);
            }
        }
        found
    }

    /// Every book `author` wrote, alone or with others. The name is exactly as shown.
    pub fn books_by(&self, author: &str) -> Vec<u32> {
        let wrote: Vec<bool> =
            self.authors.values.iter().map(|names| names.split(", ").any(|name| name == author)).collect();
        (0..self.len() as u32).filter(|id| wrote[self.records[*id as usize].authors as usize]).collect()
    }

    fn text(&self, span: Span) -> &str {
        &self.text[span.start as usize..(span.start + span.len) as usize]
    }
}

#[derive(Clone, Copy)]
pub struct Book<'a> {
    catalog: &'a Catalog,
    record: &'a Record,
}

impl<'a> Book<'a> {
    pub fn title(&self) -> &'a str {
        self.catalog.text(self.record.title)
    }

    pub fn authors(&self) -> &'a str {
        self.catalog.authors.get(self.record.authors as usize)
    }

    pub fn series(&self) -> &'a str {
        self.catalog.series.get(self.record.series as usize)
    }

    /// Position in the series; zero and junk such as ranges without a leading number are `None`.
    pub fn series_number(&self) -> Option<u32> {
        let text = self.catalog.text(self.record.series_no);
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        text[..digits].parse().ok().filter(|n| *n > 0)
    }

    pub fn series_label(&self) -> String {
        match self.series_number() {
            Some(number) if !self.series().is_empty() => format!("{} #{number}", self.series()),
            _ => self.series().to_owned(),
        }
    }

    pub(crate) fn genre_ids(&self) -> &'a [u16] {
        let span = self.record.genres;
        &self.catalog.genre_ids[span.start as usize..(span.start + span.len) as usize]
    }

    pub fn genres(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        let catalog = self.catalog;
        self.genre_ids().iter().map(move |id| catalog.genres.get(*id as usize))
    }

    pub(crate) fn lang_id(&self) -> u16 {
        self.record.lang
    }

    pub fn lang(&self) -> &'a str {
        self.catalog.langs.get(self.record.lang as usize)
    }

    pub fn date(&self) -> u32 {
        self.record.date
    }

    pub fn year(&self) -> u32 {
        self.record.date / 10_000
    }

    pub fn date_label(&self) -> String {
        match self.record.date {
            0 => String::new(),
            date => format!("{:04}-{:02}-{:02}", date / 10_000, date / 100 % 100, date % 100),
        }
    }

    pub fn size(&self) -> u64 {
        self.record.size
    }

    pub fn deleted(&self) -> bool {
        self.record.deleted
    }

    /// The number of its library in [`Catalog::sources`].
    pub fn source_id(&self) -> usize {
        self.record.source as usize
    }

    /// What the user calls its library.
    pub fn library(&self) -> &'a str {
        &self.catalog.sources[self.source_id()].title
    }

    /// Whether the book may have to be put together.
    pub fn restore(&self) -> bool {
        self.catalog.sources[self.source_id()].restore
    }

    /// The torrent with the book.
    pub fn magnet(&self) -> &'a Arc<str> {
        &self.catalog.sources[self.source_id()].magnet
    }

    /// The archive inside the torrent that holds the book.
    pub fn archive(&self) -> &'a str {
        self.catalog.archives.get(self.record.archive as usize)
    }

    pub fn file(&self) -> &'a str {
        self.catalog.text(self.record.file)
    }

    pub fn ext(&self) -> &'a str {
        self.catalog.exts.get(self.record.ext as usize)
    }

    pub(crate) fn ext_id(&self) -> u16 {
        self.record.ext
    }

    /// `FB2`, `PDF`.
    pub fn format(&self) -> String {
        self.ext().to_uppercase()
    }

    pub fn entry_name(&self) -> String {
        format!("{}.{}", self.file(), self.ext())
    }
}

#[derive(Default)]
struct Interner {
    ids: HashMap<Box<str>, u32>,
    values: Vec<Box<str>>,
}

impl Interner {
    /// The id and whether the value is new.
    fn intern(&mut self, value: &str) -> (u32, bool) {
        if let Some(id) = self.ids.get(value) {
            return (*id, false);
        }
        let id = self.values.len() as u32;
        self.ids.insert(value.into(), id);
        self.values.push(value.into());
        (id, true)
    }

    fn small(&mut self, value: &str) -> u16 {
        u16::try_from(self.intern(value).0).expect("fewer than 65536 distinct values")
    }

    fn finish(self) -> Names {
        Names { values: self.values }
    }
}

pub struct Builder {
    text: String,
    records: Vec<Record>,
    genre_ids: Vec<u16>,
    genres: Interner,
    langs: Interner,
    authors: Interner,
    series: Interner,
    archives: Interner,
    exts: Interner,
    archive: u16,
    sources: Vec<Source>,
    /// Books of the previous libraries.
    known: HashSet<u64>,
    index: IndexBuilder,
}

impl Builder {
    pub fn new(capacity: usize) -> Self {
        Self {
            text: String::with_capacity(capacity * 64),
            records: Vec::with_capacity(capacity),
            genre_ids: Vec::with_capacity(capacity * 2),
            genres: Interner::default(),
            langs: Interner::default(),
            authors: Interner::default(),
            series: Interner::default(),
            archives: Interner::default(),
            exts: Interner::default(),
            archive: 0,
            sources: Vec::new(),
            known: HashSet::new(),
            index: IndexBuilder::default(),
        }
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Starts the next library. It adds only the books that the previous ones do not have.
    pub fn source(&mut self, source: Source) {
        if !self.records.is_empty() {
            let from = self.sources.len().saturating_sub(1) as u8;
            let last = self.records.iter().rev().take_while(|record| record.source == from);
            let text = |span: Span| &self.text[span.start as usize..(span.start + span.len) as usize];
            self.known.extend(last.map(|record| {
                let ext = &self.exts.values[record.ext as usize];
                identity(record.authors, text(record.title), text(record.file), ext)
            }));
        }
        assert!(self.sources.len() < 256, "a library is a byte in a record");
        self.sources.push(source);
    }

    /// Sets the archive the following rows belong to.
    pub fn archive(&mut self, name: &str) {
        self.archive = self.archives.small(name);
    }

    pub fn push(&mut self, row: &Row) {
        let display = display_authors(row.authors);
        let (authors, new_authors) = self.authors.intern(&display);
        let known = !self.known.is_empty()
            && !new_authors
            && self.known.contains(&identity(authors, row.title, row.file, row.ext));
        if known {
            return;
        }
        let (series, new_series) = self.series.intern(row.series);
        let lang = row.lang.to_lowercase();

        // Authors and series repeat a lot, so each distinct value is tokenised once.
        if new_authors {
            self.index.define_authors(&display);
        }
        if new_series {
            self.index.define_series(row.series);
        }
        self.index.add(self.records.len() as u32, row.title, authors, series, &lang);

        let first_genre = self.genre_ids.len() as u32;
        for code in row.genres.split(':').map(str::trim).filter(|c| !c.is_empty()) {
            let id = self.genres.small(code);
            if !self.genre_ids[first_genre as usize..].contains(&id) {
                self.genre_ids.push(id);
            }
        }
        if self.genre_ids.len() as u32 == first_genre {
            // An empty code stands for "no genre", so it can be filtered like any other.
            let id = self.genres.small("");
            self.genre_ids.push(id);
        }

        let record = Record {
            title: self.store(row.title),
            file: self.store(row.file),
            series_no: self.store(row.series_no),
            authors,
            series,
            genres: Span { start: first_genre, len: self.genre_ids.len() as u32 - first_genre },
            date: row.date,
            size: row.size,
            archive: self.archive,
            source: self.sources.len().saturating_sub(1) as u8,
            lang: self.langs.small(&lang),
            ext: self.exts.small(row.ext),
            deleted: row.deleted,
        };
        self.records.push(record);
    }

    fn store(&mut self, value: &str) -> Span {
        let start = u32::try_from(self.text.len()).expect("under 4 GB of titles");
        self.text.push_str(value);
        Span { start, len: value.len() as u32 }
    }

    pub fn finish(self) -> Catalog {
        Catalog {
            sources: self.sources,
            text: self.text,
            records: self.records,
            genre_ids: self.genre_ids,
            genres: self.genres.finish(),
            langs: self.langs.finish(),
            authors: self.authors.finish(),
            series: self.series.finish(),
            archives: self.archives.finish(),
            exts: self.exts.finish(),
            index: self.index.finish(),
        }
    }
}

/// Equal for books that are saved under the same name, which makes them the same book for the user.
fn identity(authors: u32, title: &str, file: &str, ext: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (authors, title, file, ext.to_lowercase()).hash(&mut hasher);
    hasher.finish()
}

/// `Surname,First,Middle:Another,...` to `First Middle Surname, ...`.
fn display_authors(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for author in raw.split(':') {
        let mut parts = author.split(',').map(str::trim);
        let surname = parts.next().unwrap_or_default();
        let first = parts.next().unwrap_or_default();
        let middle = parts.next().unwrap_or_default();
        let mut separator = if out.is_empty() { "" } else { ", " };
        for part in [first, middle, surname].into_iter().filter(|p| !p.is_empty()) {
            out.push_str(separator);
            out.push_str(part);
            separator = " ";
        }
    }
    out
}
