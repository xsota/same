//! Splits a chat message body into Markdown runs and routed inline blocks.
//!
//! Every top-level fence is tracked, routed or not, so that a routed fence quoted
//! inside another code block stays part of that code block.

use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Segment {
    /// Byte range of ordinary Markdown in the source.
    Markdown(Range<usize>),
    Block(Block),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Block {
    /// Ordinal among *all* fences of the message, so that persisted block state
    /// does not move when an extension is enabled or disabled.
    pub index: u32,
    pub fence: String,
    pub body: String,
    /// `false` only while the message is still streaming.
    pub closed: bool,
}

struct Fence<'a> {
    marker: u8,
    len: usize,
    indent: usize,
    info: &'a str,
}

fn trim_eol(line: &str) -> &str {
    line.trim_end_matches('\n').trim_end_matches('\r')
}

fn parse_fence(line: &str) -> Option<Fence<'_>> {
    let line = trim_eol(line);
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let marker = *rest.as_bytes().first()?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let len = rest.bytes().take_while(|b| *b == marker).count();
    let info = rest[len..].trim();
    if len < 3 || (marker == b'`' && info.contains('`')) {
        return None;
    }
    Some(Fence {
        marker,
        len,
        indent,
        info,
    })
}

fn closes(line: &str, open: &Fence<'_>) -> bool {
    parse_fence(line)
        .is_some_and(|f| f.marker == open.marker && f.len >= open.len && f.info.is_empty())
}

/// A trailing line that may still grow into the closing fence.
fn is_partial_closer(line: &str, open: &Fence<'_>) -> bool {
    let line = line.trim_start_matches(' ');
    !line.is_empty() && !line.ends_with('\n') && line.bytes().all(|b| b == open.marker)
}

/// Splits `source`. A routed fence that is still open becomes a block only while
/// `streaming`; in a finished message it stays an ordinary code block.
pub(super) fn split(source: &str, routed: impl Fn(&str) -> bool, streaming: bool) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut lines = source.split_inclusive('\n');
    let mut offset = 0;
    let mut markdown_start = 0;
    let mut index = 0u32;

    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        let Some(open) = parse_fence(line) else {
            continue;
        };
        let block_index = index;
        index = index.saturating_add(1);
        let name = open.info.split_whitespace().next().unwrap_or_default();
        let take = routed(name);
        let mut body = String::new();
        let mut closed = false;
        for line in lines.by_ref() {
            offset += line.len();
            if closes(line, &open) {
                closed = true;
                break;
            }
            if take && !(streaming && is_partial_closer(line, &open)) {
                let strip = line.len() - line.trim_start_matches(' ').len();
                body.push_str(&line[strip.min(open.indent)..]);
            }
        }
        if !take || !(closed || streaming) {
            continue;
        }
        push_markdown(&mut segments, source, markdown_start..start);
        segments.push(Segment::Block(Block {
            index: block_index,
            fence: name.to_string(),
            body,
            closed,
        }));
        markdown_start = offset;
    }
    push_markdown(&mut segments, source, markdown_start..source.len());
    segments
}

fn push_markdown(segments: &mut Vec<Segment>, source: &str, range: Range<usize>) {
    if !source[range.clone()].trim().is_empty() {
        segments.push(Segment::Markdown(range));
    }
}

/// `source` wrapped in a code fence that nothing inside it can close.
pub(super) fn fenced_source(source: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for b in source.bytes() {
        run = if b == b'~' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "~".repeat((longest + 1).max(3));
    let newline = if source.ends_with('\n') { "" } else { "\n" };
    format!("{fence}\n{source}{newline}{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocks(segments: &[Segment]) -> Vec<(u32, &str, bool)> {
        segments
            .iter()
            .filter_map(|s| match s {
                Segment::Block(b) => Some((b.index, b.body.as_str(), b.closed)),
                Segment::Markdown(_) => None,
            })
            .collect()
    }

    fn ui(fence: &str) -> bool {
        fence == "same-ui"
    }

    #[test]
    fn splits_multiple_blocks_in_any_order() {
        let src =
            "```same-ui\na\n```\ntext\n```rust\nfn x() {}\n```\n~~~same-ui extra\nb\n~~~\nend";
        let out = split(src, ui, false);
        assert_eq!(blocks(&out), vec![(0, "a\n", true), (2, "b\n", true)]);
        assert_eq!(out.len(), 4);
        let Segment::Markdown(middle) = &out[1] else {
            panic!("expected markdown");
        };
        assert_eq!(&src[middle.clone()], "text\n```rust\nfn x() {}\n```\n");
    }

    #[test]
    fn quoted_or_unknown_fences_stay_markdown() {
        for src in [
            "````md\n```same-ui\nx\n```\n````\n",
            "    ```same-ui\n    x\n    ```\n",
            "```SAME-UI\nx\n```\n",
            "``` `same-ui`\n",
        ] {
            assert!(blocks(&split(src, ui, false)).is_empty(), "{src:?}");
        }
    }

    #[test]
    fn open_fence_is_a_block_only_while_streaming() {
        let src = "intro\n```same-ui\n{\"root\":\n``";
        assert_eq!(
            blocks(&split(src, ui, true)),
            vec![(0, "{\"root\":\n", false)]
        );
        assert_eq!(split(src, ui, false), vec![Segment::Markdown(0..src.len())]);
    }

    #[test]
    fn strips_opener_indent_and_accepts_crlf() {
        let out = split("  ```same-ui\r\n  a\r\n  ```\r\n", ui, false);
        assert_eq!(blocks(&out), vec![(0, "a\r\n", true)]);
    }

    #[test]
    fn fenced_source_cannot_be_closed_by_its_content() {
        let fenced = fenced_source("~~~~\n```");
        assert!(fenced.starts_with("~~~~~\n"));
        assert!(fenced.ends_with("\n~~~~~"));
    }
}
