//! Recently used files read from `$XDG_DATA_HOME/recently-used.xbel`.

use std::path::PathBuf;

use jiff::Timestamp;
use meridian_desktop::exec::path_of_uri;

#[derive(Debug, Clone)]
pub struct RecentItem {
    pub path: PathBuf,
    pub modified: Option<Timestamp>,
}

/// Local files from `recently-used.xbel`, most recent first.
pub fn list() -> Vec<RecentItem> {
    let xbel = meridian_dirs::data_home().join("recently-used.xbel");
    let Ok(text) = std::fs::read_to_string(&xbel) else {
        return Vec::new();
    };
    parse_xbel(&text)
}

fn parse_xbel(xml: &str) -> Vec<RecentItem> {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return Vec::new();
    };
    let mut items: Vec<RecentItem> = doc
        .descendants()
        .filter(|n| n.has_tag_name("bookmark"))
        .filter_map(|n| {
            let href = n.attribute("href")?;
            let path = path_of_uri(href)?;
            if !path.exists() {
                return None;
            }
            let ts = n
                .attribute("modified")
                .or_else(|| n.attribute("visited"))
                .or_else(|| n.attribute("added"))
                .and_then(|s| s.parse::<Timestamp>().ok());
            Some(RecentItem { path, modified: ts })
        })
        .collect();
    items.sort_by_key(|a| std::cmp::Reverse(a.modified));
    items
}

#[cfg(test)]
mod tests;
