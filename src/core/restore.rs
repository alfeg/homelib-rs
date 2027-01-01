//! Puts together books from torrents repacked for the FLibrary program. They keep the text of a book apart
//! from its pictures, which are in JPEG XL:
//!
//! - an EPUB is a 7z with a folder inside, where `FLibraryImageIndex.json` tells which picture goes where;
//! - an FB2 refers to `#cover` and `#1`, but has no such pictures in it.

use std::{
    collections::HashSet,
    io::{Cursor, Write as _},
};

use anyhow::{Context as _, Result};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use image::{DynamicImage, ImageFormat, codecs::jpeg::JpegEncoder};
use jxl_oxide::integration::JxlDecoder;
use serde::Deserialize;
use sevenz_rust2::{ArchiveReader, Password};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

pub const SEVEN_ZIP: &[u8] = b"7z\xbc\xaf\x27\x1c";
const INDEX: &str = "FLibraryImageIndex.json";
const JPEG_QUALITY: u8 = 90;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Picture {
    Cover,
    Number(u32),
}

/// A book that readers open.
pub struct Restored {
    pub book: Vec<u8>,
    /// Pictures that the torrent does not have or that cannot be read.
    pub lost: usize,
}

/// Finds a picture of the book in the torrent, `None` when it is not there.
pub type Find<'a> = dyn FnMut(Picture) -> Result<Option<Vec<u8>>> + 'a;

/// An ordinary EPUB out of a 7z.
pub fn epub(packed: &[u8], memory_limit_kb: usize, find: &mut Find) -> Result<Restored> {
    #[derive(Deserialize)]
    struct Place {
        id: String,
        num: i64,
    }
    let mut files = Vec::new();
    let mut places: Vec<Place> = Vec::new();
    let mut archive =
        ArchiveReader::new_with_memory_limit(Cursor::new(packed), Password::empty(), memory_limit_kb)?;
    archive.for_each_entries(|entry, reader| {
        if !entry.is_directory() {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes)?;
            files.push((entry.name().replace('\\', "/"), bytes));
        }
        Ok(true)
    })?;
    if let Some(at) = files.iter().position(|(name, _)| name == INDEX) {
        places = serde_json::from_slice(&files.remove(at).1).context("Непонятный список картинок")?;
    }
    // The folder is named after the book.
    let folder = files.first().and_then(|(name, _)| Some(format!("{}/", name.split_once('/')?.0)));
    if let Some(folder) = folder.filter(|folder| files.iter().all(|(name, _)| name.starts_with(folder))) {
        files.iter_mut().for_each(|(name, _)| *name = name.split_off(folder.len()));
    }

    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    // By the standard it comes first and is not compressed.
    zip.start_file("mimetype", SimpleFileOptions::default().compression_method(CompressionMethod::Stored))?;
    zip.write_all(b"application/epub+zip")?;
    let mut names = HashSet::from(["mimetype".to_owned()]);
    for (name, bytes) in files {
        if names.insert(name.clone()) {
            zip.start_file(name, SimpleFileOptions::default())?;
            zip.write_all(&bytes)?;
        }
    }
    let mut lost = 0;
    for Place { id, num } in places {
        if !names.insert(id.clone()) {
            continue;
        }
        let picture = u32::try_from(num).map_or(Picture::Cover, Picture::Number);
        let wanted = ImageFormat::from_path(&id).ok();
        match find(picture)?.and_then(|bytes| convert(bytes, wanted)) {
            Some((bytes, _)) => {
                zip.start_file(
                    id,
                    SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
                )?;
                zip.write_all(&bytes)?;
            }
            None => lost += 1,
        }
    }
    Ok(Restored { book: zip.finish()?.into_inner(), lost })
}

/// An FB2 with its pictures, `None` when it does not lack any.
pub fn fb2(text: &[u8], find: &mut Find) -> Result<Option<Restored>> {
    let missing = missing_pictures(text);
    if missing.is_empty() {
        return Ok(None);
    }
    const END: &[u8] = b"</FictionBook>";
    let Some(end) = text.windows(END.len()).rposition(|part| part == END) else { return Ok(None) };
    let mut book = text[..end].to_vec();
    let mut lost = 0;
    for picture in missing {
        let Some((bytes, format)) = find(picture)?.and_then(|bytes| convert(bytes, None)) else {
            lost += 1;
            continue;
        };
        let id = match picture {
            Picture::Cover => "cover".to_owned(),
            Picture::Number(number) => number.to_string(),
        };
        // ASCII, so it fits any encoding such a book can have.
        write!(book, "<binary id=\"{id}\" content-type=\"{}\">", format.to_mime_type())?;
        book.extend(BASE64_STANDARD.encode(bytes).bytes());
        book.extend(b"</binary>\n");
    }
    book.extend(&text[end..]);
    Ok(Some(Restored { book, lost }))
}

/// Pictures an FB2 refers to but does not have.
fn missing_pictures(text: &[u8]) -> Vec<Picture> {
    let present: HashSet<&[u8]> = tags(text, b"<binary").filter_map(|tag| attribute(tag, b"id=")).collect();
    let mut missing = Vec::new();
    for tag in tags(text, b"<image") {
        let Some(id) = attribute(tag, b"href=").and_then(|link| link.strip_prefix(b"#")) else { continue };
        let picture = match std::str::from_utf8(id) {
            Ok("cover") => Picture::Cover,
            Ok(id) => match id.parse() {
                Ok(number) => Picture::Number(number),
                Err(_) => continue,
            },
            Err(_) => continue,
        };
        if !present.contains(id) && !missing.contains(&picture) {
            missing.push(picture);
        }
    }
    missing
}

/// What is between each `start` and the next `>`.
fn tags<'a>(text: &'a [u8], start: &'static [u8]) -> impl Iterator<Item = &'a [u8]> {
    let mut rest = text;
    std::iter::from_fn(move || {
        loop {
            let at = rest.iter().position(|byte| *byte == b'<')?;
            rest = &rest[at..];
            let end = rest.iter().position(|byte| *byte == b'>')?;
            let tag = &rest[..end];
            rest = &rest[1..];
            if tag.starts_with(start) {
                return Some(&tag[start.len()..]);
            }
        }
    })
}

fn attribute<'a>(tag: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    let at = tag.windows(name.len()).position(|part| part == name)? + name.len();
    let quote = *tag.get(at).filter(|byte| matches!(byte, b'"' | b'\''))?;
    let value = &tag[at + 1..];
    Some(&value[..value.iter().position(|byte| *byte == quote)?])
}

/// The picture in a format that readers show: `wanted`, or whatever suits it. `None` when it is damaged.
fn convert(bytes: Vec<u8>, wanted: Option<ImageFormat>) -> Option<(Vec<u8>, ImageFormat)> {
    use ImageFormat::{Gif, Jpeg, Png};
    let usable = |format: &ImageFormat| matches!(format, Jpeg | Png | Gif);
    let current = image::guess_format(&bytes).ok();
    let wanted = wanted.filter(usable);
    if let Some(format) = current.filter(usable)
        && wanted.is_none_or(|wanted| wanted == format)
    {
        return Some((bytes, format));
    }
    let picture = match current {
        Some(format) => image::load_from_memory_with_format(&bytes, format).ok()?,
        None => DynamicImage::from_decoder(JxlDecoder::new(Cursor::new(&bytes)).ok()?).ok()?,
    };
    let format = wanted.unwrap_or(if picture.color().has_alpha() { Png } else { Jpeg });
    let mut out = Cursor::new(Vec::new());
    match format {
        Jpeg => JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY).encode_image(&opaque(picture)).ok()?,
        // Readers do not need more, and GIF has no other.
        _ if picture.color().has_alpha() => {
            DynamicImage::from(picture.to_rgba8()).write_to(&mut out, format).ok()?
        }
        _ => DynamicImage::from(picture.to_rgb8()).write_to(&mut out, format).ok()?,
    }
    Some((out.into_inner(), format))
}

/// On white, like the page. JPEG has no transparency.
fn opaque(picture: DynamicImage) -> DynamicImage {
    if !picture.color().has_alpha() {
        return if picture.color().has_color() {
            picture.to_rgb8().into()
        } else {
            picture.to_luma8().into()
        };
    }
    let mut picture = picture.to_rgba8();
    for pixel in picture.pixels_mut() {
        let [r, g, b, a] = pixel.0.map(u32::from);
        let mix = |value: u32| ((value * a + 255 * (255 - a)) / 255) as u8;
        pixel.0 = [mix(r), mix(g), mix(b), 255];
    }
    DynamicImage::from(picture).to_rgb8().into()
}
