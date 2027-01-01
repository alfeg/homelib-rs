//! Full-text search and filtering over a [`Catalog`].
//!
//! Every query word must match the beginning of a word in the title, authors, series or
//! language. Case and the е/ё difference are ignored. When that finds little, words that differ
//! by an ending or a typo match too, below the exact ones.

use std::{cmp::Ordering, collections::HashMap, ops::Range};

use rayon::prelude::*;

use super::{
    catalog::{Book, Catalog},
    filter::{self, Columns},
    fuzzy::Pattern,
    genres,
};

const TITLE: u8 = 1;
const AUTHORS: u8 = 2;
const SERIES: u8 = 4;
const LANG: u8 = 8;
const ANYWHERE: u8 = TITLE | AUTHORS | SERIES | LANG;

/// With at least this many books found there is no need for similar words.
const ENOUGH: usize = 100;
/// More than any sum of word scores.
const EXACT_BONUS: f32 = 1e4;

/// A word to find in some of the fields.
#[derive(PartialEq)]
struct Wanted {
    word: String,
    fields: u8,
}

#[derive(Clone, Copy)]
struct Posting {
    book: u32,
    fields: u8,
}

pub struct Index {
    /// Sorted, so that a prefix is a contiguous range.
    terms: Vec<Box<str>>,
    /// `postings[offsets[t]..offsets[t + 1]]` belongs to term `t`, ordered by book.
    offsets: Vec<u32>,
    postings: Vec<Posting>,
}

impl Index {
    fn prefix(&self, prefix: &str) -> Range<usize> {
        let start = self.terms.partition_point(|t| **t < *prefix);
        let len = self.terms[start..].partition_point(|t| t.starts_with(prefix));
        start..start + len
    }

    /// Terms to look up for `word` and how close each is to it.
    fn terms_for(&self, word: &str, similar: bool) -> Vec<(usize, f32)> {
        let prefix = self.prefix(word);
        // A whole-word match outranks a longer word that merely starts the same.
        let mut terms: Vec<_> = prefix
            .clone()
            .map(|term| (term, if self.terms[term].len() == word.len() { 2.0 } else { 1.0 }))
            .collect();
        if similar && let Some(pattern) = Pattern::new(word) {
            terms.par_extend(
                (0..self.terms.len())
                    .into_par_iter()
                    .filter(|term| !prefix.contains(term))
                    .filter_map(|term| Some((term, pattern.closeness(&self.terms[term])?))),
            );
        }
        terms
    }

    /// Adds each book's best score for the word into `scores` and returns the books that matched.
    fn score(&self, wanted: &Wanted, similar: bool, scores: &mut [f32]) -> Vec<u32> {
        let mut matched = Vec::new();
        for (term, closeness) in self.terms_for(&wanted.word, similar) {
            let range = self.offsets[term] as usize..self.offsets[term + 1] as usize;
            for posting in &self.postings[range] {
                let fields = posting.fields & wanted.fields;
                if fields == 0 {
                    continue;
                }
                let score = closeness * field_weight(fields);
                let slot = &mut scores[posting.book as usize];
                if *slot == 0.0 {
                    matched.push(posting.book);
                }
                *slot = slot.max(score);
            }
        }
        matched
    }
}

fn field_weight(fields: u8) -> f32 {
    [(TITLE, 4.0), (AUTHORS, 2.0), (SERIES, 1.5), (LANG, 1.0)]
        .into_iter()
        .filter(|(field, _)| fields & field != 0)
        .map(|(_, weight)| weight)
        .sum()
}

#[derive(Default)]
pub struct IndexBuilder {
    ids: HashMap<Box<str>, u32>,
    authors: Vec<Box<[u32]>>,
    series: Vec<Box<[u32]>>,
    entries: Vec<(u32, Posting)>,
    word: String,
    scratch: Vec<(u32, u8)>,
}

impl IndexBuilder {
    /// Must be called once per distinct authors string, in the order ids are given out.
    pub fn define_authors(&mut self, text: &str) {
        let terms = self.terms(text);
        self.authors.push(terms);
    }

    pub fn define_series(&mut self, text: &str) {
        let terms = self.terms(text);
        self.series.push(terms);
    }

    pub fn add(&mut self, book: u32, title: &str, authors: u32, series: u32, lang: &str) {
        let title = self.terms(title);
        let lang = self.terms(lang);
        let mut scratch = std::mem::take(&mut self.scratch);
        for (terms, field) in [
            (&title, TITLE),
            (&self.authors[authors as usize], AUTHORS),
            (&self.series[series as usize], SERIES),
            (&lang, LANG),
        ] {
            for term in terms.iter() {
                match scratch.iter_mut().find(|(t, _)| t == term) {
                    Some((_, fields)) => *fields |= field,
                    None => scratch.push((*term, field)),
                }
            }
        }
        self.entries.extend(scratch.drain(..).map(|(term, fields)| (term, Posting { book, fields })));
        self.scratch = scratch;
    }

    fn terms(&mut self, text: &str) -> Box<[u32]> {
        let mut out = Vec::new();
        let mut word = std::mem::take(&mut self.word);
        for_each_word(text, &mut word, |word| {
            let id = match self.ids.get(word) {
                Some(id) => *id,
                None => {
                    let id = self.ids.len() as u32;
                    self.ids.insert(word.into(), id);
                    id
                }
            };
            out.push(id);
        });
        self.word = word;
        out.into()
    }

    pub fn finish(self) -> Index {
        let mut terms: Vec<(Box<str>, u32)> = self.ids.into_iter().collect();
        terms.par_sort_unstable();
        let mut rank = vec![0u32; terms.len()];
        for (new, (_, old)) in terms.iter().enumerate() {
            rank[*old as usize] = new as u32;
        }

        // Counting sort by term. It is stable, so postings stay ordered by book.
        let mut offsets = vec![0u32; terms.len() + 1];
        for (term, _) in &self.entries {
            offsets[rank[*term as usize] as usize + 1] += 1;
        }
        for i in 1..offsets.len() {
            offsets[i] += offsets[i - 1];
        }
        let mut next = offsets.clone();
        let mut postings = vec![Posting { book: 0, fields: 0 }; self.entries.len()];
        for (term, posting) in self.entries {
            let slot = &mut next[rank[term as usize] as usize];
            postings[*slot as usize] = posting;
            *slot += 1;
        }
        Index { terms: terms.into_iter().map(|(term, _)| term).collect(), offsets, postings }
    }
}

fn fold(c: char) -> impl Iterator<Item = char> {
    c.to_lowercase().map(|c| if c == 'ё' { 'е' } else { c })
}

fn for_each_word(text: &str, word: &mut String, mut found: impl FnMut(&str)) {
    word.clear();
    for c in text.chars() {
        if c.is_alphanumeric() {
            word.extend(fold(c));
        } else if !word.is_empty() {
            found(word);
            word.clear();
        }
    }
    if !word.is_empty() {
        found(word);
        word.clear();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortKey {
    /// Best match first; newest first when there is no query text.
    #[default]
    Relevance,
    Title,
    Authors,
    Series,
    Lang,
    Date,
    Size,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    pub text: String,
    pub columns: Columns,
    /// Any of these genre codes. Empty means no filter.
    pub genres: Vec<String>,
    pub lang: Option<String>,
    /// As in [`Book::format`].
    pub format: Option<String>,
    /// As in [`Book::source_id`].
    pub source: Option<usize>,
    pub year_from: Option<u32>,
    pub year_to: Option<u32>,
    pub sort: SortKey,
    pub descending: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Results {
    pub books: Vec<u32>,
    /// How many of the books match only by similar words.
    pub similar: usize,
    /// Codes and counts, most frequent first. The genre filter itself is not applied, so the
    /// list stays stable while genres are being picked.
    pub genres: Vec<(String, usize)>,
    /// Same, ignoring the language filter.
    pub langs: Vec<(String, usize)>,
    /// Same, ignoring the format filter.
    pub formats: Vec<(String, usize)>,
    /// How many books of each library, ignoring the library filter.
    pub sources: Vec<usize>,
    /// First and last year among the text matches.
    pub years: Option<(u32, u32)>,
}

pub fn search(catalog: &Catalog, query: &Query) -> Results {
    let mut scores = Vec::new();
    let mut text_matches = match_text(catalog, query, &mut scores);
    filter_columns(catalog, &query.columns, &mut text_matches);

    let years = text_matches
        .par_iter()
        .map(|id| catalog.book(*id).year())
        .filter(|year| *year > 1000)
        .fold(|| None, |range, year| merge(range, Some((year, year))))
        .reduce(|| None, merge);

    let selected: Vec<u16> =
        query.genres.iter().filter_map(|code| catalog.genres.find(code)).map(|id| id as u16).collect();
    let lang = query.lang.as_ref().map(|code| catalog.langs.find(code).map(|id| id as u16));
    let genre_ok =
        |book: &Book| query.genres.is_empty() || book.genre_ids().iter().any(|id| selected.contains(id));
    let lang_ok = |book: &Book| lang.is_none_or(|lang| lang == Some(book.lang_id()));

    // Collections write the same extension in different cases.
    let format_ok =
        query.format.as_ref().map(|format| flags(&catalog.exts, |ext| ext.to_uppercase() == *format));
    let format_ok = |book: &Book| format_ok.as_ref().is_none_or(|ok| ok[book.ext_id() as usize]);

    let source_ok = |book: &Book| query.source.is_none_or(|source| source == book.source_id());

    let mut source_counts = vec![0usize; catalog.sources.len()];
    let mut ext_counts = vec![0usize; catalog.exts.len()];
    let mut genre_counts = vec![0usize; catalog.genres.len()];
    let mut lang_counts = vec![0usize; catalog.langs.len()];
    let mut books = Vec::new();
    for id in text_matches {
        let book = catalog.book(id);
        let year = book.year();
        // A book without a date matches no year filter.
        if query.year_from.is_some_and(|from| year < from)
            || query.year_to.is_some_and(|to| year == 0 || year > to)
        {
            continue;
        }
        let (genre_ok, lang_ok, format_ok, source_ok) =
            (genre_ok(&book), lang_ok(&book), format_ok(&book), source_ok(&book));
        if lang_ok && format_ok && source_ok {
            for genre in book.genre_ids() {
                genre_counts[*genre as usize] += 1;
            }
        }
        if genre_ok && lang_ok && source_ok {
            ext_counts[book.ext_id() as usize] += 1;
        }
        if genre_ok && format_ok && source_ok {
            lang_counts[book.lang_id() as usize] += 1;
        }
        if genre_ok && lang_ok && format_ok {
            source_counts[book.source_id()] += 1;
            if source_ok {
                books.push(id);
            }
        }
    }

    sort(catalog, query, &scores, &mut books);
    let similar = match scores.is_empty() {
        true => 0,
        false => books.iter().filter(|book| scores[**book as usize] < EXACT_BONUS).count(),
    };
    Results {
        books,
        similar,
        genres: ranked(&catalog.genres, &genre_counts),
        langs: ranked(&catalog.langs, &lang_counts),
        formats: formats(catalog, &ext_counts),
        sources: source_counts,
        years,
    }
}

fn formats(catalog: &Catalog, ext_counts: &[usize]) -> Vec<(String, usize)> {
    let mut formats: Vec<(String, usize)> = Vec::new();
    for (ext, count) in ranked(&catalog.exts, ext_counts) {
        let format = ext.to_uppercase();
        match formats.iter_mut().find(|(known, _)| *known == format) {
            Some((_, total)) => *total += count,
            None => formats.push((format, count)),
        }
    }
    formats.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    formats
}

fn merge(a: Option<(u32, u32)>, b: Option<(u32, u32)>) -> Option<(u32, u32)> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    }
}

/// The distinct words of `text`. `None` for punctuation alone, which matches nothing.
fn words(text: &str, fields: u8) -> Option<Vec<Wanted>> {
    let mut words = Vec::new();
    for_each_word(text, &mut String::new(), |word| {
        let wanted = Wanted { word: word.to_owned(), fields };
        if !words.contains(&wanted) {
            words.push(wanted);
        }
    });
    (!words.is_empty() || text.trim().is_empty()).then_some(words)
}

/// Books matching the text and the text columns. `scores` is filled only when there is something
/// to rank.
fn match_text(catalog: &Catalog, query: &Query, scores: &mut Vec<f32>) -> Vec<u32> {
    let columns = &query.columns;
    let mut wanted = Vec::new();
    for (text, fields) in [
        (&query.text, ANYWHERE),
        (&columns.title, TITLE),
        (&columns.authors, AUTHORS),
        (&columns.series, SERIES),
    ] {
        match words(text, fields) {
            Some(words) => wanted.extend(words),
            None => return Vec::new(),
        }
    }
    if wanted.is_empty() {
        return (0..catalog.len() as u32).collect();
    }

    let exact = match_words(catalog, &wanted, false, scores);
    let matched = if exact.len() < ENOUGH && wanted.iter().any(|w| Pattern::new(&w.word).is_some()) {
        match_words(catalog, &wanted, true, scores)
    } else {
        exact.clone()
    };
    // Prefer titles that are little more than the query: "Чук и Гек" before "Чук и Гек. Рассказы".
    // Likewise, books by the author before anthologies with dozens of them.
    let title_words = wanted.iter().filter(|w| w.fields & TITLE != 0).count();
    let author_words = wanted.iter().filter(|w| w.fields == AUTHORS).count();
    let share =
        |words: usize, text: &str| (words as f32 / text.split_whitespace().count().max(1) as f32).min(1.0);
    for id in &matched {
        let book = catalog.book(*id);
        scores[*id as usize] += share(title_words, book.title()) + share(author_words, book.authors());
    }
    for book in exact {
        scores[book as usize] += EXACT_BONUS;
    }
    matched
}

/// Books matching every word, each with the sum of its word scores.
fn match_words(catalog: &Catalog, wanted: &[Wanted], similar: bool, scores: &mut Vec<f32>) -> Vec<u32> {
    *scores = vec![0.0; catalog.len()];
    let mut word_scores = vec![0.0; catalog.len()];
    let mut matched: Option<Vec<u32>> = None;
    for wanted in wanted {
        let hits = catalog.index.score(wanted, similar, &mut word_scores);
        let kept = match matched.take() {
            None => hits.clone(),
            Some(previous) => previous.into_iter().filter(|b| word_scores[*b as usize] > 0.0).collect(),
        };
        for book in &kept {
            scores[*book as usize] += word_scores[*book as usize];
        }
        for book in hits {
            word_scores[book as usize] = 0.0;
        }
        matched = Some(kept);
    }
    matched.unwrap_or_default()
}

/// Applies the columns that are not searched as text.
fn filter_columns(catalog: &Catalog, columns: &Columns, books: &mut Vec<u32>) {
    if let Some(range) = filter::dates(&columns.date) {
        books.retain(|id| range.contains(&catalog.book(*id).date()));
    }
    let codes = folded_words(&columns.lang);
    if !codes.is_empty() {
        let fits = flags(&catalog.langs, |code| codes.iter().any(|c| code.starts_with(c.as_str())));
        books.retain(|id| fits[catalog.book(*id).lang_id() as usize]);
    }
    let wanted = folded_words(&columns.genres);
    if !wanted.is_empty() {
        let fits = flags(&catalog.genres, |code| {
            let label = folded_words(genres::label(code));
            wanted.iter().all(|wanted| label.iter().any(|word| word.starts_with(wanted.as_str())))
        });
        books.retain(|id| catalog.book(*id).genre_ids().iter().any(|genre| fits[*genre as usize]));
    }
}

fn folded_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    for_each_word(text, &mut String::new(), |word| words.push(word.to_owned()));
    words
}

fn flags(names: &super::catalog::Names, fits: impl Fn(&str) -> bool) -> Vec<bool> {
    (0..names.len()).map(|id| fits(names.get(id))).collect()
}

fn ranked(names: &super::catalog::Names, counts: &[usize]) -> Vec<(String, usize)> {
    let mut out: Vec<_> = counts
        .iter()
        .enumerate()
        .filter(|(_, count)| **count > 0)
        .map(|(id, count)| (names.get(id).to_owned(), *count))
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn sort(catalog: &Catalog, query: &Query, scores: &[f32], books: &mut [u32]) {
    let newest =
        |a: &u32, b: &u32| catalog.book(*b).date().cmp(&catalog.book(*a).date()).then_with(|| b.cmp(a));
    let directed = |order: Ordering| if query.descending { order.reverse() } else { order };
    let text = |books: &mut [u32], value: fn(&Book) -> String| {
        // Folding once per book is far cheaper than once per comparison. Empty values go last
        // in either direction.
        let mut keyed: Vec<(String, u32)> =
            books.par_iter().map(|id| (value(&catalog.book(*id)), *id)).collect();
        keyed.par_sort_by(|(a, x), (b, y)| {
            a.is_empty().cmp(&b.is_empty()).then_with(|| directed(a.cmp(b))).then_with(|| x.cmp(y))
        });
        for (slot, (_, id)) in books.iter_mut().zip(keyed) {
            *slot = id;
        }
    };
    match query.sort {
        SortKey::Relevance if scores.is_empty() => books.par_sort_by(newest),
        SortKey::Relevance => books.par_sort_by(|a, b| {
            scores[*b as usize].total_cmp(&scores[*a as usize]).then_with(|| newest(a, b))
        }),
        SortKey::Title => text(books, |b| sort_text(b.title())),
        SortKey::Authors => text(books, |b| sort_text(b.authors())),
        SortKey::Series => text(books, |b| match sort_text(b.series()) {
            series if series.is_empty() => series,
            series => format!("{series}\0{:09}", b.series_number().unwrap_or(999_999_999)),
        }),
        SortKey::Lang => text(books, |b| b.lang().to_owned()),
        SortKey::Date => books.par_sort_by(|a, b| {
            directed(catalog.book(*a).date().cmp(&catalog.book(*b).date())).then_with(|| a.cmp(b))
        }),
        SortKey::Size => books.par_sort_by(|a, b| {
            directed(catalog.book(*a).size().cmp(&catalog.book(*b).size())).then_with(|| a.cmp(b))
        }),
    }
}

/// Ignores case, е/ё and leading quotes or dashes.
fn sort_text(value: &str) -> String {
    value.trim_start_matches(|c: char| !c.is_alphanumeric()).chars().flat_map(fold).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::inpx::{Layout, parse_row};

    /// authors, genres, title, series, number, date, lang
    type Sample = [&'static str; 7];

    fn catalog(rows: &[Sample]) -> Catalog {
        let mut builder = super::super::catalog::Builder::new(rows.len());
        builder.source(Default::default());
        builder.archive("a.zip");
        for (i, [authors, genres, title, series, no, date, lang]) in rows.iter().enumerate() {
            let file = i.to_string();
            let line = [*authors, genres, title, series, no, &file, "10", &file, "0", "fb2", date, lang];
            builder.push(&parse_row(&line.join("\x04"), &Layout::default()).unwrap());
        }
        builder.finish()
    }

    fn sample() -> Catalog {
        catalog(&[
            ["Гайдар,Аркадий,", "child", "Чук и Гек. Рассказы", "", "", "2018-01-01", "ru"],
            ["Гайдар,Аркадий,", "child:prose", "Чук и Гек", "Школа", "10", "2008-01-01", "ru"],
            ["Пчёлкин,Иван,", "prose", "Мёд", "Школа", "2", "2010-01-01", "RU"],
            ["Smith,John,", "", "Honey", "", "", "", "en"],
        ])
    }

    fn find(catalog: &Catalog, text: &str) -> Vec<u32> {
        search(catalog, &Query { text: text.into(), ..Default::default() }).books
    }

    #[test]
    fn every_word_must_match_a_prefix_in_some_field() {
        let c = sample();
        assert_eq!(find(&c, "чук гайд"), [1, 0], "closest title first");
        assert_eq!(find(&c, "ГЕК аркадий"), [1, 0]);
        assert_eq!(find(&c, "чук smith"), [0u32; 0]);
        assert_eq!(find(&c, "ук"), [0u32; 0], "only word beginnings match");
        assert_eq!(find(&c, "мед"), [2]);
        assert_eq!(find(&c, "мёд пчелкин"), [2]);
        assert_eq!(find(&c, "школа"), [2, 1]);
        assert_eq!(find(&c, "..."), [0u32; 0]);
        assert_eq!(find(&c, "  "), [0, 2, 1, 3], "newest first");
    }

    #[test]
    fn filters_combine_and_facets_ignore_their_own_filter() {
        let c = sample();
        let q = Query { genres: vec!["child".into()], ..Default::default() };
        let r = search(&c, &q);
        assert_eq!(r.books, [0, 1]);
        let genres: Vec<_> = r.genres.iter().map(|(g, n)| (g.as_str(), *n)).collect();
        assert_eq!(genres, [("child", 2), ("prose", 2), ("", 1)]);
        assert_eq!(r.langs, [("ru".to_owned(), 2)]);
        assert_eq!(r.years, Some((2008, 2018)));

        let q = Query { lang: Some("ru".into()), year_to: Some(2010), ..Default::default() };
        assert_eq!(search(&c, &q).books, [2, 1], "language codes are case-insensitive");
        let q = Query { year_to: Some(2030), ..Default::default() };
        assert_eq!(search(&c, &q).books, [0, 2, 1], "undated books match no year filter");
        let q = Query { genres: vec!["unknown".into()], ..Default::default() };
        assert!(search(&c, &q).books.is_empty());
        let q = Query { genres: vec!["".into()], ..Default::default() };
        assert_eq!(search(&c, &q).books, [3]);
    }

    #[test]
    fn formats_are_counted_and_filtered_in_any_case() {
        let mut builder = super::super::catalog::Builder::new(4);
        builder.source(Default::default());
        builder.archive("a.zip");
        for (ext, lang) in [("epub", "ru"), ("fb2", "ru"), ("PDF", "ru"), ("FB2", "en")] {
            let line = ["", "", "Книга", "", "", "1", "10", "1", "0", ext, "", lang].join("\x04");
            builder.push(&parse_row(&line, &Layout::default()).unwrap());
        }
        let c = builder.finish();
        let all = search(&c, &Query::default()).formats;
        assert_eq!((all.len(), all[0].clone()), (3, ("FB2".to_owned(), 2)));

        let r = search(&c, &Query { format: Some("FB2".into()), ..Default::default() });
        assert_eq!((r.books.len(), r.formats.len()), (2, 3));
        assert_eq!(r.langs.iter().map(|(_, count)| count).sum::<usize>(), 2);
        let q = Query { format: Some("FB2".into()), lang: Some("en".into()), ..Default::default() };
        assert_eq!(search(&c, &q).books, [3]);
    }

    #[test]
    fn similar_words_come_after_exact_ones() {
        let c = catalog(&[
            ["Стругацкий,Аркадий,", "sf", "Пикник на обочине", "", "", "2020-01-01", "ru"],
            ["Иванов,Иван,", "sf", "Стругацкие", "", "", "2010-01-01", "ru"],
            ["Булгаков,Михаил,", "prose", "Мастер и Маргарита", "", "", "2010-01-01", "ru"],
        ]);
        let r = search(&c, &Query { text: "стругацкие".into(), ..Default::default() });
        assert_eq!((r.books, r.similar), (vec![1, 0], 1));
        let r = search(&c, &Query { text: "булгоков мастером".into(), ..Default::default() });
        assert_eq!((r.books, r.similar), (vec![2], 1));
        assert_eq!(find(&c, "булгоков пикник"), [0u32; 0], "every word is still required");
    }

    #[test]
    fn enough_exact_matches_leave_similar_words_out() {
        let mut rows = vec![["", "", "Войны", "", "", "", "ru"]];
        rows.resize(1 + ENOUGH, ["", "", "Война", "", "", "", "ru"]);
        let r = search(&catalog(&rows), &Query { text: "война".into(), ..Default::default() });
        assert_eq!((r.books.len(), r.similar), (ENOUGH, 0));
    }

    #[test]
    fn column_filters_look_only_at_their_column() {
        let c = sample();
        let by = |set: fn(&mut Columns)| {
            let mut query = Query::default();
            set(&mut query.columns);
            search(&c, &query).books
        };
        assert_eq!(by(|f| f.title = "чук".into()), [1, 0]);
        assert_eq!(by(|f| f.title = "гайдар".into()), [0u32; 0]);
        assert_eq!(by(|f| f.authors = "гайдар".into()), [0, 1]);
        assert_eq!(by(|f| f.series = "школа".into()), [2, 1]);
        assert_eq!(by(|f| f.lang = "en, r".into()), [0, 2, 1, 3]);
        assert_eq!(by(|f| f.lang = "e".into()), [3]);
        assert_eq!(by(|f| f.date = "2008-2010".into()), [2, 1]);
        assert_eq!(by(|f| f.date = "<2030".into()), [0, 2, 1], "undated books match no date");
        assert_eq!(by(|f| f.date = "20".into()), [0, 2, 1, 3], "unfinished");
        assert_eq!(by(|f| f.title = "...".into()), [0u32; 0]);
        assert_eq!(by(|f| (f.title, f.authors) = ("мед".into(), "иван".into())), [2]);
    }

    #[test]
    fn author_column_puts_anthologies_last() {
        let c = catalog(&[
            ["Лем,Станислав,", "sf", "Солярис", "", "", "2010-01-01", "ru"],
            ["Лем,Станислав,:Азимов,Айзек,", "sf", "Сборник", "", "", "2020-01-01", "ru"],
        ]);
        let columns = Columns { authors: "лем".into(), ..Default::default() };
        assert_eq!(search(&c, &Query { columns, ..Default::default() }).books, [0, 1]);
    }

    #[test]
    fn genre_column_matches_the_name_shown() {
        let c = sample();
        let word = genres::label("child_sf").split_whitespace().next().unwrap().to_uppercase();
        let c2 = catalog(&[["", "child_sf", "А", "", "", "", "ru"], ["", "", "Б", "", "", "", "ru"]]);
        let query = |text: &str| Query {
            columns: Columns { genres: text.into(), ..Default::default() },
            ..Default::default()
        };
        assert_eq!(search(&c2, &query(&word)).books, [0]);
        assert!(search(&c, &query("нетжанра")).books.is_empty());
    }

    #[test]
    fn sorts_by_column() {
        let c = sample();
        let by = |sort, descending| search(&c, &Query { sort, descending, ..Default::default() }).books;
        assert_eq!(by(SortKey::Title, false), [3, 2, 1, 0]);
        assert_eq!(by(SortKey::Title, true), [0, 1, 2, 3]);
        assert_eq!(by(SortKey::Series, false), [2, 1, 0, 3], "numeric order, no series last");
        assert_eq!(by(SortKey::Date, true), [0, 2, 1, 3]);
    }
}
