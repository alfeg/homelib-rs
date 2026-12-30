//! INPX reader: a ZIP of `.inp` files, one per book archive, with `\x04`-separated rows.

use std::{
    borrow::Cow,
    io::{Read, Seek},
};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;

use super::{
    catalog::{Builder, Catalog},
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
}

pub fn read(source: impl Read + Seek, job: &Job) -> Result<Catalog> {
    let mut zip = zip::ZipArchive::new(source).context("INPX повреждён: это не ZIP-архив")?;
    let mut version = String::new();
    let mut entries = Vec::new();

    for i in 0..zip.len() {
        job.check()?;
        let mut entry = zip.by_index(i)?;
        let name = entry.name().rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
        let lower = name.to_ascii_lowercase();
        if lower != "version.info" && !lower.ends_with(".inp") {
            continue;
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut bytes).with_context(|| format!("INPX повреждён: {name}"))?;
        if lower == "version.info" {
            version = trim(&decode(&bytes)).to_owned();
        } else {
            entries.push((format!("{}.zip", &name[..name.len() - 4]), bytes));
        }
    }

    let texts: Vec<(String, Cow<str>)> =
        entries.par_iter().map(|(archive, bytes)| (archive.clone(), decode(bytes))).collect();
    let rows: Vec<Vec<Row>> =
        texts.par_iter().map(|(_, text)| text.lines().filter_map(parse_row).collect()).collect();

    let total: usize = rows.iter().map(Vec::len).sum();
    if total == 0 {
        bail!("В INPX нет ни одной книги");
    }
    let mut builder = Builder::new(total);
    for ((archive, _), rows) in texts.iter().zip(&rows) {
        job.check()?;
        builder.archive(archive);
        for row in rows {
            builder.push(row);
        }
        job.advance(builder.len() as u64, total as u64, false);
    }
    Ok(builder.finish(version))
}

pub fn parse_row(line: &str) -> Option<Row<'_>> {
    let mut fields = [""; 12];
    for (slot, value) in fields.iter_mut().zip(line.split(FIELD)) {
        *slot = trim(value);
    }
    let [authors, genres, title, series, series_no, file, size, _id, deleted, ext, date, lang] = fields;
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

        assert_eq!((catalog.len(), catalog.version.as_str()), (2, "20260201"));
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
    fn rows_without_a_file_and_broken_archives_are_rejected() {
        assert_eq!(parse_row(&line(&["А", "", "Название"])), None);
        assert_eq!(parse_row(""), None);
        assert!(read(Cursor::new(b"not a zip".to_vec()), &Job::default()).is_err());
        assert!(read(archive(&[("a.inp", b"")]), &Job::default()).is_err());
    }
}
