use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use typerelay_client::database::Database;

#[derive(Clone, Debug)]
pub struct Entry {
    pub library: String,
    pub library_id: String,
    pub id: String,
    pub trigger: String,
    pub title: String,
    pub kind: String,
    pub text: String,
    pub duplicate: bool,
}

impl Entry {
    pub fn preview(&self) -> String {
        let first = self.text.lines().next().unwrap_or("");
        let mut out = String::new();
        for ch in first.chars() {
            match ch {
                '\t' => out.push(' '),
                '\r' => {}
                c if c.is_control() => out.push(' '),
                c => out.push(c),
            }
            if out.chars().count() >= 60 {
                out.push('…');
                break;
            }
        }
        out
    }
}

/// Active records from every active library, with personal abbreviations applied.
pub fn entries(db: &Database) -> Result<Vec<Entry>> {
    let mut rows = Vec::new();
    for library in db.libraries()? {
        if library["state"] != "active" {
            continue;
        }
        let library_id = library["_id"].as_str().context("Library has no ID")?;
        let library_name = library["name"].as_str().unwrap_or(library_id).to_owned();
        for record in db.effective_records(library_id)? {
            if record["state"] != "active" {
                continue;
            }
            let content = &record["content"];
            let kind = content["type"].as_str().unwrap_or("plain_text").to_owned();
            let mut text = content["text"].as_str().unwrap_or("").to_owned();
            if kind == "rich_text" && text.is_empty() {
                text = content["markdown"].as_str().unwrap_or("").to_owned();
            }
            rows.push(Entry {
                library: library_name.clone(),
                library_id: library_id.to_owned(),
                id: record["id"].as_str().unwrap_or("").to_owned(),
                trigger: record["effective_trigger"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned(),
                title: record["title"].as_str().unwrap_or("").to_owned(),
                kind,
                text,
                duplicate: false,
            });
        }
    }

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for row in &rows {
        if !row.trigger.is_empty() {
            *counts.entry(row.trigger.clone()).or_default() += 1;
        }
    }
    for row in &mut rows {
        row.duplicate =
            !row.trigger.is_empty() && counts.get(&row.trigger).copied().unwrap_or(0) > 1;
    }
    rows.sort_by(|a, b| {
        a.library
            .to_lowercase()
            .cmp(&b.library.to_lowercase())
            .then_with(|| a.trigger.cmp(&b.trigger))
            .then_with(|| a.title.cmp(&b.title))
    });
    Ok(rows)
}

pub fn find<'a>(rows: &'a [Entry], trigger: &str, library: Option<&str>) -> Result<&'a Entry> {
    let matches: Vec<&Entry> = rows
        .iter()
        .filter(|row| row.trigger == trigger && library.is_none_or(|name| row.library == name))
        .collect();
    match matches.as_slice() {
        [] => bail!(
            "No snippet with trigger {trigger:?}{}",
            library
                .map(|name| format!(" in library {name:?}"))
                .unwrap_or_default()
        ),
        [one] => Ok(one),
        many => {
            let libraries: Vec<&str> = many.iter().map(|row| row.library.as_str()).collect();
            bail!(
                "Trigger {trigger:?} exists in several libraries ({}); pass --library",
                libraries.join(", ")
            )
        }
    }
}

pub fn matches_query(row: &Entry, query: &str) -> bool {
    let query = query.to_lowercase();
    row.trigger.to_lowercase().contains(&query)
        || row.title.to_lowercase().contains(&query)
        || row.text.to_lowercase().contains(&query)
        || row.library.to_lowercase().contains(&query)
}
