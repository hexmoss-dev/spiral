use super::*;

#[test]
fn detects_rust_toml_shebang_and_plain_text_fallback() {
    let rust = SyntectHighlighter::for_document(Some(Path::new("main.rs")), None);
    assert_eq!(rust.syntax_name(), "Rust");

    let upper_rust = SyntectHighlighter::for_document(Some(Path::new("MAIN.RS")), None);
    assert_eq!(upper_rust.syntax_name(), "Rust");

    let toml = SyntectHighlighter::for_document(Some(Path::new("Cargo.toml")), None);
    assert_eq!(toml.syntax_name(), "TOML");

    let makefile = SyntectHighlighter::for_document(Some(Path::new("Makefile")), None);
    assert_eq!(makefile.syntax_name(), "Makefile");

    let script =
        SyntectHighlighter::for_document(Some(Path::new("deploy")), Some("#!/usr/bin/env bash"));
    assert!(
        script.syntax_name().contains("Bourne Again Shell")
            || script.syntax_name().contains("Bash"),
        "unexpected syntax {}",
        script.syntax_name()
    );

    let plain = SyntectHighlighter::for_document(Some(Path::new("notes.unknownext")), None);
    assert_eq!(plain.syntax_name(), "Plain Text");
}

#[test]
fn highlights_tokens_and_uses_distinct_light_and_dark_theme_colors() {
    let rust = SyntectHighlighter::for_document(Some(Path::new("lib.rs")), None);
    let dark_spans = rust.highlight_line(0, "pub fn answer() -> u32 { 42 }", true);
    let light_spans = rust.highlight_line(0, "pub fn answer() -> u32 { 42 }", false);
    assert_ne!(dark_spans, []);
    assert_ne!(light_spans, []);
    assert_ne!(dark_spans, light_spans);

    let toml = SyntectHighlighter::for_document(Some(Path::new("Cargo.toml")), None);
    let toml_header = toml.highlight_line(0, "[package]", true);
    let toml_kv_dark = toml.highlight_line(1, "name = \"spiral\"", true);
    let toml_kv_light = toml.highlight_line(1, "name = \"spiral\"", false);
    assert_ne!(toml_header, []);
    assert_ne!(toml_kv_dark, []);
    assert_ne!(toml_kv_light, []);
    assert_ne!(toml_kv_dark, toml_kv_light);

    let plain = SyntectHighlighter::for_document(Some(Path::new("notes.unknownext")), None);
    assert_eq!(plain.highlight_line(0, "plain words", true), Vec::new());
}

#[test]
fn multiline_state_and_theme_switch_stay_consistent_across_checkpoints() {
    use std::fmt::Write;

    let mut source = String::from("/* block comment\n");
    for idx in 0..40 {
        let _ = writeln!(source, "line {idx} still commented");
    }
    source.push_str("*/\npub fn done() -> bool { true }\n");

    let buffer = CodeBuffer::from_str(&source);
    let hl = SyntectHighlighter::for_document(Some(Path::new("sample.rs")), None);

    hl.prepare(&buffer, 20..43, true);
    let dark_comment = hl.highlight_line(25, buffer.line(25).unwrap(), true);
    let dark_fn = hl.highlight_line(42, buffer.line(42).unwrap(), true);
    assert_ne!(dark_comment, []);
    assert_ne!(dark_fn, []);

    hl.prepare(&buffer, 20..43, false);
    let light_fn = hl.highlight_line(42, buffer.line(42).unwrap(), false);
    assert_ne!(light_fn, []);
    assert_ne!(dark_fn, light_fn);
}

#[test]
fn oversized_minified_line_is_skipped_safely() {
    let huge = "a".repeat(MAX_HIGHLIGHT_LINE_BYTES + 128);
    let hl = SyntectHighlighter::for_document(Some(Path::new("bundle.js")), None);
    assert_eq!(hl.highlight_line(0, &huge, true), Vec::new());
}
