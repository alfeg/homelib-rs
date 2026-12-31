//! What people type into the column headers of the table.

use std::ops::RangeInclusive;

/// Filters of single columns. An empty or unfinished one filters nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Columns {
    pub title: String,
    pub authors: String,
    pub series: String,
    /// Beginnings of words of a genre name.
    pub genres: String,
    /// Beginnings of language codes, any of them.
    pub lang: String,
    /// `2020`, `2020-05`, `2015-2020`, `>2015`, `<2020`.
    pub date: String,
}

/// Bounds as `yyyymmdd`, both included.
pub fn dates(text: &str) -> Option<RangeInclusive<u32>> {
    let text = compact(text);
    let year = |text: &str| text.parse::<u32>().ok().filter(|_| text.len() == 4);
    let start = |year: u32| year * 10_000;
    let end = |year: u32| year * 10_000 + 9_999;
    if let Some(rest) = text.strip_prefix('>') {
        return Some(start(year(rest)?)..=u32::MAX);
    }
    if let Some(rest) = text.strip_prefix('<') {
        return Some(1..=end(year(rest)?));
    }
    let parts: Vec<&str> = text.split('-').collect();
    let two = |text: &str| text.parse::<u32>().ok().filter(|n| text.len() == 2 && *n > 0);
    match parts[..] {
        [one] => year(one).map(|y| start(y)..=end(y)),
        ["", to] => year(to).map(|y| 1..=end(y)),
        [from, ""] => year(from).map(|y| start(y)..=u32::MAX),
        [from, to] if to.len() == 4 => Some(start(year(from)?)..=end(year(to)?)),
        [y, m] => {
            let month = start(year(y)?) + two(m).filter(|m| *m <= 12)? * 100;
            Some(month..=month + 99)
        }
        [y, m, d] => {
            let day = start(year(y)?) + two(m)? * 100 + two(d)?;
            Some(day..=day)
        }
        _ => None,
    }
}

/// Without spaces and with every dash the same.
fn compact(text: &str) -> String {
    let text = text.chars().filter(|c| !c.is_whitespace());
    text.map(|c| if matches!(c, '–' | '—') { '-' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_years_ranges_or_the_beginning_of_a_date() {
        assert_eq!(dates("2020"), Some(20_200_000..=20_209_999));
        assert_eq!(dates(" 2015 – 2020 "), Some(20_150_000..=20_209_999));
        assert_eq!(dates("2015-"), Some(20_150_000..=u32::MAX));
        assert_eq!(dates(">2015"), dates("2015-"));
        assert_eq!(dates("<2015"), Some(1..=20_159_999));
        assert_eq!(dates("-2015"), dates("<2015"));
        assert_eq!(dates("2021-12"), Some(20_211_200..=20_211_299));
        assert_eq!(dates("2021-12-10"), Some(20_211_210..=20_211_210));
        for unfinished in ["", "20", "2015-2", "2015-20", "2015-202", ">", "год", "2015-2016-2017", "-"] {
            assert_eq!(dates(unfinished), None, "{unfinished}");
        }
    }
}
