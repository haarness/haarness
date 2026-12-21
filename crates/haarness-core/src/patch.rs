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

/// Whether `character` can be part of a name in code.
fn in_a_name(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$')
}

/// Whether `line` begins with the locator `header` (after its indentation),
/// the whole of a name: `def run` begins `def run(self):` but not
/// `def run_all():`, and `class Foo` begins `class Foo:` but not
/// `class FooBar:`.
fn begins_with(line: &str, header: &str) -> bool {
    let begins = |line: &str, header: &str| {
        line.trim_start()
            .strip_prefix(header)
            .is_some_and(|rest| !header.ends_with(in_a_name) || !rest.starts_with(in_a_name))
    };
    begins(line, header) || begins(&plain_punctuation(line), &plain_punctuation(header))
}

/// Whether `line` holds the locator `header` as a whole: not inside a
/// longer name at either end. `handle()` is whole in `def handle():`, and
/// `class Foo` is not in `class FooBar:`.
fn holds(line: &str, header: &str) -> bool {
    let whole = |text: &str, header: &str| {
        text.match_indices(header).any(|(at, _)| {
            (!header.starts_with(in_a_name) || !text[..at].ends_with(in_a_name))
                && (!header.ends_with(in_a_name)
                    || !text[at + header.len()..].starts_with(in_a_name))
        })
    };
    whole(line, header) || whole(&plain_punctuation(line), &plain_punctuation(header))
}

/// What an `@@` locator says about where a hunk is, read from a line on.
#[derive(Debug, PartialEq, Eq)]
enum Locator {
    /// The line it names: the first that is the locator once trimmed (or
    /// with its punctuation as ASCII), else the first that begins with it
    /// (see [`begins_with`]), else the one line that contains it, as a
    /// whole (see [`holds`]).
    Names(usize),
    /// It is only part of each of these lines, so it names none of them: a
    /// shorter name inside a longer one, or several lines that mention it.
    PartOf(Vec<usize>),
    /// No line from there on has it.
    Absent,
}

fn locate(lines: &[Line], from: usize, header: &str) -> Locator {
    let Some(rest) = lines.get(from..) else {
        return Locator::Absent;
    };
    if let Some(offset) = rest
        .iter()
        .position(|line| names(&line.text, header))
        .or_else(|| rest.iter().position(|line| begins_with(&line.text, header)))
    {
        return Locator::Names(from + offset);
    }
    let plain = plain_punctuation(header);
    let containing = rest
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            line.text.contains(header) || plain_punctuation(&line.text).contains(&plain)
        })
        .map(|(offset, _)| from + offset)
        .collect::<Vec<_>>();
    match containing.as_slice() {
        [] => Locator::Absent,
        [line] if holds(&lines[*line].text, header) => Locator::Names(*line),
        _ => Locator::PartOf(containing),
    }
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
///
/// For a hunk that `adds` lines, lines found only with other indentation
/// than the hunk's count only where it differs by one shift throughout
/// (see [`indentation_fit`]): otherwise how deep the added lines go is
/// unsure, and a guess can move code out of its block or break it.
fn find_old(
    lines: &[Line],
    old: &[&str],
    first: usize,
    last: usize,
    adds: bool,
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
            .filter(|&start| {
                !adds
                    || matches!(closeness, Closeness::Exact | Closeness::TrailingSpace)
                    || indentation_fit(lines, start, old) != Indentation::Uneven
            })
            .collect::<Vec<usize>>();
        (!starts.is_empty()).then_some((closeness, starts))
    })
}

/// The leading spaces and tabs of `text`.
fn indentation(text: &str) -> &str {
    &text[..text.len() - text.trim_start_matches([' ', '\t']).len()]
}

/// How the indentation of a hunk's ' ' and '-' lines meets the file's
/// lines from `start`.
#[derive(Debug, PartialEq, Eq)]
enum Indentation {
    /// Every non-blank line pair agrees.
    Same,
    /// Every non-blank line pair differs by the same leading part: the
    /// hunk's lines all have `hunk` where the file's have `file` (the hunk
    /// left out, or added, the same spaces on every line).
    Shifted { hunk: String, file: String },
    /// They differ, and not by one shift throughout: two spaces a level
    /// where the file has four, spaces where it has tabs, a line at the
    /// file's depth beside others that are not.
    Uneven,
}

fn indentation_fit(lines: &[Line], start: usize, old: &[&str]) -> Indentation {
    let mut shift: Option<(&str, &str)> = None;
    for (line, hunk) in lines[start..start + old.len()].iter().zip(old) {
        let file = line.text.as_str();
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
            Some(_) => return Indentation::Uneven,
        }
    }
    match shift {
        Some((hunk, file)) if hunk != file => Indentation::Shifted {
            hunk: hunk.to_owned(),
            file: file.to_owned(),
        },
        _ => Indentation::Same,
    }
}

/// Where a hunk goes in a file, or why it goes nowhere.
enum Placement {
    At {
        start: usize,
        closeness: Closeness,
    },
    Missing,
    /// Its lines are at each of these lines, and nothing before it says
    /// which one it means, for this reason.
    Ambiguous(Vec<usize>, Unsaid),
    /// Its lines are only at these lines, above the line its locator names
    /// (`header`, at `line`).
    BeforeLocator {
        header: String,
        line: usize,
        starts: Vec<usize>,
    },
}

/// Why nothing says which of a hunk's places it means.
enum Unsaid {
    /// It is the first of its file and has a bare `@@`.
    NoLocator,
    /// Its locator is no line of the file.
    LocatorAbsent(String),
    /// Its locator is only part of each of these lines.
    LocatorPartOf(String, Vec<usize>),
    /// Its locator names this line, which the hunks before it have passed,
    /// and the block that line opens ends before its lines.
    LocatorPassed(String, usize),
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

/// Whether a hunk adds a line with text (whose indentation matters).
fn adds_text(body: &[HunkLine]) -> bool {
    body.iter()
        .any(|line| matches!(line, HunkLine::Add(text) if !text.trim().is_empty()))
}

/// Where the hunk lines `body` go, looked for from `cursor`. An
/// end-of-file hunk is tried only where its lines end the file.
///
/// Its lines may be at several places. As GPT models are trained to write
/// patches, the first place from where the search starts is the one meant
/// when something says where the hunk is:
/// - A locator that names a line from the cursor on says the hunk is
///   after it: the first place that reaches that line (a decorator above
///   `def b():`) or is after it, else the first after the first line from
///   the cursor that holds the locator (see [`holds`]). Places only above
///   those are refused.
/// - A hunk without a locator follows an earlier hunk or locator of the
///   same file (`anchored`), after which the hunks follow the order of the
///   file.
/// - A locator that names a line the hunks before it have passed (`@@ def
///   start():` again, for a second change in it) is such a hunk while its
///   lines are still in the block that line opens: every line between
///   them with text is indented under it (by its indentation and more).
///
/// Otherwise the locator names no place (the file does not have it, it is
/// only part of several lines, or the block it names has ended), as a bare
/// `@@` on the first hunk of a file does not: one place is taken, and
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
    let adds = adds_text(body);
    let last = lines.len().saturating_sub(old.len());
    let find = |from: usize| {
        let first = if end_of_file { last.max(from) } else { from };
        find_old(lines, &old, first, last, adds)
    };
    let at = |(closeness, starts): (Closeness, Vec<usize>)| Placement::At {
        start: starts[0],
        closeness,
    };
    let locator = header.map(|header| (header, locate(lines, cursor, header)));
    if let Some((header, Locator::Names(line))) = locator {
        // From where a place reaches the named line, then after the first
        // line that holds the locator.
        let reaching = cursor.max((line + 1).saturating_sub(old.len()));
        let mention = (cursor..=line)
            .find(|&index| holds(&lines[index].text, header))
            .unwrap_or(line);
        if let Some(found) = find(reaching).or_else(|| find(mention)) {
            return at(found);
        }
        return match find(cursor) {
            Some((_, starts)) => Placement::BeforeLocator {
                header: header.to_owned(),
                line,
                starts,
            },
            None => Placement::Missing,
        };
    }
    let Some((closeness, starts)) = find(cursor) else {
        return Placement::Missing;
    };
    let unsaid = match locator {
        None if anchored => return at((closeness, starts)),
        None => Unsaid::NoLocator,
        Some((header, Locator::PartOf(named))) => Unsaid::LocatorPartOf(header.to_owned(), named),
        // Absent from the cursor on: before it, it may name a line the hunks
        // before this one have passed.
        Some((header, _)) => match locate(lines, 0, header) {
            Locator::Names(line) => {
                // Under it: indented more, by what it is indented and then
                // more (a tab is no shorter than four spaces).
                let opener = indentation(&lines[line].text);
                let in_block = lines[line + 1..starts[0]].iter().all(|between| {
                    let inner = indentation(&between.text);
                    between.text.trim().is_empty()
                        || (inner.len() > opener.len() && inner.starts_with(opener))
                });
                if anchored && in_block {
                    return at((closeness, starts));
                }
                Unsaid::LocatorPassed(header.to_owned(), line)
            }
            Locator::PartOf(named) => Unsaid::LocatorPartOf(header.to_owned(), named),
            Locator::Absent => Unsaid::LocatorAbsent(header.to_owned()),
        },
    };
    if starts.len() == 1 {
        return at((closeness, starts));
    }
    Placement::Ambiguous(starts, unsaid)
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
            if let Some(Locator::Names(found)) = header.map(|header| locate(&lines, cursor, header))
            {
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
                // Lines found only with indentation that differs unevenly.
                let last = lines.len().saturating_sub(old.len());
                let uneven = find_old(&lines, &old, 0, last, false)
                    .filter(|(closeness, _)| {
                        adds_text(body)
                            && matches!(closeness, Closeness::Spaces | Closeness::Punctuation)
                    })
                    .and_then(|(_, starts)| {
                        starts.into_iter().find(|&start| {
                            indentation_fit(&lines, start, &old) == Indentation::Uneven
                        })
                    });
                let hint = match (uneven, nearest(&lines, &old, 0)) {
                    (Some(start), _) => format!(
                        " (they are at line {} with other indentation, which differs from the file's by more than one shift: how deep the lines it adds go is unsure)",
                        start + 1
                    ),
                    (None, nearest) => match nearest {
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
                            file_line
                                .map_or_else(|| "ends".to_owned(), |line| format!("has {line:?}"))
                        ),
                        None => String::new(),
                    },
                };
                return Err(format!(
                    "hunk context not found: {first_old:?}; {RETRY_DIFFER}{hint}. {RETRY_READ}"
                ));
            }
            Placement::Ambiguous(starts, unsaid) => {
                let why = match unsaid {
                    Unsaid::NoLocator => "nothing before this hunk says which one it means. Start it with an @@ line naming the function or class it is in".to_owned(),
                    Unsaid::LocatorAbsent(header) => format!(
                        "its @@ line {header:?} is no line of the file, so it says nothing about which one it means. Write the @@ line as the file has the function or class line"
                    ),
                    Unsaid::LocatorPartOf(header, named) => format!(
                        "its @@ line {header:?} is part of {}, so it says nothing about which one it means. Write the whole line it means as the file has it",
                        if named.len() == 1 {
                            format!("line {}, and does not name it", named[0] + 1)
                        } else {
                            format!("lines {}, and names none of them", line_numbers(&named))
                        }
                    ),
                    Unsaid::LocatorPassed(header, line) => format!(
                        "its @@ line {header:?} names line {}, which the hunks before it have passed, and none of them is in the block it opens, so it says nothing about which one it means. Write the @@ line of the function or class they are in",
                        line + 1
                    ),
                };
                return Err(format!(
                    "hunk context is ambiguous ({} matches, at lines {}): {first_old:?}; {why}, or give more unchanged lines around the change",
                    starts.len(),
                    line_numbers(&starts)
                ));
            }
            Placement::BeforeLocator {
                header,
                line,
                starts,
            } => {
                return Err(format!(
                    "hunk context is not after the line its @@ line {header:?} names (line {}): {first_old:?} is at {} {}, above it. Write the @@ line of the function or class they are in",
                    line + 1,
                    if starts.len() == 1 { "line" } else { "lines" },
                    line_numbers(&starts)
                ));
            }
        };
        // Lines written with other indentation than the file's: what the
        // hunk adds is shifted onto the file's indentation too, when every
        // line it matched differs the same way.
        // (Placed with unevenly other indentation, it adds no line with
        // text: see `find_old`.)
        let shift = if matches!(closeness, Closeness::Spaces | Closeness::Punctuation) {
            indentation_fit(&lines, start, &old)
        } else {
            Indentation::Same
        };
        let added = |text: &String| match &shift {
            Indentation::Shifted { hunk, file }
                if !text.trim().is_empty() && text.starts_with(hunk.as_str()) =>
            {
                format!("{file}{}", &text[hunk.len()..])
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
    fn a_locator_that_is_only_part_of_another_line_does_not_say_where() {
        // `class Foo` begins `class FooBar:` too, which comes first.
        let file = "class FooBar:\n    def run(self):\n        return 1\n\nclass Foo:\n    def run(self):\n        return 1\n";
        assert_eq!(
            patched(file, "@@ class Foo\n-        return 1\n+        return 2\n").unwrap(),
            "class FooBar:\n    def run(self):\n        return 1\n\nclass Foo:\n    def run(self):\n        return 2\n"
        );
        let file = "def run_all():\n    step()\n\ndef run():\n    step()\n";
        assert_eq!(
            patched(file, "@@ def run\n-    step()\n+    STEP()\n").unwrap(),
            "def run_all():\n    step()\n\ndef run():\n    STEP()\n"
        );
        // A locator inside two lines (a comment that mentions it) names
        // neither, and the hunk's two places are refused.
        let file = "# TODO: handle(): see parse\n    return None\ndef handle():\n    return None\n";
        let error = patched(file, "@@ handle()\n-    return None\n+    return 1\n").unwrap_err();
        assert!(
            error.starts_with("hunk context is ambiguous (2 matches, at lines 2, 4)"),
            "{error}"
        );
        assert!(
            error.contains("\"handle()\" is part of lines 1, 3"),
            "{error}"
        );
        // In one line only, it names that line.
        assert_eq!(
            patched(
                "# x\n    return None\ndef handle():\n    return None\n",
                "@@ handle()\n-    return None\n+    return 1\n"
            )
            .unwrap(),
            "# x\n    return None\ndef handle():\n    return 1\n"
        );
    }

    #[test]
    fn a_later_hunk_whose_locator_is_not_in_the_file_is_refused_too() {
        let file = "def start():\n    go()\n\ndef stop():\n    go()\n\ndef restart():\n    go()\n";
        // The second locator is misspelt: the first place after the first
        // hunk (in `stop`) is not what it names.
        let error = patched(
            file,
            "@@ def start():\n-    go()\n+    begin()\n@@ def restrat():\n-    go()\n+    again()\n",
        )
        .unwrap_err();
        assert!(
            error.starts_with("hunk context is ambiguous (2 matches, at lines 5, 8)"),
            "{error}"
        );
        assert!(
            error.contains("\"def restrat():\" is no line of the file"),
            "{error}"
        );
        // A locator the hunk before it passed (the same function again)
        // still lets the hunks follow the file's order.
        assert_eq!(
            patched(
                "def start():\n    go()\n    go()\n\ndef stop():\n    go()\n",
                "@@ def start():\n-    go()\n+    begin()\n@@ def start():\n-    go()\n+    again()\n",
            )
            .unwrap(),
            "def start():\n    begin()\n    again()\n\ndef stop():\n    go()\n"
        );
        // Spelt right, it goes where it says.
        assert!(
            patched(
                file,
                "@@ def start():\n-    go()\n+    begin()\n@@ def restart():\n-    go()\n+    again()\n",
            )
            .unwrap()
            .ends_with("def stop():\n    go()\n\ndef restart():\n    again()\n")
        );
    }

    /// Three functions with the same line, as the hunks below change them.
    const RUNS: &str =
        "def start():\n    go()\n\ndef stop():\n    go()\n\ndef restart():\n    go()\n";

    #[test]
    fn a_locator_the_hunks_before_have_passed_holds_only_inside_its_block() {
        let first = "@@ def start():\n-    go()\n+    begin()\n";
        let refused = |file: &str, second: &str, says: &str| {
            let error = patched(file, &format!("{first}{second}")).unwrap_err();
            assert!(error.contains("hunk context is ambiguous"), "{error}");
            assert!(error.contains(says), "{error}");
        };
        // `start` has no second `go()`: the next ones are in `stop` and
        // `restart`, outside the block `def start():` opens.
        refused(
            RUNS,
            "@@ def start():\n-    go()\n+    again()\n",
            "\"def start():\" names line 1, which the hunks before it have passed, and none of them is in the block it opens",
        );
        // The second locator was meant for `restart`.
        refused(
            "def start():\n    go()\n\ndef stop():\n    go()\n    done()\n\ndef restart():\n    go()\n    done()\n",
            "@@ def start():\n     go()\n+    again()\n",
            "which the hunks before it have passed",
        );
        // A locator only a comment above `start` holds.
        refused(
            &format!("# start here: the entry point\n{RUNS}"),
            "@@ start here\n-    go()\n+    again()\n",
            "\"start here\" names line 1, which the hunks before it have passed",
        );
        // A locator that is only part of two earlier lines names none.
        refused(
            &format!("# run it once\n# run it twice\n{RUNS}"),
            "@@ run it\n-    go()\n+    again()\n",
            "\"run it\" is part of lines 1, 2",
        );
        // The second change still in `start` goes there.
        assert_eq!(
            patched(
                "def start():\n    go()\n\n    go()\n\ndef stop():\n    go()\n",
                &format!("{first}@@ def start():\n-    go()\n+    again()\n"),
            )
            .unwrap(),
            "def start():\n    begin()\n\n    again()\n\ndef stop():\n    go()\n"
        );
        // So does one in a block of braces.
        assert_eq!(
            patched(
                "fn start() {\n    go();\n    go();\n}\n\nfn stop() {\n    go();\n}\n",
                "@@ fn start() {\n-    go();\n+    begin();\n@@ fn start() {\n-    go();\n+    again();\n",
            )
            .unwrap(),
            "fn start() {\n    begin();\n    again();\n}\n\nfn stop() {\n    go();\n}\n"
        );
    }

    #[test]
    fn a_block_ends_at_a_line_not_indented_under_the_line_that_opens_it() {
        // Tabs in `start`, spaces after it: four spaces are more bytes than
        // one tab, and still not under it, so `start`'s block has ended.
        let file = "\tfunction start() {\n\t\tgo();\n    }\n    function stop() {\n        go();\n    }\n    function restart() {\n        go();\n    }\n";
        let error = patched(
            file,
            "@@ function start() {\n-\t\tgo();\n+\t\tbegin();\n@@ function start() {\n-        go();\n+        again();\n",
        )
        .unwrap_err();
        assert!(
            error.contains("names line 1, which the hunks before it have passed, and none of them is in the block it opens"),
            "{error}"
        );
        // Lines under the tab, whatever follows it, are in the block.
        assert_eq!(
            patched(
                "\tfunction start() {\n\t\tgo();\n\t    go();\n\t}\n\tfunction stop() {\n\t    go();\n\t}\n",
                "@@ function start() {\n-\t\tgo();\n+\t\tbegin();\n@@ function start() {\n-\t    go();\n+\t    again();\n",
            )
            .unwrap(),
            "\tfunction start() {\n\t\tbegin();\n\t    again();\n\t}\n\tfunction stop() {\n\t    go();\n\t}\n"
        );
    }

    #[test]
    fn a_hunk_before_the_line_its_locator_names_goes_only_where_it_reaches_that_line() {
        // `go()` is in `a`, above `def b():`: not where the locator says.
        let error = patched(
            "def a():\n    go()\ndef b():\n    pass\n",
            "@@ def b():\n-    go()\n+    stop()\n",
        )
        .unwrap_err();
        assert!(
            error.starts_with(
                "hunk context is not after the line its @@ line \"def b():\" names (line 3): \"    go()\" is at line 2, above it"
            ),
            "{error}"
        );
        // A decorator above `def b():` runs into the line it names.
        assert_eq!(
            patched(
                "def a():\n    go()\n\n@cache\ndef b():\n    pass\n",
                "@@ def b():\n-@cache\n+@lru_cache\n def b():\n",
            )
            .unwrap(),
            "def a():\n    go()\n\n@lru_cache\ndef b():\n    pass\n"
        );
    }

    #[test]
    fn one_line_that_holds_a_locator_inside_a_longer_name_does_not_name_it() {
        let error = patched(
            "class FooBar:\n    x = 1\nclass Baz:\n    x = 1\n",
            "@@ class Foo\n-    x = 1\n+    x = 2\n",
        )
        .unwrap_err();
        assert!(
            error.starts_with("hunk context is ambiguous (2 matches, at lines 2, 4)"),
            "{error}"
        );
        assert!(
            error.contains("\"class Foo\" is part of line 1,"),
            "{error}"
        );
        // A whole name in one line still names it.
        assert_eq!(
            patched(
                "# x\n    return None\ndef handle():\n    return None\n",
                "@@ handle()\n-    return None\n+    return 1\n"
            )
            .unwrap(),
            "# x\n    return None\ndef handle():\n    return 1\n"
        );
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
        // Unevenly different indentation says nothing sure about how deep
        // what it adds goes: no place (see the test after this one).
        let error = patched("if a:\n    b()\n", "@@\n  if a:\n-b()\n+    c()\n").unwrap_err();
        assert!(error.starts_with("hunk context not found"), "{error}");
        // An exact match wins over one that ignores indentation.
        assert_eq!(
            patched("x = 1\n    x = 1\n", "@@\n-    x = 1\n+    x = 2\n").unwrap(),
            "x = 1\n    x = 2\n"
        );
    }

    #[test]
    fn lines_indented_otherwise_by_more_than_one_shift_are_refused_when_lines_are_added() {
        let refused = |file: &str, body: &str| {
            let error = patched(file, body).unwrap_err();
            assert!(error.starts_with("hunk context not found"), "{error}");
            assert!(error.contains("with other indentation"), "{error}");
            assert!(error.contains("copy those lines exactly"), "{error}");
        };
        // Written two spaces deep where the file has four: the body would
        // land outside its `if`, or break it.
        let file = "def f():\n    if x:\n        y()\n    return\n";
        refused(
            file,
            "@@\n def f():\n   if x:\n-    y()\n+    z()\n   return\n",
        );
        refused(
            "def f():\n    if x:\n        a()\n        b()\n",
            "@@\n   if x:\n     a()\n-    b()\n+    c()\n",
        );
        // Spaces for a file's tabs.
        refused(
            "\tif x:\n\t\ty()\n",
            "@@\n    if x:\n-        y()\n+        z()\n",
        );
        // A YAML key's siblings at another depth.
        refused("x:\r\n    a = 1\r\n", "@@\n x:\n-  a = 1\n+  a = 2\n");
        // Lines only taken out leave nothing to place.
        assert_eq!(
            patched(file, "@@\n def f():\n   if x:\n-    y()\n   return\n").unwrap(),
            "def f():\n    if x:\n    return\n"
        );
        // One shift throughout still applies, spaces for tabs included.
        assert_eq!(
            patched("\tif x:\n\t\ty()\n", "@@\n-        y()\n+        z()\n").unwrap(),
            "\tif x:\n\t\tz()\n"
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
