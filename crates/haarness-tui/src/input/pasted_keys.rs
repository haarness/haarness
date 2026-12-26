//! Telling a paste from typing where the terminal hands both over as keys.
//! What tells them is speed: a paste's keys come many to the millisecond, a
//! hand's tens of milliseconds apart. Keys that waited behind slow work also
//! come all at once, so a run is measured from the moment the terminal was
//! last known to be quiet, which is before any of it was written.

use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::meta::Queued;

/// Keys that come faster than this, on average, are not typed. The fastest
/// typists, and a held key, stay above 25 ms.
const FASTEST_TYPING: Duration = Duration::from_millis(10);

/// How far behind one of its Enters the rest of a paste can come.
const LONGEST_PAUSE: Duration = Duration::from_millis(50);

/// The keys at the front of the queue that write text, and their releases.
#[derive(Default)]
pub(super) struct Run {
    /// How many events it takes from the queue.
    pub(super) events: usize,
    text: String,
    presses: u32,
    /// The run came after this moment.
    since: Option<Instant>,
    /// When its last press was read.
    last: Option<Instant>,
}

impl Run {
    /// Takes in the event after the run; false when the run ends before it.
    pub(super) fn add(&mut self, entry: &Queued) -> bool {
        let Ok(Event::Key(key)) = &entry.event else {
            return false;
        };
        if key.kind != KeyEventKind::Release {
            let Some(character) = written(key) else {
                return false;
            };
            self.text.push(character);
            self.presses += 1;
            self.since.get_or_insert(entry.since);
            self.last = Some(entry.read_at);
        }
        self.events += 1;
        true
    }

    /// Whether no hand typed it.
    fn is_fast(&self) -> bool {
        let (Some(since), Some(last)) = (self.since, self.last) else {
            return false;
        };
        self.presses > 1 && last.duration_since(since) < FASTEST_TYPING * self.presses
    }

    /// When the run ends in an Enter that came too fast to be typed, until
    /// when more of the paste may follow it. `wrote_at` is when the text key
    /// before the run was read.
    pub(super) fn may_go_on_until(&self, wrote_at: Option<Instant>) -> Option<Instant> {
        let last = self.last.filter(|_| self.text.ends_with('\n'))?;
        let hurried = self.is_fast()
            || self.presses == 1
                && wrote_at.is_some_and(|at| last.duration_since(at) < FASTEST_TYPING * 2);
        hurried.then(|| last + LONGEST_PAUSE)
    }

    /// The text, when the run is a paste an Enter would have cut: it came
    /// too fast to be typed and goes on after a line end. One line, with its
    /// Enter or without, does the same either way.
    pub(super) fn paste(self) -> Option<String> {
        (self.is_fast() && self.text.trim_end_matches('\n').contains('\n')).then_some(self.text)
    }
}

/// Whether the event is a key that writes text.
pub(super) fn writes(event: &io::Result<Event>) -> bool {
    matches!(event, Ok(Event::Key(key)) if key.kind != KeyEventKind::Release && written(key).is_some())
}

/// The character a key writes. The console sends a line feed as Ctrl+Enter,
/// and AltGr as Control with Alt.
fn written(key: &KeyEvent) -> Option<char> {
    const ALT_GR: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::ALT);
    match key.code {
        KeyCode::Char(character)
            if KeyModifiers::SHIFT.contains(key.modifiers) || key.modifiers.contains(ALT_GR) =>
        {
            Some(character)
        }
        KeyCode::Enter if KeyModifiers::CONTROL.contains(key.modifiers) => Some('\n'),
        KeyCode::Tab if key.modifiers.is_empty() => Some('\t'),
        _ => None,
    }
}
