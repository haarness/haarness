//! Parser for the V4A patch envelope GPT-family models emit:
//!
//! ```text
//! *** Begin Patch
//! *** Add File: docs/new.md
//! +content line
//! *** Update File: src/lib.rs
//! *** Move to: src/renamed.rs
//! @@ fn nearby_context()
//!  context
//! -removed
//! +added
//! *** Delete File: obsolete.txt
//! *** End Patch
//! ```
//!
//! A `*** End of File` line after a hunk (the Codex spelling) anchors it to
//! the end of the file. Parsing is pure; applying the operations is an
//! adapter concern.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOp {
    Add {
        path: String,
        content: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<Hunk>,
    },
    Delete {
        path: String,
    },
}

impl FileOp {
    #[must_use]
    pub fn path(&self) -> &str {
        match self {
            Self::Add { path, .. } | Self::Update { path, .. } | Self::Delete { path } => path,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// Optional `@@ <text>` locator narrowing where the hunk applies.
    pub context_header: Option<String>,
    pub lines: Vec<HunkLine>,
    /// `*** End of File` closed the hunk: its old lines end the file, and
    /// lines it only adds go at the end.
    pub end_of_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HunkLine {
    Context(String),
    Remove(String),
    Add(String),
}

const END_OF_FILE: &str = "*** End of File";

/// What a hunk whose lines are not in the file says to do.
const RETRY: &str = "the file's lines differ from the hunk's ' ' and '-' lines. Read the file again and copy those lines exactly as they are now, indentation included";
/// [`RETRY`] in two parts, with a hint between them.
const RETRY_DIFFER: &str = "the file's lines differ from the hunk's ' ' and '-' lines";
const RETRY_READ: &str =
    "Read the file again and copy those lines exactly as they are now, indentation included";

pub fn parse_patch(input: &str) -> Result<Vec<FileOp>, String> {
    let mut lines = input.trim_start().lines().peekable();
    // The header carries no information, so a stuttered marker such as
    // `*** Begin Patch Patch` (seen from real models) is not worth a retry.
    match lines.next().map(str::trim) {
        Some(header) if header.starts_with("*** Begin Patch") => {}
        Some(other) if !other.is_empty() => {
            return Err(format!(
                "patch must start with `*** Begin Patch`; the first line was `{}`",
                other.chars().take(80).collect::<String>()
            ));
        }
        _ => return Err("patch is empty; start it with `*** Begin Patch`".into()),
    }
    let mut operations = Vec::new();
    let mut ended = false;
    while let Some(line) = lines.next() {
        let trimmed = line.trim_end();
        if trimmed.trim() == "*** End Patch" {
            ended = true;
            break;
        }
        if let Some(path) = trimmed.strip_prefix("*** Add File: ") {
            let mut content = String::new();
            while let Some(next) = lines.peek() {
                if next.starts_with("***") {
                    break;
                }
                let row = lines.next().unwrap_or_default();
                let Some(added) = row.strip_prefix('+') else {
                    return Err(format!("added files only take + lines, got {row:?}"));
                };
                content.push_str(added);
                content.push('\n');
            }
            operations.push(FileOp::Add {
                path: path.trim().to_owned(),
                content,
            });
        } else if let Some(path) = trimmed.strip_prefix("*** Update File: ") {
            let mut move_to = None;
            if let Some(next) = lines.peek() {
                if let Some(target) = next.trim_end().strip_prefix("*** Move to: ") {
                    move_to = Some(target.trim().to_owned());
                    lines.next();
                }
            }
            let mut hunks: Vec<Hunk> = Vec::new();
            while let Some(next) = lines.peek() {
                let peeked = next.trim_end();
                if peeked == END_OF_FILE {
                    lines.next();
                    match hunks.last_mut() {
                        Some(hunk) if !hunk.end_of_file => hunk.end_of_file = true,
                        _ => hunks.push(Hunk {
                            context_header: None,
                            lines: Vec::new(),
                            end_of_file: true,
                        }),
                    }
                    continue;
                }
                if peeked.starts_with("*** ") || peeked.trim() == "*** End Patch" {
                    break;
                }
                let row = lines.next().unwrap_or_default();
                let row = row.strip_suffix('\r').unwrap_or(row);
                if let Some(header) = row.strip_prefix("@@") {
                    hunks.push(Hunk {
                        context_header: {
                            let header = header.trim();
                            (!header.is_empty()).then(|| header.to_owned())
                        },
                        lines: Vec::new(),
                        end_of_file: false,
                    });
                    continue;
                }
                // A line after `*** End of File` starts a hunk of its own.
                let hunk = match hunks.last_mut() {
                    Some(hunk) if !hunk.end_of_file => hunk,
                    _ => {
                        hunks.push(Hunk {
                            context_header: None,
                            lines: Vec::new(),
                            end_of_file: false,
                        });
                        hunks.last_mut().unwrap()
                    }
                };
                if let Some(added) = row.strip_prefix('+') {
                    hunk.lines.push(HunkLine::Add(added.to_owned()));
                } else if let Some(removed) = row.strip_prefix('-') {
                    hunk.lines.push(HunkLine::Remove(removed.to_owned()));
                } else if let Some(context) = row.strip_prefix(' ') {
                    hunk.lines.push(HunkLine::Context(context.to_owned()));
                } else if row.is_empty() {
                    hunk.lines.push(HunkLine::Context(String::new()));
                } else {
                    return Err(format!(
                        "hunk lines must start with ' ', '+' or '-': {row:?}"
                    ));
                }
            }
            if hunks.iter().all(|hunk| hunk.lines.is_empty()) {
                return Err(format!("update for {path} contains no hunk lines"));
            }
            operations.push(FileOp::Update {
                path: path.trim().to_owned(),
                move_to,
                hunks,
            });
        } else if let Some(path) = trimmed.strip_prefix("*** Delete File: ") {
            operations.push(FileOp::Delete {
                path: path.trim().to_owned(),
            });
        } else if trimmed.trim().is_empty() || trimmed == END_OF_FILE {
            // Blank lines between operations are tolerated, and so is an
            // end-of-file marker after an added file's lines.
        } else {
            return Err(format!("unrecognized patch directive: {trimmed:?}"));
        }
    }
    if !ended {
        return Err("patch must end with *** End Patch".into());
    }
    if operations.is_empty() {
        return Err("patch contains no file operations".into());
    }
    Ok(operations)
}

/// One line of a file: its text and the line break that ends it (`""` for
/// a last line without one).
struct Line {
    text: String,
    ending: &'static str,
}

/// Whether `line` is the line an `@@` locator names: equal to it once
/// trimmed, or once typographic punctuation reads as ASCII.
fn names(line: &str, header: &str) -> bool {
    line.trim() == header || plain_punctuation(line) == plain_punctuation(header)
}

/// The first line from `from` that an `@@` locator names: one that is the
/// locator once trimmed (or with its punctuation as ASCII), else one that
/// contains it.
fn locate(lines: &[Line], from: usize, header: &str) -> Option<usize> {
    let lines = lines.get(from..)?;
    lines
        .iter()
        .position(|line| names(&line.text, header))
        .or_else(|| lines.iter().position(|line| line.text.contains(header)))
        .or_else(|| {
            let header = plain_punctuation(header);
            lines
                .iter()
                .position(|line| plain_punctuation(&line.text).contains(&header))
        })
        .map(|offset| from + offset)
}

/// The ASCII character typographic punctuation and unusual spaces stand
/// for: curly quotes, dashes and the minus sign, no-break and other wide
/// spaces. Models write the ASCII spelling of what a file has typographic.
#[must_use]
pub fn ascii_punctuation(character: char) -> char {
    match character {
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
        | '\u{2212}' => '-',
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
        '\u{00A0}' | '\u{2002}' | '\u{2003}' | '\u{2004}' | '\u{2005}' | '\u{2006}'
        | '\u{2007}' | '\u{2008}' | '\u{2009}' | '\u{200A}' | '\u{202F}' | '\u{205F}'
        | '\u{3000}' => ' ',
        other => other,
    }
}

/// `text` trimmed, with [`ascii_punctuation`] in place of each character.
fn plain_punctuation(text: &str) -> String {
    text.trim().chars().map(ascii_punctuation).collect()
}

/// How closely a hunk's ' ' and '-' lines must equal the file's: as
/// written, then without the spaces that end lines, then without spaces at
/// either end, then with typographic punctuation read as ASCII. A hunk is
/// placed by the closest of these that finds it anywhere, as the patches
/// GPT models write expect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Closeness {
    Exact,
    TrailingSpace,
    Spaces,
    Punctuation,
}

impl Closeness {
    const ALL: [Self; 4] = [
        Self::Exact,
        Self::TrailingSpace,
        Self::Spaces,
        Self::Punctuation,
    ];

    fn same(self, file: &str, hunk: &str) -> bool {
        match self {
            Self::Exact => file == hunk,
            Self::TrailingSpace => file.trim_end() == hunk.trim_end(),
            Self::Spaces => file.trim() == hunk.trim(),
            Self::Punctuation => plain_punctuation(file) == plain_punctuation(hunk),
        }
    }
}

/// Where the lines `old` meet `lines` from `first` to `last`, at the
/// closest [`Closeness`] that finds them anywhere there.
fn find_old(
    lines: &[Line],
    old: &[&str],
    first: usize,
    last: usize,
) -> Option<(Closeness, Vec<usize>)> {
    if old.len() > lines.len() || first > last {
        return None;
    }
    Closeness::ALL.into_iter().find_map(|closeness| {
        let starts = (first..=last)
            .filter(|&start| {
                old.iter().enumerate().all(|(offset, expected)| {
                    lines
                        .get(start + offset)
                        .is_some_and(|actual| closeness.same(&actual.text, expected))
                })
            })
            .collect::<Vec<usize>>();
        (!starts.is_empty()).then_some((closeness, starts))
    })
}

/// The leading spaces and tabs of `text`.
fn indentation(text: &str) -> &str {
    &text[..text.len() - text.trim_start_matches([' ', '\t']).len()]
}

/// How a hunk written with other indentation than the file's is shifted
/// onto it: `(hunk's, file's)` when every non-blank line pair differs by
/// the same leading part (the hunk's lines all lack, or all have, the same
/// spaces the file's have), `None` when they agree or differ unevenly.
fn indentation_shift<'a>(
    pairs: impl Iterator<Item = (&'a str, &'a str)>,
) -> Option<(String, String)> {
    let mut shift: Option<(&str, &str)> = None;
    for (file, hunk) in pairs {
        if file.trim().is_empty() || hunk.trim().is_empty() {
            continue;
        }
        let (file, hunk) = (indentation(file), indentation(hunk));
        let shared = file
            .chars()
            .rev()
            .zip(hunk.chars().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let pair = (&hunk[..hunk.len() - shared], &file[..file.len() - shared]);
        match shift {
            None => shift = Some(pair),
            Some(seen) if seen == pair => {}
            Some(_) => return None,
        }
    }
    shift
        .filter(|(hunk, file)| hunk != file)
        .map(|(hunk, file)| (hunk.to_owned(), file.to_owned()))
}

/// Where a hunk goes in a file, or why it goes nowhere.
enum Placement {
    At {
        start: usize,
        closeness: Closeness,
    },
    Missing,
    /// Its lines are at each of these lines, and nothing before it says
    /// which one it means.
    Ambiguous(Vec<usize>),
}

/// The lines a hunk's ' ' and '-' lines say the file has.
fn old_lines(body: &[HunkLine]) -> Vec<&str> {
    body.iter()
        .filter_map(|line| match line {
            HunkLine::Context(text) | HunkLine::Remove(text) => Some(text.as_str()),
            HunkLine::Add(_) => None,
        })
        .collect()
}

/// Where the hunk lines `body` go, looked for from `cursor`: from the line
/// its `header` locator names, then from the first line that contains the
/// locator, else from the cursor. An end-of-file hunk is tried only where
/// its lines end the file.
///
/// Its lines may be at several places. As GPT models are trained to write
/// patches, the first place from where the search starts is the one meant
/// when something says where the hunk is: its locator, or an earlier hunk
/// or locator of the same file (`anchored`), after which the hunks follow
/// the order of the file. A hunk with neither (the first of its file, with
/// a bare `@@` or a locator the file does not have) names no place, and
/// several are refused rather than guessed.
fn place(
    lines: &[Line],
    body: &[HunkLine],
    header: Option<&str>,
    cursor: usize,
    anchored: bool,
    end_of_file: bool,
) -> Placement {
    let old = old_lines(body);
    let mut froms = Vec::new();
    if let Some(header) = header {
        froms.extend(locate(lines, cursor, header));
        let within = (cursor..lines.len()).find(|&index| lines[index].text.contains(header));
        froms.extend(within.filter(|index| !froms.contains(index)));
    }
    let located = !froms.is_empty();
    if froms.is_empty() {
        froms.push(cursor);
    }
    let last = lines.len().saturating_sub(old.len());
    for from in froms {
        let first = if end_of_file { last.max(from) } else { from };
        let Some((closeness, starts)) = find_old(lines, &old, first, last) else {
            continue;
        };
        return match starts.as_slice() {
            [start] => Placement::At {
                start: *start,
                closeness,
            },
            [start, ..] if located || anchored => Placement::At {
                start: *start,
                closeness,
            },
            _ => Placement::Ambiguous(starts),
        };
    }
    Placement::Missing
}

/// The 1-based line numbers of `starts`, for words.
fn line_numbers(starts: &[usize]) -> String {
    let shown = starts
        .iter()
        .take(5)
        .map(|start| (start + 1).to_string())
        .collect::<Vec<_>>();
    let more = if starts.len() > shown.len() {
        ", …"
    } else {
        ""
    };
    format!("{}{more}", shown.join(", "))
}

/// Where a hunk's ' ' and '-' lines come nearest to the file when they are
/// not in it: the place where most of its first lines are (spaces at either
/// end aside), the line of the hunk that differs there and the file's line.
fn nearest(lines: &[Line], old: &[&str], from: usize) -> Option<(usize, usize, Option<String>)> {
    let (start, matched) = (from..lines.len())
        .map(|start| {
            let matched = old
                .iter()
                .enumerate()
                .take_while(|(offset, expected)| {
                    lines
                        .get(start + offset)
                        .is_some_and(|line| Closeness::Spaces.same(&line.text, expected))
                })
                .count();
            (start, matched)
        })
        .filter(|(_, matched)| *matched > 0)
        .max_by_key(|(start, matched)| (*matched, std::cmp::Reverse(*start)))?;
    let differing = lines.get(start + matched).map(|line| line.text.clone());
    Some((start, matched, differing))
}

/// Apply parsed hunks to file content. Pure so it is testable without a
/// filesystem: returns the new content.
///
/// Every line keeps its own line break, so a CRLF file stays CRLF; the
/// lines a hunk adds take the break most of the file's lines end with. A
/// byte order mark is not part of the first line: a hunk finds that line
/// without it (one a hunk line starts with, copied from a read, is dropped)
/// and the file keeps it.
pub fn apply_hunks(content: &str, hunks: &[Hunk]) -> Result<String, String> {
    const BOM: char = '\u{feff}';
    let (bom, content) = match content.strip_prefix(BOM) {
        Some(rest) => (true, rest),
        None => (false, content),
    };
    let unmarked = |text: &String| text.strip_prefix(BOM).unwrap_or(text).to_owned();
    let hunks: Vec<Hunk> = hunks
        .iter()
        .map(|hunk| Hunk {
            context_header: hunk.context_header.as_ref().map(unmarked),
            lines: hunk
                .lines
                .iter()
                .map(|line| match line {
                    HunkLine::Context(text) => HunkLine::Context(unmarked(text)),
                    HunkLine::Remove(text) => HunkLine::Remove(unmarked(text)),
                    HunkLine::Add(text) => HunkLine::Add(unmarked(text)),
                })
                .collect(),
            end_of_file: hunk.end_of_file,
        })
        .collect();
    let mut lines: Vec<Line> = content
        .split_inclusive('\n')
        .map(|line| {
            let (text, ending) = if let Some(text) = line.strip_suffix("\r\n") {
                (text, "\r\n")
            } else if let Some(text) = line.strip_suffix('\n') {
                (text, "\n")
            } else {
                (line, "")
            };
            Line {
                text: text.to_owned(),
                ending,
            }
        })
        .collect();
    let ends_with_newline = content.is_empty() || content.ends_with('\n');
    let crlf = lines.iter().filter(|line| line.ending == "\r\n").count();
    let lf = lines.iter().filter(|line| line.ending == "\n").count();
    let newline = if crlf > lf { "\r\n" } else { "\n" };
    // A last line without a break gets one while lines may follow it; the
    // result ends without one again below.
    if let Some(last) = lines.last_mut()
        && last.ending.is_empty()
    {
        last.ending = newline;
    }
    // Lines a hunk only adds go at the end, after every other hunk.
    let mut appended = Vec::new();
    // Hunks apply in the order of the file: each is looked for from where
    // the one before it ended, or from the line after the locator before it.
    // Once one of them has said where it is, the cursor says where the next
    // goes.
    let mut cursor = 0usize;
    let mut anchored = false;
    for hunk in &hunks {
        let header = hunk.context_header.as_deref().map(str::trim);
        if hunk
            .lines
            .iter()
            .all(|line| matches!(line, HunkLine::Add(_)))
        {
            // As in Codex, whatever its locator says. A locator still moves
            // where the next hunk looks, so `@@ class` then `@@ fn` narrows
            // the hunk after them.
            if let Some(found) = header.and_then(|header| locate(&lines, cursor, header)) {
                cursor = found + 1;
                anchored = true;
            }
            appended.extend(hunk.lines.iter().filter_map(|line| match line {
                HunkLine::Add(text) => Some(Line {
                    text: text.clone(),
                    ending: newline,
                }),
                HunkLine::Context(_) | HunkLine::Remove(_) => None,
            }));
            continue;
        }
        let mut body = hunk.lines.as_slice();
        let mut placement = place(&lines, body, header, cursor, anchored, hunk.end_of_file);
        // A blank line that ends the hunk (the end of the file as a diff
        // shows it, or a gap before the next operation) is no line the file
        // has there: the hunk is looked for again without it.
        let blank_end = body
            .iter()
            .rev()
            .take_while(|line| matches!(line, HunkLine::Context(text) if text.trim().is_empty()))
            .count();
        if matches!(placement, Placement::Missing)
            && blank_end > 0
            && body[..body.len() - blank_end]
                .iter()
                .any(|line| !matches!(line, HunkLine::Add(_)))
        {
            let shorter = &body[..body.len() - blank_end];
            let retried = place(&lines, shorter, header, cursor, anchored, hunk.end_of_file);
            if matches!(retried, Placement::At { .. }) {
                body = shorter;
                placement = retried;
            }
        }
        let old = old_lines(body);
        let first_old = old.first().copied().unwrap_or_default();
        let (start, closeness) = match placement {
            Placement::At { start, closeness } => (start, closeness),
            Placement::Missing if hunk.end_of_file => {
                return Err(format!(
                    "hunk context not found at the end of the file: {first_old:?}; {RETRY}"
                ));
            }
            Placement::Missing => {
                let hint = match nearest(&lines, &old, 0) {
                    Some((start, matched, _)) if matched == old.len() => format!(
                        " (they are at line {}, above the hunk before it: hunks follow the order of the file)",
                        start + 1
                    ),
                    Some((start, matched, file_line)) => format!(
                        " (its first {} at line {}, but where the hunk has {:?} the file {})",
                        if matched == 1 {
                            "line is".to_owned()
                        } else {
                            format!("{matched} lines are")
                        },
                        start + 1,
                        old[matched],
                        file_line.map_or_else(|| "ends".to_owned(), |line| format!("has {line:?}"))
                    ),
                    None => String::new(),
                };
                return Err(format!(
                    "hunk context not found: {first_old:?}; {RETRY_DIFFER}{hint}. {RETRY_READ}"
                ));
            }
            Placement::Ambiguous(starts) => {
                return Err(format!(
                    "hunk context is ambiguous ({} matches, at lines {}): {first_old:?}; nothing before this hunk says which one it means. Start it with an @@ line naming the function or class it is in, or give more unchanged lines around the change",
                    starts.len(),
                    line_numbers(&starts)
                ));
            }
        };
        // Lines written with other indentation than the file's: what the
        // hunk adds is shifted onto the file's indentation too, when every
        // line it matched differs the same way.
        let shift = matches!(closeness, Closeness::Spaces | Closeness::Punctuation)
            .then(|| {
                indentation_shift(
                    lines[start..start + old.len()]
                        .iter()
                        .map(|line| line.text.as_str())
                        .zip(old.iter().copied()),
                )
            })
            .flatten();
        let added = |text: &String| match &shift {
            Some((hunk_indent, file_indent))
                if !text.trim().is_empty() && text.starts_with(hunk_indent.as_str()) =>
            {
                format!("{file_indent}{}", &text[hunk_indent.len()..])
            }
            _ => text.clone(),
        };
        // Context lines are the file's own, as it has them; they keep their
        // line breaks.
        let mut matched = lines[start..start + old.len()].iter();
        let replaced: Vec<Line> = body
            .iter()
            .filter_map(|line| match line {
                HunkLine::Context(_) => matched.next().map(|line| Line {
                    text: line.text.clone(),
                    ending: line.ending,
                }),
                HunkLine::Remove(_) => {
                    matched.next();
                    None
                }
                HunkLine::Add(text) => Some(Line {
                    text: added(text),
                    ending: newline,
                }),
            })
            .collect();
        let count = replaced.len();
        lines.splice(start..start + old.len(), replaced);
        cursor = start + count;
        anchored = true;
    }
    lines.extend(appended);
    if !ends_with_newline && let Some(last) = lines.last_mut() {
        last.ending = "";
    }
    let mut result = String::with_capacity(content.len() + BOM.len_utf8());
    if bom {
        result.push(BOM);
    }
    for line in &lines {
        result.push_str(&line.text);
        result.push_str(line.ending);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{FileOp, Hunk, HunkLine, apply_hunks, parse_patch};

    /// The hunks of a patch's first (update) operation.
    fn update_hunks(patch: &str) -> Vec<Hunk> {
        match parse_patch(patch).unwrap().into_iter().next().unwrap() {
            FileOp::Update { hunks, .. } => hunks,
            _ => panic!("expected an update"),
        }
    }

    /// `body` applied to `content` as the hunks of one update.
    fn patched(content: &str, body: &str) -> Result<String, String> {
        let patch = format!("*** Begin Patch\n*** Update File: f\n{body}*** End Patch\n");
        apply_hunks(content, &update_hunks(&patch))
    }

    #[test]
    fn parses_add_update_move_and_delete() {
        let patch = "*** Begin Patch\n\
*** Add File: docs/new.md\n\
+hello\n\
+world\n\
*** Update File: src/lib.rs\n\
*** Move to: src/renamed.rs\n\
@@ fn main\n \
before\n\
-old\n\
+new\n \
after\n\
*** Delete File: gone.txt\n\
*** End Patch\n";
        let operations = parse_patch(patch).unwrap();
        assert_eq!(operations.len(), 3);
        assert!(matches!(&operations[0], FileOp::Add { path, content }
            if path == "docs/new.md" && content == "hello\nworld\n"));
        let FileOp::Update {
            path,
            move_to,
            hunks,
        } = &operations[1]
        else {
            panic!("expected update");
        };
        assert_eq!(path, "src/lib.rs");
        assert_eq!(move_to.as_deref(), Some("src/renamed.rs"));
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].context_header.as_deref(), Some("fn main"));
        assert!(matches!(&hunks[0].lines[1], HunkLine::Remove(text) if text == "old"));
        assert!(matches!(&operations[2], FileOp::Delete { path } if path == "gone.txt"));
    }

    #[test]
    fn rejects_malformed_envelopes() {
        assert!(parse_patch("no envelope").is_err());
        assert!(parse_patch("*** Begin Patch\n*** Update File: x\n*** End Patch\n").is_err());
        assert!(parse_patch("*** Begin Patch\n*** Add File: x\n+a\n").is_err());
        assert!(
            parse_patch("*** Begin Patch\n*** Update File: x\n?bogus\n*** End Patch\n").is_err()
        );
        let error = parse_patch("--- a/x\n+++ b/x\n").unwrap_err();
        assert_eq!(
            error,
            "patch must start with `*** Begin Patch`; the first line was `--- a/x`"
        );
        assert!(parse_patch("  \n").unwrap_err().contains("patch is empty"));
    }

    #[test]
    fn tolerates_a_stuttered_begin_marker() {
        let operations =
            parse_patch("\n*** Begin Patch Patch\n*** Delete File: gone.txt\n*** End Patch\n")
                .unwrap();
        assert!(matches!(&operations[0], FileOp::Delete { path } if path == "gone.txt"));
    }

    #[test]
    fn applies_multi_hunk_updates_in_order() {
        let content = "one\ntwo\nthree\nfour\nfive\nsix\n";
        let patch = "*** Begin Patch\n\
*** Update File: f\n\
@@\n \
one\n\
-two\n\
+TWO\n\
@@\n \
five\n\
-six\n\
+SIX\n\
*** End Patch\n";
        let operations = parse_patch(patch).unwrap();
        let FileOp::Update { hunks, .. } = &operations[0] else {
            panic!()
        };
        let updated = apply_hunks(content, hunks).unwrap();
        assert_eq!(updated, "one\nTWO\nthree\nfour\nfive\nSIX\n");
    }

    #[test]
    fn context_mismatch_and_ambiguity_are_errors() {
        let hunks = |patch: &str| {
            let operations = parse_patch(patch).unwrap();
            match operations.into_iter().next().unwrap() {
                FileOp::Update { hunks, .. } => hunks,
                _ => panic!(),
            }
        };
        let missing = hunks("*** Begin Patch\n*** Update File: f\n-absent\n+x\n*** End Patch\n");
        assert!(
            apply_hunks("a\nb\n", &missing)
                .unwrap_err()
                .contains("not found")
        );

        let ambiguous = hunks("*** Begin Patch\n*** Update File: f\n-dup\n+x\n*** End Patch\n");
        assert!(
            apply_hunks("dup\nmid\ndup\n", &ambiguous)
                .unwrap_err()
                .contains("ambiguous")
        );
    }

    #[test]
    fn trailing_whitespace_differences_are_tolerated() {
        let hunks = match parse_patch(
            "*** Begin Patch\n*** Update File: f\n-keep me  \n+kept\n*** End Patch\n",
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        {
            FileOp::Update { hunks, .. } => hunks,
            _ => panic!(),
        };
        let updated = apply_hunks("keep me\n", &hunks).unwrap();
        assert_eq!(updated, "kept\n");
    }

    #[test]
    fn keeps_each_lines_break_and_adds_lines_with_the_files_own() {
        let body = "@@\n one\n-two\n+TWO\n+added\n three\n";
        assert_eq!(
            patched("one\r\ntwo\r\nthree\r\nfour\r\n", body).unwrap(),
            "one\r\nTWO\r\nadded\r\nthree\r\nfour\r\n"
        );
        // A patch written with CRLF reads the same.
        assert_eq!(
            patched(
                "one\r\ntwo\r\nthree\r\nfour\r\n",
                &body.replace('\n', "\r\n")
            )
            .unwrap(),
            "one\r\nTWO\r\nadded\r\nthree\r\nfour\r\n"
        );
        // In a mixed file each line keeps its own break, a context line
        // included, and added lines take the one most lines end with.
        assert_eq!(
            patched("one\ntwo\nthree\r\nfour\n", body).unwrap(),
            "one\nTWO\nadded\nthree\r\nfour\n"
        );
        assert_eq!(
            patched("one\r\ntwo\r\nthree\nfour\r\n", body).unwrap(),
            "one\r\nTWO\r\nadded\r\nthree\nfour\r\n"
        );
        // A file without a final line break still ends without one.
        assert_eq!(
            patched("one\r\ntwo\r\nthree", "@@\n-three\n+3\n").unwrap(),
            "one\r\ntwo\r\n3"
        );
        assert_eq!(
            patched("one\r\ntwo", "@@\n+three\n").unwrap(),
            "one\r\ntwo\r\nthree"
        );
        assert_eq!(patched("one\ntwo", "@@\n-two\n").unwrap(), "one");
    }

    #[test]
    fn end_of_file_marker_anchors_its_hunk_to_the_end() {
        let patch = concat!(
            "*** Begin Patch\n*** Update File: f\n@@\n-x\n+y\n*** End of File\n",
            "@@ second\n-a\n+b\n*** Add File: g\n+g\n*** End of File\n*** End Patch\n"
        );
        let operations = parse_patch(patch).unwrap();
        assert_eq!(operations.len(), 2);
        let FileOp::Update { hunks, .. } = &operations[0] else {
            panic!("expected update");
        };
        assert!(hunks[0].end_of_file);
        assert!(!hunks[1].end_of_file);
        assert!(matches!(&operations[1], FileOp::Add { content, .. } if content == "g\n"));

        // Only the copy that ends the file matches.
        let eof = "@@\n-x\n+y\n*** End of File\n";
        assert_eq!(patched("x\nmid\nx\n", eof).unwrap(), "x\nmid\ny\n");
        let error = patched("x\nend\n", eof).unwrap_err();
        assert!(error.contains("at the end of the file"), "{error}");
        // Lines after the marker start another hunk.
        let error = patched("a\nx\n", "@@\n-x\n+y\n*** End of File\n-a\n+b\n").unwrap_err();
        assert!(
            error.starts_with("hunk context not found: \"a\"; "),
            "{error}"
        );
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_first_line_and_the_file_keeps_it() {
        // Visual Studio saves C# files this way. Before, a hunk naming the
        // first line without the invisible mark was "not found".
        let file = "\u{feff}using System;\r\nusing System.Collections.Generic;\r\n";
        let body = "@@\n using System;\n+using System.Linq;\n using System.Collections.Generic;\n";
        assert_eq!(
            patched(file, body).unwrap(),
            "\u{feff}using System;\r\nusing System.Linq;\r\nusing System.Collections.Generic;\r\n"
        );
        // A hunk that copied the mark from a read finds the line too, and
        // the mark is not written into the middle of the file.
        let marked = "@@\n-\u{feff}using System;\n+\u{feff}using System.IO;\n";
        assert_eq!(
            patched(file, marked).unwrap(),
            "\u{feff}using System.IO;\r\nusing System.Collections.Generic;\r\n"
        );
        let located = "@@ \u{feff}using System;\n+// first\n";
        assert!(!patched(file, located).unwrap().contains("\u{feff}// first"));
    }

    #[test]
    fn context_that_is_not_found_says_how_to_retry() {
        let error = patched("a\nb\n", "@@\n-c\n+d\n").unwrap_err();
        assert_eq!(
            error,
            "hunk context not found: \"c\"; the file's lines differ from the hunk's ' ' and '-' lines. Read the file again and copy those lines exactly as they are now, indentation included"
        );
    }

    #[test]
    fn pure_additions_append_at_the_end_whatever_their_locator() {
        assert_eq!(patched("a\nb\n", "@@\n+c\n+d\n").unwrap(), "a\nb\nc\nd\n");
        assert_eq!(
            patched("a\nb\n", "@@\n+c\n*** End of File\n").unwrap(),
            "a\nb\nc\n"
        );
        assert_eq!(patched("", "@@\n+first\n").unwrap(), "first\n");
        assert_eq!(patched("a", "@@\n+b\n").unwrap(), "a\nb");
        // An addition goes at the end after the other hunks, which still
        // match from where they would have.
        assert_eq!(
            patched("one\ntwo\nthree\n", "@@\n+after\n@@\n one\n-two\n+TWO\n").unwrap(),
            "one\nTWO\nthree\nafter\n"
        );
        // A locator, found once, twice or not at all, changes nothing about
        // where (as in Codex), so it never lands inside a function.
        let file = "def a():\n    return 1\n";
        let added = "\ndef b():\n    return 2\n";
        for locator in ["def a():", "return", "missing"] {
            assert_eq!(
                patched(
                    file,
                    &format!("@@ {locator}\n+\n+def b():\n+    return 2\n")
                )
                .unwrap(),
                format!("{file}{added}"),
                "{locator}"
            );
        }
        assert_eq!(patched("", "@@ top\n+x = 1\n").unwrap(), "x = 1\n");
        // An edit and then an addition under the same locator.
        assert_eq!(
            patched(
                file,
                "@@ def a():\n-    return 1\n+    return 10\n@@ def a():\n+\n+def b():\n+    return 2\n"
            )
            .unwrap(),
            "def a():\n    return 10\n\ndef b():\n    return 2\n"
        );
        // A locator alone narrows the hunk after it (`@@ class` then `@@ fn`).
        assert_eq!(
            patched(
                "impl B {\n    fn run() {\n        old();\n    }\n}\nimpl A {\n    fn run() {\n        old();\n    }\n}\n",
                "@@ impl A\n@@ fn run\n-        old();\n+        new();\n"
            )
            .unwrap(),
            "impl B {\n    fn run() {\n        old();\n    }\n}\nimpl A {\n    fn run() {\n        new();\n    }\n}\n"
        );
    }

    #[test]
    fn a_locator_takes_the_first_match_after_it_when_the_lines_recur_further_on() {
        let file = "def handle_orders(items):\n    result = []\n    return result\n\n\ndef handle_returns(items):\n    result = []\n    return result\n";
        // Before, the copy in the second function made this "ambiguous (2
        // matches)", although the locator names the first.
        assert_eq!(
            patched(
                file,
                "@@ def handle_orders(items):\n     result = []\n+    result.sort()\n     return result\n"
            )
            .unwrap(),
            "def handle_orders(items):\n    result = []\n    result.sort()\n    return result\n\n\ndef handle_returns(items):\n    result = []\n    return result\n"
        );
        // The second function's own locator still reaches its copy.
        assert!(
            patched(
                file,
                "@@ def handle_returns(items):\n-    return result\n+    return []\n"
            )
            .unwrap()
            .ends_with("    result = []\n    return []\n")
        );
        // Without a locator the hunk names no place, and is still refused.
        let error =
            patched(file, "@@\n     result = []\n+    x\n     return result\n").unwrap_err();
        assert!(
            error.contains("ambiguous (2 matches, at lines 2, 7)"),
            "{error}"
        );
    }

    #[test]
    fn a_locator_names_the_line_it_is_before_one_that_mentions_it() {
        // `// see fn run()` mentions the locator, and a hunk looked for after
        // it would be ambiguous; the hunk is under the line that is it.
        assert_eq!(
            patched(
                "// see fn run()\n    step();\nfn run()\n    step();\n",
                "@@ fn run()\n-    step();\n+    STEP();\n"
            )
            .unwrap(),
            "// see fn run()\n    step();\nfn run()\n    STEP();\n"
        );
        let file = "// see fn run()\nfn run()\n    step();\n";
        // As before, a hunk found only after a line that contains the
        // locator still applies there.
        assert_eq!(
            patched(file, "@@ fn run()\n-// see fn run()\n+// see run()\n").unwrap(),
            "// see run()\nfn run()\n    step();\n"
        );
        assert_eq!(
            patched(
                "// call fn run\nx = 1\nfn run\n",
                "@@ fn run\n-x = 1\n+x = 2\n"
            )
            .unwrap(),
            "// call fn run\nx = 2\nfn run\n"
        );
    }

    /// Python a GPT model patched: the same lines in two places.
    const STEPS: &str = "class Runner:\n    def start(self, task_id):\n        self._emit(\"step_started\", task_id, {\n            \"retry_safe\": False,\n        })\n\n    def fail(self, task_id):\n        self._emit(\"step_failed\", task_id, {\n            \"retry_safe\": False,\n        })\n";

    #[test]
    fn a_hunk_after_another_goes_to_the_next_place_its_lines_are() {
        // The second hunk's lines are in both methods; it follows the first,
        // which is in `start`, so it means the next ones, in `fail`.
        let updated = patched(
            STEPS,
            "@@\n     def start(self, task_id):\n-        self._emit(\"step_started\", task_id, {\n+        self._emit(\"started\", task_id, {\n@@\n             \"retry_safe\": False,\n+            \"attempt\": 2,\n         })\n",
        )
        .unwrap();
        assert_eq!(
            updated,
            STEPS.replace("\"step_started\"", "\"started\"").replacen(
                "            \"retry_safe\": False,\n",
                "            \"retry_safe\": False,\n            \"attempt\": 2,\n",
                1
            )
        );
        // That is the first place after the first hunk: in `start` itself,
        // which the second hunk reaches before `fail`.
        assert!(updated.find("\"attempt\"").unwrap() < updated.find("def fail").unwrap());
    }

    #[test]
    fn a_locator_that_only_begins_its_line_still_says_where() {
        // `@@ def start` is not the whole line, and the hunk's lines are in
        // both methods after it: they go to the first place after it.
        let updated = patched(
            STEPS,
            "@@ def start\n             \"retry_safe\": False,\n+            \"first\": True,\n         })\n",
        )
        .unwrap();
        assert!(
            updated.contains(
                "\"step_started\", task_id, {\n            \"retry_safe\": False,\n            \"first\": True,\n        })\n"
            ),
            "{updated}"
        );
        assert_eq!(updated.matches("\"first\"").count(), 1);
    }

    #[test]
    fn a_first_hunk_that_names_no_place_is_refused_with_the_lines_it_could_mean() {
        let error = patched(
            STEPS,
            "@@\n-            \"retry_safe\": False,\n+            \"retry_safe\": True,\n",
        )
        .unwrap_err();
        assert!(
            error.starts_with("hunk context is ambiguous (2 matches, at lines 4, 9)"),
            "{error}"
        );
        assert!(
            error.contains("@@ line naming the function or class"),
            "{error}"
        );
        // A locator the file does not have names no place either.
        let error = patched(
            STEPS,
            "@@ def missing(self):\n-            \"retry_safe\": False,\n+            \"retry_safe\": True,\n",
        )
        .unwrap_err();
        assert!(error.contains("ambiguous (2 matches"), "{error}");
    }

    #[test]
    fn lines_written_with_other_indentation_are_found_and_what_is_added_follows_the_file() {
        // The model dropped the method's indentation from every line.
        let file = "class A:\n    def run(self):\n        x = 1\n        return x\n";
        assert_eq!(
            patched(
                file,
                "@@\n def run(self):\n-    x = 1\n+    x = 2\n+    y = x\n     return x\n"
            )
            .unwrap(),
            "class A:\n    def run(self):\n        x = 2\n        y = x\n        return x\n"
        );
        // Unevenly different indentation still finds the place; what is
        // added is written as the hunk has it.
        assert_eq!(
            patched("if a:\n    b()\n", "@@\n  if a:\n-b()\n+    c()\n").unwrap(),
            "if a:\n    c()\n"
        );
        // An exact match wins over one that ignores indentation.
        assert_eq!(
            patched("x = 1\n    x = 1\n", "@@\n-    x = 1\n+    x = 2\n").unwrap(),
            "x = 1\n    x = 2\n"
        );
    }

    #[test]
    fn typographic_punctuation_in_the_file_meets_its_ascii_spelling() {
        let file = "label = \u{201c}AI\u{3000}reply\u{201d}  # \u{2014} draft\nnext = 1\n";
        assert_eq!(
            patched(
                file,
                "@@\n label = \"AI reply\"  # - draft\n-next = 1\n+next = 2\n"
            )
            .unwrap(),
            "label = \u{201c}AI\u{3000}reply\u{201d}  # \u{2014} draft\nnext = 2\n"
        );
        // A locator is found the same way.
        assert_eq!(
            patched(
                "// \u{2018}main\u{2019}\nfn a() {}\n// x\nfn a() {}\n",
                "@@ // 'main'\n-fn a() {}\n+fn b() {}\n"
            )
            .unwrap(),
            "// \u{2018}main\u{2019}\nfn b() {}\n// x\nfn a() {}\n"
        );
    }

    #[test]
    fn a_blank_line_that_ends_a_hunk_is_not_needed_in_the_file() {
        // As a diff of the file's end shows it, or a gap before the next
        // operation.
        assert_eq!(patched("a\nb\n", "@@\n a\n-b\n+c\n \n").unwrap(), "a\nc\n");
        assert_eq!(patched("a\nb\n", "@@\n a\n-b\n+c\n\n").unwrap(), "a\nc\n");
        // One the file has is kept as its own.
        assert_eq!(
            patched("a\nb\n\nd\n", "@@\n a\n-b\n+c\n \n").unwrap(),
            "a\nc\n\nd\n"
        );
    }

    #[test]
    fn context_lines_stay_as_the_file_has_them() {
        assert_eq!(
            patched("keep  \nold\n", "@@\n keep\n-old\n+new\n").unwrap(),
            "keep  \nnew\n"
        );
    }

    #[test]
    fn context_that_is_not_found_says_where_it_comes_nearest() {
        let error = patched("one\ntwo\nthree\n", "@@\n one\n two\n-four\n+five\n").unwrap_err();
        assert_eq!(
            error,
            "hunk context not found: \"one\"; the file's lines differ from the hunk's ' ' and '-' lines (its first 2 lines are at line 1, but where the hunk has \"four\" the file has \"three\"). Read the file again and copy those lines exactly as they are now, indentation included"
        );
        // Hunks out of the file's order.
        let error = patched("a\nb\nc\n", "@@\n-c\n+C\n@@\n-a\n+A\n").unwrap_err();
        assert!(
            error.contains(
                "they are at line 1, above the hunk before it: hunks follow the order of the file"
            ),
            "{error}"
        );
    }
}
