#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffLine {
    pub text: String,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayLine {
    pub text: String,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub logical_index: usize,
    pub continuation: bool,
}

pub fn parse_unified_diff(value: &str) -> Vec<DiffLine> {
    let mut old_line = None;
    let mut new_line = None;
    value
        .lines()
        .map(|text| {
            let mut displayed_old = None;
            let mut displayed_new = None;

            if let Some((old_start, new_start)) = parse_hunk_header(text) {
                old_line = Some(old_start);
                new_line = Some(new_start);
            } else if resets_hunk(text) {
                old_line = None;
                new_line = None;
            } else if let (Some(old), Some(new)) = (old_line, new_line) {
                if text.starts_with(' ') {
                    displayed_old = Some(old);
                    displayed_new = Some(new);
                    old_line = Some(old + 1);
                    new_line = Some(new + 1);
                } else if text.starts_with('-') {
                    displayed_old = Some(old);
                    old_line = Some(old + 1);
                } else if text.starts_with('+') {
                    displayed_new = Some(new);
                    new_line = Some(new + 1);
                }
            }

            DiffLine {
                text: text.to_owned(),
                old_line: displayed_old,
                new_line: displayed_new,
            }
        })
        .collect()
}

pub fn find_source_line(lines: &[DiffLine], target: usize, start: usize) -> Option<usize> {
    find_rotated(lines, start, |line| line.new_line == Some(target))
        .or_else(|| find_rotated(lines, start, |line| line.old_line == Some(target)))
}

pub fn layout_diff(lines: &[DiffLine], width: usize, wrap: bool) -> Vec<DisplayLine> {
    lines
        .iter()
        .enumerate()
        .flat_map(|(logical_index, line)| {
            let chunks = if wrap {
                wrap_text(&line.text, width.max(1))
            } else {
                vec![line.text.clone()]
            };
            chunks
                .into_iter()
                .enumerate()
                .map(move |(chunk_index, text)| DisplayLine {
                    text,
                    old_line: line.old_line,
                    new_line: line.new_line,
                    logical_index,
                    continuation: chunk_index > 0,
                })
        })
        .collect()
}

pub fn logical_index_at_visual(lines: &[DisplayLine], visual: usize) -> usize {
    lines
        .get(visual.min(lines.len().saturating_sub(1)))
        .map(|line| line.logical_index)
        .unwrap_or(0)
}

pub fn visual_index_for_logical(lines: &[DisplayLine], logical: usize) -> usize {
    lines
        .iter()
        .position(|line| line.logical_index == logical)
        .unwrap_or(0)
}

fn wrap_text(value: &str, width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthChar;

    if value.is_empty() {
        return vec![String::new()];
    }
    let mut chunks = Vec::new();
    let mut chunk = String::new();
    let mut chunk_width = 0;
    for character in value.chars() {
        let character_width = character.width().unwrap_or(0);
        if !chunk.is_empty() && chunk_width + character_width > width {
            chunks.push(std::mem::take(&mut chunk));
            chunk_width = 0;
        }
        chunk.push(character);
        chunk_width += character_width;
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    chunks
}

fn find_rotated(
    lines: &[DiffLine],
    start: usize,
    predicate: impl Fn(&DiffLine) -> bool,
) -> Option<usize> {
    let start = start.min(lines.len());
    (start..lines.len())
        .chain(0..start)
        .find(|index| predicate(&lines[*index]))
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let ranges = line.strip_prefix("@@ ")?.split(" @@").next()?;
    let mut ranges = ranges.split_whitespace();
    let old = parse_range_start(ranges.next()?, '-')?;
    let new = parse_range_start(ranges.next()?, '+')?;
    Some((old, new))
}

fn parse_range_start(value: &str, prefix: char) -> Option<usize> {
    value.strip_prefix(prefix)?.split(',').next()?.parse().ok()
}

fn resets_hunk(line: &str) -> bool {
    line.is_empty()
        || line.starts_with("── ")
        || line.starts_with("diff ")
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
        || line.starts_with("@@@ ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigns_old_and_new_source_lines() {
        let lines = parse_unified_diff(
            "diff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -10,2 +20,3 @@\n context\n-old\n+new\n+extra\n\\ No newline at end of file",
        );
        assert_eq!((lines[4].old_line, lines[4].new_line), (Some(10), Some(20)));
        assert_eq!((lines[5].old_line, lines[5].new_line), (Some(11), None));
        assert_eq!((lines[6].old_line, lines[6].new_line), (None, Some(21)));
        assert_eq!((lines[7].old_line, lines[7].new_line), (None, Some(22)));
        assert_eq!((lines[8].old_line, lines[8].new_line), (None, None));
    }

    #[test]
    fn source_lookup_prefers_new_lines_and_wraps() {
        let lines = parse_unified_diff(
            "@@ -1 +1 @@\n-old\n+new\n── UNSTAGED ──\n@@ -1 +1 @@\n-old again\n+new again",
        );
        assert_eq!(find_source_line(&lines, 1, 3), Some(6));
        assert_eq!(find_source_line(&lines, 1, 7), Some(2));
        assert_eq!(find_source_line(&lines, 99, 0), None);
    }

    #[test]
    fn wraps_content_and_only_numbers_the_first_visual_row() {
        let lines = vec![DiffLine {
            text: "+abcdefgh".into(),
            old_line: None,
            new_line: Some(7),
        }];
        let displayed = layout_diff(&lines, 4, true);
        assert_eq!(
            displayed
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["+abc", "defg", "h"]
        );
        assert_eq!(displayed[0].new_line, Some(7));
        assert_eq!(displayed[1].new_line, Some(7));
        assert!(displayed[1].continuation);
        assert_eq!(logical_index_at_visual(&displayed, 2), 0);
        assert_eq!(visual_index_for_logical(&displayed, 0), 0);
    }
}
