//! Where an `edit`'s `old` is when the file does not hold it as written.
//!
//! Models copy text from a read with small differences: spaces at the end
//! of lines, another indentation, a blank line before or after it, ASCII
//! where the file has typographic quotes or dashes, or the whole text
//! escaped once more than JSON needs. Each reading here sets one such
//! difference aside, loosest last, and the first that finds `old` anywhere
//! decides. A reading only says where `old` is; `edit` still changes one
//! place only (or every place with `replaceAll`), and refuses when a reading
//! finds several. Readings that would guess at text the model did not quote
//! (similar lines, a block known only by its first and last line) are not
//! used: they could change lines the model never saw.

use std::collections::HashMap;
use std::ops::Range;

/// What a reading set aside to find `old`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reading {
    /// Spaces and tabs that end lines.
    TrailingSpace,
    /// Blank lines and spaces before and after the text.
    Ends,
    /// Indentation, the same for every line.
    Indentation,
    /// Typographic quotes, dashes and spaces, and indentation.
    Punctuation,
    /// One escaping too many (`\n`, `\t`, `\"` written out).
    Escapes,
}

impl Reading {
    /// How a result or a refusal says what was set aside.
    pub(super) fn words(self) -> &'static str {
        match self {
            Self::TrailingSpace => "with the spaces that end its lines aside",
            Self::Ends => "without the blank space around it",
            Self::Indentation => "with its indentation aside",
            Self::Punctuation => "with typographic quotes, dashes and spaces read as ASCII",
            Self::Escapes => {
                "with its escapes (\\n, \\t, \\\") read as the characters they stand for"
            }
        }
    }
}

/// Every place a reading finds `old` in `text`, with what goes there in
/// place of it: `new` as the reading adjusts it (the file's indentation,
/// its own spelling of the lines `new` keeps unchanged, its line breaks).
pub(super) struct Found {
    pub(super) reading: Reading,
    pub(super) places: Vec<(Range<usize>, String)>,
}

/// The first reading that finds `old` in `text`, or `None` when none does.
/// Only for an `old` that is not in `text` as written.
pub(super) fn find(text: &str, old: &str, new: &str) -> Option<Found> {
    let old = old.replace("\r\n", "\n");
    let new = new.replace("\r\n", "\n");
    if old.trim().is_empty() {
        return None;
    }
    let lines = file_lines(text);
    let found = |reading, places: Vec<(Range<usize>, String)>| {
        (!places.is_empty()).then_some(Found { reading, places })
    };
    found(
        Reading::TrailingSpace,
        line_blocks(text, &lines, &old, &new, Reading::TrailingSpace),
    )
    .or_else(|| found(Reading::Ends, ends(text, &old, &new)))
    .or_else(|| {
        found(
            Reading::Indentation,
            line_blocks(text, &lines, &old, &new, Reading::Indentation),
        )
    })
    .or_else(|| {
        found(
            Reading::Punctuation,
            line_blocks(text, &lines, &old, &new, Reading::Punctuation),
        )
    })
    .or_else(|| found(Reading::Escapes, escapes(text, &old, &new)))
}

/// One line of the file: where its text starts and ends, and where the
/// next line starts (after its `\n` or `\r\n`).
struct FileLine {
    start: usize,
    end: usize,
    next: usize,
}

fn file_lines(text: &str) -> Vec<FileLine> {
    let mut lines = Vec::new();
    let mut start = 0;
    for piece in text.split_inclusive('\n') {
        let next = start + piece.len();
        let body = piece.strip_suffix('\n').unwrap_or(piece);
        let body = body.strip_suffix('\r').unwrap_or(body);
        lines.push(FileLine {
            start,
            end: start + body.len(),
            next,
        });
        start = next;
    }
    lines
}

/// `text` without spaces at either end, with typographic punctuation as
/// ASCII.
fn plain(text: &str) -> String {
    text.trim()
        .chars()
        .map(haarness_core::patch::ascii_punctuation)
        .collect()
}

fn indentation(text: &str) -> &str {
    &text[..text.len() - text.trim_start_matches([' ', '\t']).len()]
}

/// `(old's, file's)` leading part when every non-blank line pair differs
/// by the same one, `Some(("", ""))` when they agree, `None` when they differ
/// unevenly.
fn shift<'a>(pairs: impl Iterator<Item = (&'a str, &'a str)>) -> Option<(String, String)> {
    let mut seen: Option<(&str, &str)> = None;
    for (file, old) in pairs {
        if file.trim().is_empty() || old.trim().is_empty() {
            continue;
        }
        let (file, old) = (indentation(file), indentation(old));
        let shared = file
            .chars()
            .rev()
            .zip(old.chars().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let pair = (&old[..old.len() - shared], &file[..file.len() - shared]);
        match seen {
            None => seen = Some(pair),
            Some(earlier) if earlier == pair => {}
            Some(_) => return None,
        }
    }
    Some(seen.map_or_else(Default::default, |(old, file)| {
        (old.to_owned(), file.to_owned())
    }))
}

/// Where `old`'s whole lines meet consecutive lines of the file as
/// `reading` compares them (Trailing space, Indentation or Punctuation).
fn line_blocks(
    text: &str,
    lines: &[FileLine],
    old: &str,
    new: &str,
    reading: Reading,
) -> Vec<(Range<usize>, String)> {
    let broken = old.ends_with('\n');
    let wanted: Vec<&str> = old.strip_suffix('\n').unwrap_or(old).split('\n').collect();
    if wanted.len() > lines.len() {
        return Vec::new();
    }
    let same = |file: &str, old: &str| match reading {
        Reading::TrailingSpace => file.trim_end() == old.trim_end(),
        Reading::Indentation => file.trim() == old.trim(),
        _ => plain(file) == plain(old),
    };
    let mut places = Vec::new();
    let mut index = 0;
    while index + wanted.len() <= lines.len() {
        let block = &lines[index..index + wanted.len()];
        let last = &block[block.len() - 1];
        let matches = (!broken || last.next > last.end)
            && block
                .iter()
                .zip(&wanted)
                .all(|(line, old)| same(&text[line.start..line.end], old));
        if !matches {
            index += 1;
            continue;
        }
        let found: Vec<&str> = block
            .iter()
            .map(|line| &text[line.start..line.end])
            .collect();
        // Indentation that differs unevenly says nothing sure about where
        // the new lines go: no place.
        let Some((old_indent, file_indent)) = (match reading {
            Reading::TrailingSpace => Some(Default::default()),
            _ => shift(found.iter().copied().zip(wanted.iter().copied())),
        }) else {
            index += 1;
            continue;
        };
        // A line `new` keeps as `old` has it is the file's own line; the
        // others take the file's indentation.
        let mut own: HashMap<&str, Option<&str>> = HashMap::new();
        for (file, old) in found.iter().zip(&wanted) {
            own.entry(old)
                .and_modify(|seen| {
                    if *seen != Some(*file) {
                        *seen = None;
                    }
                })
                .or_insert(Some(file));
        }
        let ending = if text[block[0].end..block[0].next].starts_with("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let (body, new_broken) = new
            .strip_suffix('\n')
            .map_or((new, false), |body| (body, true));
        let mut replacement = body
            .split('\n')
            .map(|line| match own.get(line) {
                Some(Some(file)) => (*file).to_owned(),
                _ if !line.trim().is_empty() && line.starts_with(old_indent.as_str()) => {
                    format!("{file_indent}{}", &line[old_indent.len()..])
                }
                _ => line.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(ending);
        if new_broken {
            replacement.push_str(ending);
        }
        let end = if broken { last.next } else { last.end };
        places.push((block[0].start..end, replacement));
        index += wanted.len();
    }
    places
}

/// Where `old` is once the blank lines and spaces before and after it are
/// left out, when `new` has the same ones around it (which go too).
fn ends(text: &str, old: &str, new: &str) -> Vec<(Range<usize>, String)> {
    let core = old.trim();
    if core == old || core.is_empty() {
        return Vec::new();
    }
    let before = &old[..old.len() - old.trim_start().len()];
    let after = &old[old.trim_end().len()..];
    let Some(new_core) = new
        .strip_prefix(before)
        .and_then(|rest| rest.strip_suffix(after))
    else {
        return Vec::new();
    };
    let (core, new_core) = super::text::crlf_edit(text, core, new_core);
    // Where old had space before or after its text, the file has space
    // there too, or its start or end: the text is not the end of a longer
    // word or line.
    let spaced = |character: Option<char>| character.is_none_or(char::is_whitespace);
    text.match_indices(core.as_ref())
        .filter(|(at, found)| {
            (before.is_empty() || spaced(text[..*at].chars().next_back()))
                && (after.is_empty() || spaced(text[at + found.len()..].chars().next()))
        })
        .map(|(at, found)| (at..at + found.len(), new_core.clone().into_owned()))
        .collect()
}

/// Where `old` is once the escapes written out in it read as what they
/// stand for: an `old` of one line holding `\n` that the file holds as
/// lines. `new` is read the same way.
fn escapes(text: &str, old: &str, new: &str) -> Vec<(Range<usize>, String)> {
    if old.contains('\n') || new.contains('\n') || !old.contains("\\n") {
        return Vec::new();
    }
    let (Some(old), Some(new)) = (unescaped(old), unescaped(new)) else {
        return Vec::new();
    };
    let (spelled, new) = super::text::crlf_edit(text, &old, &new);
    text.match_indices(spelled.as_ref())
        .map(|(at, found)| (at..at + found.len(), new.clone().into_owned()))
        .collect()
}

/// `text` with `\n`, `\t`, `\r`, `\"`, `\'` and `\\` as the characters they
/// stand for; `None` for a backslash before anything else (code whose
/// backslashes are its own).
fn unescaped(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        out.push(match chars.next()? {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            '"' => '"',
            '\'' => '\'',
            '\\' => '\\',
            _ => return None,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{Reading, find};

    /// `text` with what `find` puts in place of `old`, and the reading.
    fn edited(text: &str, old: &str, new: &str) -> Option<(Reading, String)> {
        let found = find(text, old, new)?;
        let mut out = text.to_owned();
        for (range, replacement) in found.places.iter().rev() {
            out.replace_range(range.clone(), replacement);
        }
        Some((found.reading, out))
    }

    #[test]
    fn spaces_that_end_lines_are_set_aside_and_unchanged_lines_keep_them() {
        let text = "fn a() {  \n    one();\t\n}\n";
        assert_eq!(
            edited(text, "fn a() {\n    one();\n}", "fn a() {\n    two();\n}"),
            Some((Reading::TrailingSpace, "fn a() {  \n    two();\n}\n".into()))
        );
    }

    #[test]
    fn indentation_set_aside_is_given_back_to_the_new_lines() {
        let text = "class A:\n    def run(self):\n        x = 1\n        return x\n";
        assert_eq!(
            edited(
                text,
                "def run(self):\n    x = 1\n    return x\n",
                "def run(self):\n    x = 2\n    y = 3\n    return x\n"
            ),
            Some((
                Reading::Indentation,
                "class A:\n    def run(self):\n        x = 2\n        y = 3\n        return x\n"
                    .into()
            ))
        );
        // Indentation that differs unevenly names no place.
        assert!(find("if a:\n    b()\n", "  if a:\nb()", "  if a:\nc()").is_none());
    }

    #[test]
    fn blank_space_around_old_goes_when_new_has_it_too() {
        assert_eq!(
            edited("a\nlast line", "\nlast line\n", "\nfinal line\n"),
            Some((Reading::Ends, "a\nfinal line".into()))
        );
        // A new without the same space around it says nothing sure.
        assert!(find("a\nlast line", "\nlast line\n", "final line").is_none());
        // Nor is old's text the end of a longer word.
        assert!(find("let xcount = 1;\n", "\n count = 1;", "\n count = 2;").is_none());
    }

    #[test]
    fn typographic_punctuation_meets_its_ascii_spelling() {
        let text = "title = \u{201c}Hello\u{201d}\nnote = \u{2018}draft\u{2019} \u{2014} v1\n";
        assert_eq!(
            edited(
                text,
                "title = \"Hello\"\nnote = 'draft' - v1",
                "title = \"Hello\"\nnote = 'final' - v2"
            ),
            Some((
                Reading::Punctuation,
                "title = \u{201c}Hello\u{201d}\nnote = 'final' - v2\n".into()
            ))
        );
    }

    #[test]
    fn text_escaped_once_too_often_is_read_as_its_characters() {
        let text = "def f():\n    print(\"hi\")\n    return 1\n";
        assert_eq!(
            edited(
                text,
                "    print(\\\"hi\\\")\\n    return 1",
                "    print(\\\"bye\\\")\\n    return 2"
            ),
            Some((
                Reading::Escapes,
                "def f():\n    print(\"bye\")\n    return 2\n".into()
            ))
        );
        // A backslash code keeps for itself is not read so.
        assert!(find(text, "path\\\\n\\d", "x").is_none());
    }

    #[test]
    fn every_place_a_reading_finds_is_given_and_crlf_files_keep_their_breaks() {
        let found = find("x = 1  \r\ny = 2\r\nx = 1\r\n", "x = 1\n", "x = 9\n").unwrap();
        assert_eq!(found.reading, Reading::TrailingSpace);
        assert_eq!(found.places.len(), 2);
        assert_eq!(found.places[0], (0..9, "x = 9\r\n".to_owned()));
    }
}
