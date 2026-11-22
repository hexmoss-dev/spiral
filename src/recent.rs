//! Recently used files read from `$XDG_DATA_HOME/recently-used.xbel`.

use std::path::PathBuf;

use jiff::Timestamp;
use meridian_desktop::exec::path_of_uri;
use meridian_files::user;

#[derive(Debug, Clone)]
pub struct RecentItem {
    pub path: PathBuf,
    pub modified: Option<Timestamp>,
}

/// Local files from `recently-used.xbel`, most recent first.
pub fn list() -> Vec<RecentItem> {
    let xbel = user::data_home().join("recently-used.xbel");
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
mod tests {
    use super::*;

    #[test]
    fn parses_xbel_bookmarks_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let ua = meridian_desktop::exec::uri_of_path(&a);
        let ub = meridian_desktop::exec::uri_of_path(&b);
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="{ua}" modified="2026-01-01T10:00:00Z"/>
  <bookmark href="{ub}" modified="2026-02-01T10:00:00Z"/>
  <bookmark href="file:///does/not/exist" modified="2026-03-01T10:00:00Z"/>
</xbel>"#
        );
        let items = parse_xbel(&xml);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].path, b);
        assert_eq!(items[1].path, a);
    }
}
