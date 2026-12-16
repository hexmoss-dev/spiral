//! Lazy `syntect`-backed [`SyntaxHighlighter`] with per-line checkpoint caching
//! and automatic Light/Dark theme selection for read-only text previews.

use std::{cell::RefCell, ops::Range, path::Path, sync::LazyLock};

use meridian_toolkit::{CodeBuffer, CodeSpan, SyntaxHighlighter};
use syntect::{
    highlighting::{
        Color as SyntectColor, FontStyle, HighlightIterator, HighlightState, Highlighter,
        Style as SyntectStyle, Theme, ThemeSet,
    },
    parsing::{ParseState, ScopeStack, ScopeStackOp, SyntaxDefinition, SyntaxReference, SyntaxSet},
};

const CHECKPOINT_STRIDE: usize = 16;
const MAX_HIGHLIGHT_LINE_BYTES: usize = 16 * 1024;
const DARK_THEME: &str = "base16-ocean.dark";
const LIGHT_THEME: &str = "InspiredGitHub";

// syntect's bundled syntax set omits TOML; register a minimal grammar so
// Cargo.toml and configuration files highlight natively.
const TOML_SYNTAX: &str = r#"%YAML 1.2
---
name: TOML
file_extensions: [toml]
scope: source.toml
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.toml
    - match: '^\s*(\[\[?[^\]]+\]\]?)'
      captures:
        1: entity.name.section.toml
    - match: '"""'
      scope: punctuation.definition.string.begin.toml
      push: multiline_basic_string
    - match: "'''"
      scope: punctuation.definition.string.begin.toml
      push: multiline_literal_string
    - match: '"'
      scope: punctuation.definition.string.begin.toml
      push: basic_string
    - match: "'"
      scope: punctuation.definition.string.begin.toml
      push: literal_string
    - match: '\b(true|false)\b'
      scope: constant.language.boolean.toml
    - match: '\b[+-]?(?:0x[0-9a-fA-F_]+|0o[0-7_]+|0b[01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d[\d_]*)?)\b'
      scope: constant.numeric.toml
    - match: '([A-Za-z0-9_-]+)\s*(=)'
      captures:
        1: variable.other.key.toml
        2: keyword.operator.assignment.toml
  basic_string:
    - meta_scope: string.quoted.double.toml
    - match: '\\.'
      scope: constant.character.escape.toml
    - match: '"'
      scope: punctuation.definition.string.end.toml
      pop: true
  literal_string:
    - meta_scope: string.quoted.single.toml
    - match: "'"
      scope: punctuation.definition.string.end.toml
      pop: true
  multiline_basic_string:
    - meta_scope: string.quoted.double.block.toml
    - match: '\\.'
      scope: constant.character.escape.toml
    - match: '"""'
      scope: punctuation.definition.string.end.toml
      pop: true
  multiline_literal_string:
    - meta_scope: string.quoted.single.block.toml
    - match: "'''"
      scope: punctuation.definition.string.end.toml
      pop: true
"#;

static SYNTAX_SET: LazyLock<SyntaxSet> = LazyLock::new(|| {
    let mut builder = SyntaxSet::load_defaults_newlines().into_builder();
    let toml = SyntaxDefinition::load_from_str(TOML_SYNTAX, true, None)
        .expect("embedded TOML syntax is valid");
    builder.add(toml);
    builder.build()
});

/// Forces initialization of the shared syntax set off the UI thread.
pub(crate) fn prime() {
    LazyLock::force(&SYNTAX_SET);
}
static THEME_SET: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
static DARK_HIGHLIGHTER: LazyLock<Highlighter<'static>> =
    LazyLock::new(|| Highlighter::new(theme_for(true)));
static LIGHT_HIGHLIGHTER: LazyLock<Highlighter<'static>> =
    LazyLock::new(|| Highlighter::new(theme_for(false)));

fn theme_for(dark_mode: bool) -> &'static Theme {
    let preferred = if dark_mode { DARK_THEME } else { LIGHT_THEME };
    THEME_SET
        .themes
        .get(preferred)
        .or_else(|| THEME_SET.themes.values().next())
        .expect("syntect bundles default themes")
}

fn highlighter_for(dark_mode: bool) -> &'static Highlighter<'static> {
    if dark_mode {
        &DARK_HIGHLIGHTER
    } else {
        &LIGHT_HIGHLIGHTER
    }
}

fn detect_syntax(path: Option<&Path>, first_line: Option<&str>) -> &'static SyntaxReference {
    if let Some(path) = path
        && let Some(syntax) = detect_syntax_by_path(&SYNTAX_SET, path)
    {
        return syntax;
    }
    if let Some(line) = first_line {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if !trimmed.is_empty()
            && let Some(syntax) = SYNTAX_SET.find_syntax_by_first_line(trimmed)
        {
            return syntax;
        }
    }
    SYNTAX_SET.find_syntax_plain_text()
}

fn detect_syntax_by_path(
    syntaxes: &'static SyntaxSet,
    path: &Path,
) -> Option<&'static SyntaxReference> {
    if let Some(file_name) = path.file_name().and_then(|name| name.to_str())
        && let Some(syntax) = syntaxes.find_syntax_by_extension(file_name)
    {
        return Some(syntax);
    }
    let extension = path.extension().and_then(|ext| ext.to_str())?;
    if let Some(syntax) = syntaxes.find_syntax_by_extension(extension) {
        return Some(syntax);
    }
    let lower = extension.to_ascii_lowercase();
    if lower != extension {
        return syntaxes.find_syntax_by_extension(&lower);
    }
    None
}

#[derive(Clone)]
struct LineCheckpoint {
    parse: ParseState,
    scope: ScopeStack,
}

struct HighlightCtx<'a> {
    syntaxes: &'a SyntaxSet,
    highlighter: &'a Highlighter<'a>,
    default_fg: Option<SyntectColor>,
}

#[derive(Default)]
struct HighlightCacheState {
    dark_mode: bool,
    checkpoints: Vec<LineCheckpoint>,
    window_start: usize,
    window_spans: Vec<Vec<CodeSpan>>,
    end_state: Option<(usize, LineCheckpoint)>,
}

impl HighlightCacheState {
    fn ensure_root_checkpoint(&mut self, syntax: &'static SyntaxReference) {
        if self.checkpoints.is_empty() {
            self.checkpoints.push(LineCheckpoint {
                parse: ParseState::new(syntax),
                scope: ScopeStack::new(),
            });
        }
    }

    fn is_clean_for(&self, dark_mode: bool, visible: &Range<usize>) -> bool {
        !self.checkpoints.is_empty()
            && self.dark_mode == dark_mode
            && visible.start >= self.window_start
            && visible.end <= self.window_start + self.window_spans.len()
    }

    fn store_checkpoint(&mut self, slot: usize, state: &LineCheckpoint) {
        if slot < self.checkpoints.len() {
            self.checkpoints[slot] = state.clone();
        } else {
            debug_assert_eq!(slot, self.checkpoints.len());
            self.checkpoints.push(state.clone());
        }
    }

    fn parse_range(
        &mut self,
        buffer: &CodeBuffer,
        lines: Range<usize>,
        collect_from: usize,
        mut state: LineCheckpoint,
        ctx: &HighlightCtx<'_>,
        out_spans: &mut Vec<Vec<CodeSpan>>,
    ) -> LineCheckpoint {
        let mut line_buf = String::new();
        let mut hl_state: Option<HighlightState> = None;
        for idx in lines {
            let line_text = buffer.line(idx).unwrap_or("");
            if idx >= collect_from {
                let hl = hl_state.get_or_insert_with(|| {
                    HighlightState::new(ctx.highlighter, state.scope.clone())
                });
                out_spans.push(highlight_visible_line(
                    line_text,
                    &mut line_buf,
                    ctx,
                    &mut state.parse,
                    hl,
                ));
            } else {
                advance_scope_only(line_text, &mut line_buf, ctx.syntaxes, &mut state);
            }
            let next_line = idx + 1;
            if next_line.is_multiple_of(CHECKPOINT_STRIDE) {
                if let Some(hl) = &hl_state {
                    state.scope.clone_from(&hl.path);
                }
                self.store_checkpoint(next_line / CHECKPOINT_STRIDE, &state);
            }
        }
        if let Some(hl) = hl_state {
            state.scope = hl.path;
        }
        state
    }

    fn advance_window(
        &mut self,
        buffer: &CodeBuffer,
        visible: Range<usize>,
        ctx: &HighlightCtx<'_>,
    ) {
        let anchor_idx = (visible.start / CHECKPOINT_STRIDE).min(self.checkpoints.len() - 1);
        let anchor_line = anchor_idx * CHECKPOINT_STRIDE;
        let state = self.checkpoints[anchor_idx].clone();
        let mut spans = Vec::with_capacity(visible.end.saturating_sub(visible.start));
        let end = self.parse_range(
            buffer,
            anchor_line..visible.end,
            visible.start,
            state,
            ctx,
            &mut spans,
        );
        self.window_start = visible.start;
        self.window_spans = spans;
        self.end_state = Some((visible.end, end));
    }

    fn scroll_forward_overlap(
        &mut self,
        buffer: &CodeBuffer,
        visible: &Range<usize>,
        ctx: &HighlightCtx<'_>,
    ) -> bool {
        let prev_start = self.window_start;
        let prev_end = prev_start + self.window_spans.len();
        if visible.start < prev_start || visible.start > prev_end || visible.end <= prev_end {
            return false;
        }
        let Some((_, state)) = self.end_state.take_if(|(line, _)| *line == prev_end) else {
            return false;
        };
        let mut spans = std::mem::take(&mut self.window_spans);
        spans.drain(..(visible.start - prev_start));
        spans.reserve(visible.end - prev_end);
        let end = self.parse_range(
            buffer,
            prev_end..visible.end,
            prev_end,
            state,
            ctx,
            &mut spans,
        );
        self.window_start = visible.start;
        self.window_spans = spans;
        self.end_state = Some((visible.end, end));
        true
    }
}

/// Read-only syntax highlighter powered by `syntect` with multi-line checkpointing.
pub struct SyntectHighlighter {
    syntax: &'static SyntaxReference,
    plain_text: bool,
    cache: RefCell<HighlightCacheState>,
}

impl SyntectHighlighter {
    /// Creates a highlighter by matching `path` and falling back to `first_line`.
    pub fn for_document(path: Option<&Path>, first_line: Option<&str>) -> Self {
        let syntax = detect_syntax(path, first_line);
        let plain_text = syntax.name == "Plain Text";
        Self {
            syntax,
            plain_text,
            cache: RefCell::new(HighlightCacheState::default()),
        }
    }

    #[cfg(test)]
    pub(crate) fn syntax_name(&self) -> &str {
        &self.syntax.name
    }
}

impl SyntaxHighlighter for SyntectHighlighter {
    fn prepare(&self, buffer: &CodeBuffer, visible_lines: Range<usize>, dark_mode: bool) {
        if self.plain_text {
            return;
        }
        let line_count = buffer.line_count();
        let end_line = visible_lines.end.min(line_count);
        let start_visible = visible_lines.start.min(end_line);
        let visible = start_visible..end_line;

        let mut cache = self.cache.borrow_mut();
        if cache.is_clean_for(dark_mode, &visible) {
            return;
        }

        let theme = theme_for(dark_mode);
        let ctx = HighlightCtx {
            syntaxes: &SYNTAX_SET,
            highlighter: highlighter_for(dark_mode),
            default_fg: theme.settings.foreground,
        };

        let theme_changed = cache.dark_mode != dark_mode;
        cache.ensure_root_checkpoint(self.syntax);
        cache.dark_mode = dark_mode;
        if theme_changed || !cache.scroll_forward_overlap(buffer, &visible, &ctx) {
            cache.advance_window(buffer, visible, &ctx);
        }
    }

    fn highlight_line(&self, line_idx: usize, line_text: &str, dark_mode: bool) -> Vec<CodeSpan> {
        if self.plain_text {
            return Vec::new();
        }
        {
            let cache = self.cache.borrow();
            if cache.dark_mode == dark_mode
                && line_idx >= cache.window_start
                && let Some(spans) = cache.window_spans.get(line_idx - cache.window_start)
            {
                return spans.clone();
            }
        }
        let theme = theme_for(dark_mode);
        let ctx = HighlightCtx {
            syntaxes: &SYNTAX_SET,
            highlighter: highlighter_for(dark_mode),
            default_fg: theme.settings.foreground,
        };
        let mut parse_state = ParseState::new(self.syntax);
        let mut highlight_state = HighlightState::new(ctx.highlighter, ScopeStack::new());
        let mut line_buf = String::new();
        highlight_visible_line(
            line_text,
            &mut line_buf,
            &ctx,
            &mut parse_state,
            &mut highlight_state,
        )
    }
}

fn parse_line_ops(
    line_text: &str,
    line_buf: &mut String,
    syntaxes: &SyntaxSet,
    parse_state: &mut ParseState,
) -> Option<Vec<(usize, ScopeStackOp)>> {
    // Minified multi-megabyte single lines stall syntect's regex engine on the UI thread.
    if line_text.len() > MAX_HIGHLIGHT_LINE_BYTES {
        return None;
    }
    line_buf.clear();
    line_buf.push_str(line_text);
    line_buf.push('\n');
    parse_state.parse_line(line_buf, syntaxes).ok()
}

fn advance_scope_only(
    line_text: &str,
    line_buf: &mut String,
    syntaxes: &SyntaxSet,
    state: &mut LineCheckpoint,
) {
    let Some(ops) = parse_line_ops(line_text, line_buf, syntaxes, &mut state.parse) else {
        return;
    };
    for (_, op) in &ops {
        if state.scope.apply(op).is_err() {
            break;
        }
    }
}

fn highlight_visible_line(
    line_text: &str,
    line_buf: &mut String,
    ctx: &HighlightCtx<'_>,
    parse_state: &mut ParseState,
    highlight_state: &mut HighlightState,
) -> Vec<CodeSpan> {
    let Some(ops) = parse_line_ops(line_text, line_buf, ctx.syntaxes, parse_state) else {
        return Vec::new();
    };
    let line_len = line_text.len();
    let mut offset = 0;
    let mut spans = Vec::new();
    for (style, slice) in HighlightIterator::new(highlight_state, &ops, line_buf, ctx.highlighter) {
        let start = offset.min(line_len);
        offset += slice.len();
        let end = offset.min(line_len);
        if start < end
            && let Some(span) = span_from_style(start..end, style, ctx.default_fg)
        {
            spans.push(span);
        }
    }
    spans
}

fn span_from_style(
    range: Range<usize>,
    style: SyntectStyle,
    default_fg: Option<SyntectColor>,
) -> Option<CodeSpan> {
    let bold = style.font_style.contains(FontStyle::BOLD);
    let italic = style.font_style.contains(FontStyle::ITALIC);
    let underline = style.font_style.contains(FontStyle::UNDERLINE);
    let custom_color = default_fg != Some(style.foreground);
    if !custom_color && !bold && !italic && !underline {
        return None;
    }
    let mut span = CodeSpan::new(range);
    if custom_color {
        span = span.color(color_from_syntect(style.foreground));
    }
    if bold {
        span = span.bold();
    }
    if italic {
        span = span.italic();
    }
    if underline {
        span = span.underline();
    }
    Some(span)
}

fn color_from_syntect(color: SyntectColor) -> [f32; 4] {
    [
        f32::from(color.r) / 255.0,
        f32::from(color.g) / 255.0,
        f32::from(color.b) / 255.0,
        f32::from(color.a) / 255.0,
    ]
}

#[cfg(test)]
mod tests {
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

        let script = SyntectHighlighter::for_document(
            Some(Path::new("deploy")),
            Some("#!/usr/bin/env bash"),
        );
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
        assert!(!dark_spans.is_empty());
        assert!(!light_spans.is_empty());
        assert_ne!(dark_spans, light_spans);

        let toml = SyntectHighlighter::for_document(Some(Path::new("Cargo.toml")), None);
        let toml_header = toml.highlight_line(0, "[package]", true);
        let toml_kv_dark = toml.highlight_line(1, "name = \"spiral\"", true);
        let toml_kv_light = toml.highlight_line(1, "name = \"spiral\"", false);
        assert!(!toml_header.is_empty());
        assert!(!toml_kv_dark.is_empty());
        assert!(!toml_kv_light.is_empty());
        assert_ne!(toml_kv_dark, toml_kv_light);

        let plain = SyntectHighlighter::for_document(Some(Path::new("notes.unknownext")), None);
        assert_eq!(plain.highlight_line(0, "plain words", true), Vec::new());
    }

    #[test]
    fn multiline_state_and_theme_switch_stay_consistent_across_checkpoints() {
        let mut source = String::from("/* block comment\n");
        for idx in 0..40 {
            source.push_str(&format!("line {idx} still commented\n"));
        }
        source.push_str("*/\npub fn done() -> bool { true }\n");

        let buffer = CodeBuffer::from_str(&source);
        let hl = SyntectHighlighter::for_document(Some(Path::new("sample.rs")), None);

        hl.prepare(&buffer, 20..43, true);
        let dark_comment = hl.highlight_line(25, buffer.line(25).unwrap(), true);
        let dark_fn = hl.highlight_line(42, buffer.line(42).unwrap(), true);
        assert!(!dark_comment.is_empty());
        assert!(!dark_fn.is_empty());

        hl.prepare(&buffer, 20..43, false);
        let light_fn = hl.highlight_line(42, buffer.line(42).unwrap(), false);
        assert!(!light_fn.is_empty());
        assert_ne!(dark_fn, light_fn);
    }

    #[test]
    fn oversized_minified_line_is_skipped_safely() {
        let huge = "a".repeat(MAX_HIGHLIGHT_LINE_BYTES + 128);
        let hl = SyntectHighlighter::for_document(Some(Path::new("bundle.js")), None);
        assert_eq!(hl.highlight_line(0, &huge, true), Vec::new());
    }
}
