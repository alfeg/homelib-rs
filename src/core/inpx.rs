//! INPX reader: a ZIP of `.inp` files, one per book archive, with `\x04`-separated rows.

use std::{
    borrow::Cow,
    io::{Read, Seek},
};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;

use super::{
    catalog::{Builder, Source},
    progress::Job,
};

const FIELD: char = '\x04';

/// One row, borrowing from the decoded `.inp` text.
#[derive(Debug, PartialEq)]
pub struct Row<'a> {
    pub authors: &'a str,
    pub genres: &'a str,
    pub title: &'a str,
    pub series: &'a str,
    pub series_no: &'a str,
    pub file: &'a str,
    pub size: u64,
    /// Withdrawn from the website. The file is still in the torrent, so these rows are kept.
    pub deleted: bool,
    pub ext: &'a str,
    /// `yyyymmdd`, zero when absent. The date the book entered the collection.
    pub date: u32,
    pub lang: &'a str,
    /// The archive with the book. Empty when it is named after the `.inp` file.
    pub folder: &'a str,
}

const NAMES: [&str; 13] = [
    "AUTHOR", "GENRE", "TITLE", "SERIES", "SERNO", "FILE", "SIZE", "LIBID", "DEL", "EXT", "DATE", "LANG",
    "FOLDER",
];

/// Which of [`NAMES`] each column of a row is. Collections can list their columns in `structure.info`.
pub struct Layout(Vec<Option<usize>>);

impl Default for Layout {
    fn default() -> Self {
        // The last one exists only in collections that say so.
        Self((0..NAMES.len() - 1).map(Some).collect())
    }
}

impl Layout {
    fn parse(text: &str) -> Self {
        let columns: Vec<_> = trim(text)
            .split(';')
            .map(|name| NAMES.iter().position(|known| known.eq_ignore_ascii_case(trim(name))))
            .collect();
        let has = |name: &str| columns.iter().flatten().any(|column| NAMES[*column] == name);
        if has("TITLE") && has("FILE") { Self(columns) } else { Self::default() }
    }
}

/// An INPX in memory. Everything in it is verified.
pub struct Inpx {
    version: String,
    layout: Layout,
    /// Archives and the rows about their books.
    texts: Vec<(String, String)>,
}

pub fn load(source: impl Read + Seek, job: &Job) -> Result<Inpx> {
    let mut zip = zip::ZipArchive::new(source).context("INPX повреждён: это не ZIP-архив")?;
    let mut version = String::new();
    let mut layout = Layout::default();
    let mut entries = Vec::new();

    for i in 0..zip.len() {
        job.check()?;
        let mut entry = zip.by_index(i)?;
        let name = entry.name().rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
        let lower = name.to_ascii_lowercase();
        if !["version.info", "structure.info"].contains(&lower.as_str()) && !lower.ends_with(".inp") {
            continue;
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut bytes).with_context(|| format!("INPX повреждён: {name}"))?;
        if lower == "version.info" {
            version = trim(&decode(&bytes)).to_owned();
        } else if lower == "structure.info" {
            layout = Layout::parse(&decode(&bytes));
        } else {
            entries.push((format!("{}.zip", &name[..name.len() - 4]), bytes));
        }
    }

    let texts: Vec<(String, String)> =
        entries.into_par_iter().map(|(archive, bytes)| (archive, decode(&bytes).into_owned())).collect();
    if !texts.iter().any(|(_, text)| text.lines().any(|line| parse_row(line, &layout).is_some())) {
        bail!("В INPX нет ни одной книги");
    }
    Ok(Inpx { version, layout, texts })
}

/// Adds the books of one library. Its version comes from the INPX.
pub fn append(builder: &mut Builder, inpx: &Inpx, source: Source, job: &Job) -> Result<()> {
    let Inpx { version, layout, texts } = inpx;
    let rows: Vec<Vec<Row>> = texts
        .par_iter()
        .map(|(_, text)| text.lines().filter_map(|line| parse_row(line, layout)).collect())
        .collect();

    let total: usize = rows.iter().map(Vec::len).sum();
    builder.source(Source { version: version.clone(), ..source });
    let mut done = 0;
    for ((archive, _), rows) in texts.iter().zip(&rows) {
        job.check()?;
        for row in rows {
            // Torrents are searched by file name, whatever folder the archive is in.
            let folder = row.folder.rsplit(['/', '\\']).next().unwrap_or_default();
            builder.archive(if folder.is_empty() { archive } else { folder });
            builder.push(row);
        }
        done += rows.len();
        job.advance(done as u64, total as u64, false);
    }
    Ok(())
}

pub fn parse_row<'a>(line: &'a str, layout: &Layout) -> Option<Row<'a>> {
    let mut fields = [""; NAMES.len()];
    for (column, value) in layout.0.iter().zip(line.split(FIELD)) {
        if let Some(column) = column {
            fields[*column] = trim(value);
        }
    }
    let [authors, genres, title, series, series_no, file, size, _id, deleted, ext, date, lang, folder] =
        fields;
    // Marks of the author's and the publisher's series.
    let series = series.strip_suffix("[a]").or(series.strip_suffix("[p]")).unwrap_or(series);
    // Without a file name the book cannot be found inside its archive.
    (!file.is_empty()).then(|| Row {
        authors,
        genres,
        title,
        series,
        series_no,
        file,
        size: size.parse().unwrap_or(0),
        deleted: deleted == "1",
        ext: ext.trim_start_matches('.'),
        date: parse_date(date),
        lang,
        folder,
    })
}

fn parse_date(value: &str) -> u32 {
    let mut parts = value.splitn(3, '-').map(|p| p.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten(), parts.next().flatten()) {
        (Some(y @ 1..=9999), Some(m @ 1..=12), Some(d @ 1..=31)) => y * 10_000 + m * 100 + d,
        _ => 0,
    }
}

/// Some real rows carry stray byte-order marks inside values.
fn trim(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// UTF-8 when valid, Windows-1251 otherwise: older collections use the latter.
fn decode(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(text.trim_start_matches('\u{feff}')),
        Err(_) => encoding_rs::WINDOWS_1251.decode_without_bom_handling(bytes).0,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Cursor, Write};

    use super::*;
    use crate::core::{
        catalog::Catalog,
        search::{Query, search},
    };

    /// A catalogue of one library.
    pub fn read(source: impl Read + Seek, job: &Job) -> Result<Catalog> {
        let mut builder = Builder::new(0);
        let library = Source { magnet: "magnet:?x".into(), ..Default::default() };
        append(&mut builder, &load(source, job)?, library, job)?;
        Ok(builder.finish())
    }

    #[test]
    fn libraries_make_one_catalogue_without_repeated_books() {
        let book = |author: &str, title: &str, file: &str, ext: &str| {
            line(&[author, "", title, "", "", file, "5", file, "0", ext, "", "ru"])
        };
        // Within one library nothing is dropped.
        let first =
            book("Иванов,Иван,", "Сад", "1", "fb2").repeat(2) + &book("Петров,Пётр,", "Лес", "2", "fb2");
        let second = [
            book("Иванов,Иван,", "Сад", "1", "FB2"),
            book("Иванов,Иван,", "Сад", "1", "pdf"),
            book("Иванов,Иван,", "Сад", "3", "fb2"),
            book("Сидоров,,", "Дом", "4", "fb2"),
        ];
        let third = [book("Сидоров,,", "Дом", "4", "fb2"), book("Петров,Пётр,", "Лес", "2", "fb2")];
        let mut builder = Builder::new(0);
        for (title, rows) in [("a", first), ("b", second.concat()), ("c", third.concat())] {
            let inpx = load(archive(&[("x.inp", rows.as_bytes())]), &Job::default()).unwrap();
            let source = Source {
                title: title.into(),
                magnet: format!("magnet:?{title}").into(),
                ..Default::default()
            };
            append(&mut builder, &inpx, source, &Job::default()).unwrap();
        }
        let catalog = builder.finish();
        let books: Vec<_> = (0..catalog.len() as u32).map(|id| catalog.book(id)).collect();
        assert_eq!(books.iter().map(|book| book.source_id()).collect::<Vec<_>>(), [0, 0, 0, 1, 1, 1]);
        assert_eq!((books[5].title(), &**books[5].magnet()), ("Дом", "magnet:?b"));
        assert_eq!((catalog.sources.len(), catalog.books_by("Иван Иванов").len()), (3, 4));

        let all = search(&catalog, &Query::default());
        assert_eq!(all.sources, [3, 3, 0]);
        let r = search(&catalog, &Query { source: Some(1), ..Default::default() });
        assert_eq!((r.books.len(), r.sources, r.langs), (3, vec![3, 3, 0], vec![("ru".to_owned(), 3)]));
    }

    pub fn line(fields: &[&str]) -> String {
        fields.join("\x04") + "\x04\r\n"
    }

    pub fn archive(entries: &[(&str, &[u8])]) -> Cursor<Vec<u8>> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let mut cursor = zip.finish().unwrap();
        cursor.set_position(0);
        cursor
    }

    #[test]
    fn books_of_an_author_are_found_by_the_whole_name() {
        let rows: String = ["Иванов,Иван,", "Иванова,Ивана,", "Петров,Пётр,:Иванов,Иван,", "Иванов,,"]
            .map(|author| line(&[author, "", "Книга", "", "", "1", "5", "1", "0", "fb2", "", "ru"]))
            .concat();
        let catalog = read(archive(&[("a.inp", rows.as_bytes())]), &Job::default()).unwrap();
        let author = catalog.book(0).authors();
        assert_eq!(catalog.books_by(author), [0, 2], "{author}");
        assert!(catalog.books_by("").is_empty());
    }

    #[test]
    fn reads_rows_in_both_encodings() {
        let row = line(&[
            "Гайдар,Аркадий,Петрович:Иванов,,:",
            "child_prose:prose_su:",
            "\u{feff}Чук и Гек",
            "Школа",
            "2",
            "42",
            "1000",
            "42",
            "1",
            ".fb2",
            "2008-08-19",
            "ru",
            "",
            "",
        ]);
        let row_1251 = line(&["Ёлкин,,", "", "Мёд", "", "", "43", "x", "43", "0", "fb2", "2008-13-01", "ru"]);
        let (cp1251, ..) = encoding_rs::WINDOWS_1251.encode(&row_1251);
        let catalog = read(
            archive(&[
                ("version.info", b"\xef\xbb\xbf20260201\r\n"),
                ("fb2-1-50.inp", row.as_bytes()),
                ("fb2-51-99.inp", &cp1251),
                ("collection.info", b"ignored"),
            ]),
            &Job::default(),
        )
        .unwrap();

        assert_eq!((catalog.len(), catalog.sources[0].version.as_str()), (2, "20260201"));
        let book = catalog.book(0);
        assert_eq!(book.title(), "Чук и Гек");
        assert_eq!(book.authors(), "Аркадий Петрович Гайдар, Иванов");
        assert_eq!(book.series_label(), "Школа #2");
        assert_eq!(book.genres().collect::<Vec<_>>(), ["child_prose", "prose_su"]);
        assert_eq!((book.archive(), book.entry_name().as_str()), ("fb2-1-50.zip", "42.fb2"));
        assert_eq!((book.date_label().as_str(), book.size(), book.deleted()), ("2008-08-19", 1000, true));

        let book = catalog.book(1);
        assert_eq!((book.title(), book.authors(), book.date_label().as_str()), ("Мёд", "Ёлкин", ""));
        assert_eq!(book.archive(), "fb2-51-99.zip");
    }

    #[test]
    fn columns_follow_the_structure_file() {
        let structure =
            b"AUTHOR;GENRE;TITLE;SERIES;SERNO;FILE;SIZE;LIBID;DEL;EXT;DATE;INSNO;FOLDER;LANG;\r\n";
        let row = |series: &str, folder: &str| {
            line(&[
                "Лем,С,",
                "sf",
                "Эдем",
                series,
                "3",
                "7",
                "9",
                "7",
                "0",
                "pdf",
                "2015-06-01",
                "172",
                folder,
                "pl",
            ])
        };
        let rows = row("Космос[a]", "lib\\usr-1-9.zip") + &row("Мир[p]", "");
        // The structure applies wherever it is in the archive.
        let source = archive(&[("sf.inp", rows.as_bytes()), ("structure.info", structure)]);
        let catalog = read(source, &Job::default()).unwrap();
        let book = catalog.book(0);
        assert_eq!(
            (book.archive(), book.lang(), book.series_label().as_str()),
            ("usr-1-9.zip", "pl", "Космос #3")
        );
        assert_eq!((catalog.book(1).archive(), catalog.book(1).series()), ("sf.zip", "Мир"));

        let source = archive(&[("structure.info", b"junk"), ("a.inp", row("", "").as_bytes())]);
        assert_eq!(read(source, &Job::default()).unwrap().book(0).lang(), "172", "the usual columns");
    }

    #[test]
    fn other_formats_of_a_book_are_found() {
        let row = |author: &str, title: &str, file: &str, ext: &str| {
            line(&[author, "", title, "", "", file, "1", file, "0", ext, "", "ru"])
        };
        let rows = [
            row("Лем,С,", "Солярис", "1", "fb2"),
            row("Лем,С,", "СОЛЯРИС", "2", "PDF"),
            row("Лем,С,", "Солярис", "3", "pdf"),
            row("Лем,С,", "Солярис", "4", "epub"),
            row("Лем,С,", "Солярис", "5", "FB2"),
            row("Лем,С,", "Эдем", "6", "djvu"),
            row("Другой,С,", "Солярис", "7", "doc"),
        ];
        let catalog = read(archive(&[("a.inp", rows.concat().as_bytes())]), &Job::default()).unwrap();
        assert_eq!(catalog.other_formats(0), [1, 3], "one of each, of this author and title");
        assert_eq!(catalog.other_formats(1), [0, 3]);
        assert!(catalog.other_formats(5).is_empty());
        assert_eq!(catalog.book(1).format(), "PDF");
    }

    #[test]
    fn rows_without_a_file_and_broken_archives_are_rejected() {
        assert_eq!(parse_row(&line(&["А", "", "Название"]), &Layout::default()), None);
        assert_eq!(parse_row("", &Layout::default()), None);
        assert!(read(Cursor::new(b"not a zip".to_vec()), &Job::default()).is_err());
        assert!(read(archive(&[("a.inp", b"")]), &Job::default()).is_err());
    }
}
