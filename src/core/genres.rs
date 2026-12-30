//! Human names for INPX genre codes.

use std::{collections::HashMap, sync::LazyLock};

use serde::Deserialize;

#[derive(Deserialize)]
struct Label {
    name: String,
}

static LABELS: LazyLock<HashMap<String, Label>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../assets/genres.ru.json")).expect("bundled genre file is valid")
});

/// The label, or the code itself: real collections carry codes nobody has named.
pub fn label(code: &str) -> &str {
    match LABELS.get(code) {
        Some(label) if !label.name.is_empty() => &label.name,
        _ if code.is_empty() => "Без жанра",
        _ => code,
    }
}
