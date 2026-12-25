//! Audio and video metadata read via `ffprobe` when available inside the sandbox.

use std::path::Path;

pub(super) fn probe_media(path: &Path) -> Vec<(&'static str, String)> {
    let Ok(ran) = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration,bit_rate:format_tags=title,artist,album,album_artist,genre,track,date:stream=codec_type,codec_name,width,height,r_frame_rate,channels,sample_rate,bits_per_raw_sample",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !ran.status.success() {
        return Vec::new();
    }
    parse_ffprobe_output(&String::from_utf8_lossy(&ran.stdout))
}

fn parse_ffprobe_output(stdout: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut codec_type = String::new();
    let mut audio_tracks = 0u32;
    let mut subtitle_tracks = 0u32;
    for line in stdout.lines() {
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let val = val.trim();
        if val.is_empty() || val == "N/A" {
            continue;
        }
        match key {
            "codec_type" => {
                val.clone_into(&mut codec_type);
                if val == "audio" {
                    audio_tracks += 1;
                } else if val == "subtitle" {
                    subtitle_tracks += 1;
                }
            }
            "codec_name" => {
                if codec_type == "video" {
                    out.push(("video", val.to_uppercase()));
                } else if codec_type == "audio" {
                    out.push(("audio", val.to_uppercase()));
                }
            }
            "width" if codec_type == "video" => out.push(("width", val.to_owned())),
            "height" if codec_type == "video" => out.push(("height", val.to_owned())),
            "r_frame_rate" if codec_type == "video" => {
                if let Some((num, den)) = val.split_once('/')
                    && let (Ok(n), Ok(d)) = (num.parse::<f64>(), den.parse::<f64>())
                    && d > 0.0
                    && n > 0.0
                {
                    out.push(("fps", (n / d).to_string()));
                }
            }
            "channels" if codec_type == "audio" => out.push(("channels", val.to_owned())),
            "sample_rate" if codec_type == "audio" => out.push(("rate", val.to_owned())),
            "bits_per_raw_sample" if codec_type == "audio" => out.push(("depth", val.to_owned())),
            "duration" => {
                if let Ok(sec) = val.parse::<f64>()
                    && sec.is_finite()
                    && sec > 0.0
                {
                    out.push(("duration", ((sec * 1000.0).round() as u64).to_string()));
                }
            }
            "bit_rate" => out.push(("bitrate", val.to_owned())),
            "TAG:title" | "TAG:TITLE" => out.push(("title", val.to_owned())),
            "TAG:artist" | "TAG:ARTIST" => out.push(("artist", val.to_owned())),
            "TAG:album" | "TAG:ALBUM" => out.push(("album", val.to_owned())),
            "TAG:album_artist" | "TAG:ALBUM_ARTIST" => out.push(("album_artist", val.to_owned())),
            "TAG:genre" | "TAG:GENRE" => out.push(("genre", val.to_owned())),
            "TAG:track" | "TAG:TRACK" => {
                if let Some((n, of)) = val.split_once('/') {
                    out.push(("track", n.trim().to_owned()));
                    out.push(("tracks", of.trim().to_owned()));
                } else {
                    out.push(("track", val.to_owned()));
                }
            }
            "TAG:date" | "TAG:DATE" => {
                if let Some(year) = val
                    .get(..4)
                    .filter(|y| y.chars().all(|c| c.is_ascii_digit()))
                {
                    out.push(("year", year.to_owned()));
                }
            }
            _ => {}
        }
    }
    if audio_tracks > 1 {
        out.push(("audio_tracks", audio_tracks.to_string()));
    }
    if subtitle_tracks > 0 {
        out.push(("subtitle_tracks", subtitle_tracks.to_string()));
    }
    out
}
