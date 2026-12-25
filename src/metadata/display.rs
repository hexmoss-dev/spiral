//! How the facts are put into words for the details panel.

use super::{Facts, tr};

impl Facts {
    /// The facts worth a row, in the order they are shown: title and value.
    pub fn rows(&self, clock_24h: bool) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        let mut add = |title: String, value: Option<String>| {
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                rows.push((title, value));
            }
        };
        add(tr!("title"), self.title.clone());
        add(tr!("author"), self.author.clone());
        add(tr!("pages"), self.pages.map(|n| n.to_string()));
        add(tr!("page-size"), self.page_text());
        add(tr!("words"), self.words.map(|n| n.to_string()));
        add(tr!("slides"), self.slides.map(|n| n.to_string()));
        add(tr!("artist"), self.artist.clone());
        add(tr!("album"), self.album.clone());
        // Said only where it is not the artist again.
        add(
            tr!("album-artist"),
            self.album_artist
                .clone()
                .filter(|a| Some(a) != self.artist.as_ref()),
        );
        add(
            tr!("track"),
            self.track.map(|n| match self.tracks {
                Some(of) if of >= n => tr!("number-of-total", number = n, total = of),
                _ => n.to_string(),
            }),
        );
        add(tr!("year"), self.year.map(|y| y.to_string()));
        add(tr!("genre"), self.genre.clone());
        add(
            tr!("dimensions"),
            self.width
                .zip(self.height)
                .map(|(w, h)| format!("{w} × {h}")),
        );
        add(tr!("duration"), self.duration.map(duration_text));
        add(
            tr!("taken"),
            self.taken
                .as_deref()
                .and_then(|iso| taken_text(iso, clock_24h)),
        );
        add(tr!("camera"), self.camera.clone());
        add(tr!("lens"), self.lens.clone());
        add(tr!("exposure"), self.exposure_text());
        add(tr!("video"), self.video_text());
        add(tr!("audio"), self.audio_text());
        add(
            tr!("audio-tracks"),
            self.audio_tracks.map(|n| n.to_string()),
        );
        add(
            tr!("subtitles"),
            self.subtitles
                .as_deref()
                .map(language_names)
                .or_else(|| self.subtitle_tracks.map(|n| n.to_string())),
        );
        rows
    }

    /// "210 × 297 mm (A4)"
    pub(super) fn page_text(&self) -> Option<String> {
        let (w, h) = self.page_width.zip(self.page_height)?;
        let mm = |points: f64| (points * 25.4 / 72.0).round().to_string();
        let size = unit(&tr!("value-mm", value = format!("{} × {}", mm(w), mm(h))));
        Some(match &self.paper {
            Some(paper) => {
                let mut name = paper.chars();
                let first = name.next().map(|c| c.to_uppercase().collect::<String>());
                format!("{size} ({}{})", first.unwrap_or_default(), name.as_str())
            }
            None => size,
        })
    }

    fn exposure_text(&self) -> Option<String> {
        let parts: Vec<String> = [
            self.aperture.map(|f| format!("f/{}", trimmed(f, 1))),
            self.exposure
                .map(|t| unit(&tr!("value-s", value = shutter(t)))),
            self.iso.map(|n| unit(&format!("ISO {n}"))),
            self.focal
                .map(|mm| unit(&tr!("value-mm", value = trimmed(mm, 1)))),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    fn video_text(&self) -> Option<String> {
        let fps = self
            .fps
            .map(|f| unit(&tr!("value-fps", value = trimmed(f, 2))));
        join([self.video.clone(), fps])
    }

    fn audio_text(&self) -> Option<String> {
        let channels = self.channels.map(|n| match n {
            1 => tr!("mono"),
            2 => tr!("stereo"),
            n => tr!("count-channel", count = n),
        });
        let rate = self.rate.map(|hz| {
            unit(&tr!(
                "value-khz",
                value = trimmed(f64::from(hz) / 1000.0, 3)
            ))
        });
        let bitrate = self
            .bitrate
            .map(|b| unit(&tr!("value-kbit-s", value = (b / 1000).to_string())));
        let depth = self.depth.map(|d| unit(&tr!("value-bit", value = d)));
        join([self.audio.clone(), channels, rate, depth, bitrate])
    }
}

pub(super) fn language_names(codes: &str) -> String {
    codes.to_owned()
}

/// A number and its unit, kept on one line when the panel wraps the rest.
pub(super) fn unit(text: &str) -> String {
    text.replace(' ', "\u{a0}")
}

pub(super) fn join<const N: usize>(parts: [Option<String>; N]) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// `n` with at most `places` decimals and none that are zero: 2.8, 35, 29.97.
pub(super) fn trimmed(n: f64, places: usize) -> String {
    let s = format!("{n:.places$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// A shutter speed as photographers write it: 1/250 up to a quarter of a second, 0.6 and
/// 2.5 above.
pub(super) fn shutter(seconds: f64) -> String {
    if seconds <= 0.25 {
        format!("1/{}", (1.0 / seconds).round())
    } else {
        trimmed(seconds, 1)
    }
}

/// 3:07, or 1:02:03 past the hour.
pub(super) fn duration_text(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub(super) fn taken_text(iso: &str, clock_24h: bool) -> Option<String> {
    if let Ok(ts) = iso.parse::<jiff::Timestamp>() {
        return Some(crate::file_utils::full_date(&ts, clock_24h));
    }
    let dt = iso.parse::<jiff::civil::DateTime>().ok()?;
    let fmt = if clock_24h {
        "%Y-%m-%d, %H:%M"
    } else {
        "%Y-%m-%d, %-I:%M %p"
    };
    Some(dt.strftime(fmt).to_string())
}
