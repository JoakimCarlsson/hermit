//! Reading the page without a full snapshot: `grep` over snapshot lines or
//! page text, readable page content (text, markdown, links) and PDF export.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::RegexBuilder;
use serde_json::json;

use crate::error::{Error, Result};
use crate::keys;
use crate::page::Page;
use crate::snapshot::SnapshotOptions;

/// Matches `grep` returns when no limit is given.
pub const GREP_DEFAULT_LIMIT: usize = 100;

/// Longest line `grep` returns, in characters.
pub const GREP_LINE_CHARS: usize = 300;

/// Largest regex program `grep` compiles, in bytes.
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// In-page script producing readable content. It takes the format
/// (`text`, `markdown` or `links`) and an optional CSS selector, and returns a
/// string. Hidden elements, scripts and styles are skipped; links keep their
/// target as a path when it is same-origin.
const READ_JS: &str = r#"((fmt, sel) => {
  const root = sel ? document.querySelector(sel) : document.body;
  if (!root) throw new Error(sel ? 'no element matches ' + sel : 'page has no body');
  const SKIP = new Set(['script', 'style', 'noscript', 'template', 'svg', 'canvas', 'iframe', 'head', 'meta', 'link', 'input', 'select', 'textarea', 'object', 'embed']);
  const BLOCK = new Set(['address', 'article', 'aside', 'div', 'footer', 'header', 'main', 'nav', 'section', 'form', 'fieldset', 'figure', 'figcaption', 'details', 'summary', 'dl', 'dt', 'dd', 'caption']);
  const squash = (s) => s.replace(/\s+/g, ' ').trim();
  const hidden = (el) => {
    if (el.hidden || el.getAttribute('aria-hidden') === 'true') return true;
    const s = getComputedStyle(el);
    return s.display === 'none';
  };
  const target = (a) => {
    const h = a.getAttribute('href');
    if (!h || h === '#' || /^javascript:/i.test(h)) return '';
    let u;
    try { u = new URL(a.href); } catch (e) { return h.slice(0, 120); }
    const t = u.origin === location.origin ? u.pathname + u.search + u.hash : u.href;
    return t.length > 120 ? t.slice(0, 120) + '…' : t;
  };
  const label = (a) => squash(a.innerText || a.textContent || '') || squash(a.getAttribute('aria-label') || a.getAttribute('title') || '') || squash((a.querySelector('img[alt]') || { alt: '' }).alt);
  if (fmt === 'links') {
    const out = [];
    let last = '';
    for (const a of root.querySelectorAll('a[href]')) {
      const t = target(a);
      const l = label(a).slice(0, 100);
      if (!t || !l) continue;
      const line = '- ' + l + ' -> ' + t;
      if (line !== last) out.push(line);
      last = line;
    }
    return out.join('\n');
  }
  if (fmt === 'text') {
    const raw = root.innerText !== undefined ? root.innerText : root.textContent || '';
    return raw.split('\n').map((l) => l.replace(/[ \t]+/g, ' ').trim()).join('\n').replace(/\n{3,}/g, '\n\n').trim();
  }
  const lines = [];
  const lists = [];
  let buf = '';
  let quote = 0;
  let lead = '';
  const prefix = () => '> '.repeat(quote) + '  '.repeat(Math.max(0, lists.length - 1));
  const blank = () => { if (lines.length && lines[lines.length - 1] !== '') lines.push(''); };
  const flush = () => {
    const t = squash(buf);
    buf = '';
    if (t) { lines.push(prefix() + lead + t); lead = ''; }
  };
  const inline = (n) => {
    const saved = buf;
    buf = '';
    kids(n);
    const t = squash(buf);
    buf = saved;
    return t;
  };
  const kids = (n) => { for (const c of n.childNodes) walk(c); };
  const walk = (n) => {
    if (n.nodeType === 3) { buf += n.nodeValue; return; }
    if (n.nodeType !== 1) return;
    const tag = n.localName;
    if (SKIP.has(tag) || hidden(n)) return;
    if (/^h[1-6]$/.test(tag)) {
      flush(); blank();
      const t = inline(n);
      if (t) lines.push('#'.repeat(+tag[1]) + ' ' + t);
      blank();
    } else if (tag === 'p') {
      flush(); blank(); kids(n); flush(); blank();
    } else if (tag === 'br') {
      flush();
    } else if (tag === 'hr') {
      flush(); lines.push('---');
    } else if (tag === 'ul' || tag === 'ol') {
      flush();
      lists.push({ ordered: tag === 'ol', n: 0 });
      kids(n);
      flush();
      lists.pop();
      if (!lists.length) blank();
    } else if (tag === 'li') {
      flush();
      const l = lists[lists.length - 1];
      if (l) { l.n += 1; lead = l.ordered ? l.n + '. ' : '- '; }
      kids(n);
      flush();
      lead = '';
    } else if (tag === 'a') {
      const t = target(n);
      const text = inline(n) || label(n);
      if (text) buf += t ? '[' + text + '](' + t + ')' : text;
    } else if (tag === 'img') {
      const alt = squash(n.getAttribute('alt') || '');
      if (alt) buf += '![' + alt + ']';
    } else if (tag === 'strong' || tag === 'b') {
      const t = inline(n);
      if (t) buf += '**' + t + '**';
    } else if (tag === 'em' || tag === 'i') {
      const t = inline(n);
      if (t) buf += '*' + t + '*';
    } else if (tag === 'code') {
      const t = inline(n);
      if (t) buf += '`' + t + '`';
    } else if (tag === 'pre') {
      flush(); blank();
      lines.push('```');
      lines.push((n.textContent || '').replace(/\n+$/, ''));
      lines.push('```');
      blank();
    } else if (tag === 'blockquote') {
      flush(); quote += 1; kids(n); flush(); quote -= 1;
    } else if (tag === 'table') {
      flush(); blank();
      for (const row of n.querySelectorAll('tr')) {
        const cells = Array.from(row.children).filter((c) => c.localName === 'td' || c.localName === 'th').map((c) => inline(c).replace(/\|/g, '/'));
        if (cells.some((c) => c)) lines.push('| ' + cells.join(' | ') + ' |');
      }
      blank();
    } else if (BLOCK.has(tag)) {
      flush(); kids(n); flush();
    } else {
      kids(n);
    }
  };
  walk(root);
  flush();
  return lines.join('\n').replace(/\n{3,}/g, '\n\n').trim();
})"#;

/// What `grep` searches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GrepOver {
    /// The lines of the full accessibility snapshot, refs included.
    #[default]
    Snapshot,
    /// The lines of the page's visible text.
    Text,
}

impl GrepOver {
    /// Parses `snapshot` or `text`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] for anything else.
    pub fn parse(name: &str) -> Result<GrepOver> {
        match name {
            "snapshot" => Ok(GrepOver::Snapshot),
            "text" => Ok(GrepOver::Text),
            other => Err(Error::InvalidArgument(format!(
                "grep over {other:?}: expected snapshot or text"
            ))),
        }
    }
}

/// Matching lines of a `grep`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrepResult {
    /// Matching lines in page order, at most the limit, each cut to
    /// [`GREP_LINE_CHARS`] characters.
    pub lines: Vec<String>,
    /// How many lines matched in total.
    pub total: usize,
}

impl GrepResult {
    /// Renders the lines, then a note when more lines matched than returned.
    /// No match renders as `no match`.
    pub fn render(&self) -> String {
        if self.total == 0 {
            return "no match".to_string();
        }
        let mut out = self.lines.join("\n");
        if self.total > self.lines.len() {
            out.push_str(&format!(
                "\n… {} more matches; narrow the pattern or raise limit",
                self.total - self.lines.len()
            ));
        }
        out
    }
}

/// The format of [`Page::read_content`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadFormat {
    /// Visible text with collapsed blank lines.
    #[default]
    Text,
    /// Simple markdown: headings, links, lists, paragraphs, code, tables.
    Markdown,
    /// One `- text -> target` line per link.
    Links,
}

impl ReadFormat {
    /// Parses `text`, `markdown` or `links`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] for anything else.
    pub fn parse(name: &str) -> Result<ReadFormat> {
        match name {
            "text" => Ok(ReadFormat::Text),
            "markdown" => Ok(ReadFormat::Markdown),
            "links" => Ok(ReadFormat::Links),
            other => Err(Error::InvalidArgument(format!(
                "read format {other:?}: expected text, markdown or links"
            ))),
        }
    }

    /// The name the in-page script knows the format by.
    fn name(self) -> &'static str {
        match self {
            ReadFormat::Text => "text",
            ReadFormat::Markdown => "markdown",
            ReadFormat::Links => "links",
        }
    }
}

/// Cuts a line to [`GREP_LINE_CHARS`] characters, marking the cut with `…`.
fn cut_line(line: &str) -> String {
    match line.char_indices().nth(GREP_LINE_CHARS) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_string(),
    }
}

/// Filters `lines` by `pattern` (case-insensitive regular expression).
///
/// # Errors
/// Returns [`Error::InvalidArgument`] for an invalid or oversized pattern.
pub fn grep_lines<'a>(
    pattern: &str,
    lines: impl Iterator<Item = &'a str>,
    limit: usize,
) -> Result<GrepResult> {
    let re = RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| Error::InvalidArgument(format!("pattern {pattern:?}: {e}")))?;
    let mut result = GrepResult::default();
    for line in lines.map(str::trim_start).filter(|l| re.is_match(l)) {
        result.total += 1;
        if result.lines.len() < limit {
            result.lines.push(cut_line(line));
        }
    }
    Ok(result)
}

impl Page {
    /// Searches the page with a regular expression (case-insensitive unless
    /// the pattern says `(?-i)`).
    ///
    /// Over [`GrepOver::Snapshot`] the lines are those of the full
    /// accessibility tree with refs, so a hit can be acted on; the page's
    /// remembered snapshot and view are left alone. Over [`GrepOver::Text`]
    /// the lines are the page's visible text. At most `limit` lines
    /// ([`GREP_DEFAULT_LIMIT`] when `None`) come back, each cut to
    /// [`GREP_LINE_CHARS`] characters.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] for an invalid pattern and
    /// propagates CDP errors.
    pub async fn grep(
        &self,
        pattern: &str,
        over: GrepOver,
        limit: Option<usize>,
    ) -> Result<GrepResult> {
        let limit = limit.unwrap_or(GREP_DEFAULT_LIMIT).max(1);
        match over {
            GrepOver::Snapshot => {
                let full = SnapshotOptions {
                    interactive: false,
                    max_depth: None,
                };
                let rendered = self.peek(full).await?;
                grep_lines(
                    pattern,
                    rendered.lines.iter().map(|l| l.text.as_str()),
                    limit,
                )
            }
            GrepOver::Text => {
                let text = self.text().await?;
                grep_lines(pattern, text.lines(), limit)
            }
        }
    }

    /// Reads page content in `format`, of the element matching `selector`
    /// (the whole page when `None`). Longer than `max_chars` characters, it is
    /// cut there and says so.
    ///
    /// # Errors
    /// Returns [`Error::Page`] when the selector matches nothing.
    pub async fn read_content(
        &self,
        format: ReadFormat,
        selector: Option<&str>,
        max_chars: Option<usize>,
    ) -> Result<String> {
        let js = format!(
            "{READ_JS}({}, {})",
            json!(format.name()),
            json!(selector.unwrap_or(""))
        );
        let value = self.eval(&js).await?;
        let text = value.as_str().unwrap_or_default().to_string();
        Ok(match max_chars {
            Some(max) => match text.char_indices().nth(max) {
                Some((i, _)) => format!("{}\n… cut at {max} characters", &text[..i]),
                None => text,
            },
            None => text,
        })
    }

    /// Saves the page as a PDF and returns the file's path. Without `path`
    /// the file is `page-<millis>.pdf` in the download directory.
    ///
    /// # Errors
    /// Fails when the browser cannot print (headed Chrome refuses) or the
    /// file cannot be written.
    pub async fn pdf(&self, path: Option<&Path>) -> Result<PathBuf> {
        let r = self
            .call(
                "Page.printToPDF",
                json!({"printBackground": true, "preferCSSPageSize": true}),
            )
            .await?;
        let bytes = keys::base64_decode(r["data"].as_str().unwrap_or_default())?;
        let target = match path {
            Some(p) => p.to_path_buf(),
            None => {
                let millis = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis());
                self.inner
                    .downloads
                    .dir()
                    .join(format!("page-{millis}.pdf"))
            }
        };
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, bytes)?;
        Ok(crate::downloads::canonical(&target).unwrap_or(target))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Matching is case-insensitive, lines lose their indent and the
    /// limit cuts the list while the total keeps counting.
    #[test]
    fn grep_filters_and_limits() {
        let lines = [
            "  - button \"Save\" [ref=e1]",
            "- text \"save me\"",
            "- link",
        ];
        let r = grep_lines("SAVE", lines.iter().copied(), 1).unwrap();
        assert_eq!(r.total, 2);
        assert_eq!(r.lines, vec!["- button \"Save\" [ref=e1]".to_string()]);
        assert!(
            r.render()
                .ends_with("… 1 more matches; narrow the pattern or raise limit")
        );
        assert_eq!(
            grep_lines("zzz", lines.iter().copied(), 5)
                .unwrap()
                .render(),
            "no match"
        );
    }

    /// Alternation and anchors work, case sensitivity can be switched back on.
    #[test]
    fn grep_is_a_regex() {
        let lines = ["alpha 1", "beta 22", "Gamma"];
        let r = grep_lines("^(alpha|beta) \\d+$", lines.iter().copied(), 9).unwrap();
        assert_eq!(r.total, 2);
        let r = grep_lines("(?-i)gamma", lines.iter().copied(), 9).unwrap();
        assert_eq!(r.total, 0);
        assert!(grep_lines("(", lines.iter().copied(), 9).is_err());
    }

    /// Long lines are cut at 300 characters, on a character boundary.
    #[test]
    fn grep_cuts_long_lines() {
        let long = "é".repeat(400);
        let r = grep_lines("é", std::iter::once(long.as_str()), 9).unwrap();
        assert_eq!(r.lines[0].chars().count(), GREP_LINE_CHARS + 1);
        assert!(r.lines[0].ends_with('…'));
    }

    /// Option names parse and unknown ones are rejected.
    #[test]
    fn names_parse() {
        assert_eq!(GrepOver::parse("text").unwrap(), GrepOver::Text);
        assert_eq!(ReadFormat::parse("links").unwrap(), ReadFormat::Links);
        assert!(GrepOver::parse("dom").is_err());
        assert!(ReadFormat::parse("html").is_err());
    }
}
