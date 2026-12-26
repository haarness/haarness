//! Option with an arrow from macOS Terminal. Terminal.app, and iTerm2's
//! Terminal.app preset, send Option+Up as Escape followed by the arrow's own
//! sequence, `ESC ESC [ A` (tmux usually re-encodes it as `ESC [1;3A` before
//! the TUI sees it, but not always). crossterm reads that as an Escape press
//! and then `[` and `A` typed, so the key would arm an interrupt, reject a
//! focused approval and type into the prompt. When those keys arrived
//! together, in the same read, they are one Alt key again; so is an Escape
//! typed and followed by an arrow within one read.
//!
//! On Windows the console hands a paste over as the keys that would type it
//! (crossterm has no paste event there), so each of its line ends was an
//! Enter that sent what stood before it. Keys no hand is fast enough for,
//! with an Enter among them, are one paste again ([`super::pasted_keys`]).

use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::io;
use std::pin::pin;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use futures::{FutureExt as _, StreamExt};

use super::pasted_keys;

/// The longest sequence after the doubled Escape: `[1;16A`.
const LONGEST: usize = 6;

/// How many events [`TerminalInput::input_waiting`] reads ahead to look.
const READ_AHEAD: usize = 64;

/// Where events come from: the terminal, or a test's reads.
pub(crate) trait Source {
    /// The next event, waiting for one.
    fn next(&mut self) -> impl Future<Output = Option<io::Result<Event>>>;
    /// An event that came with the last read, already decoded; never waits.
    fn ready(&mut self) -> Option<io::Result<Event>>;
}

impl Source for EventStream {
    fn next(&mut self) -> impl Future<Output = Option<io::Result<Event>>> {
        StreamExt::next(self)
    }

    fn ready(&mut self) -> Option<io::Result<Event>> {
        // Ask first, so a lone Escape never leaves the stream waiting on a
        // waker nobody holds.
        if !crossterm::event::poll(Duration::ZERO).unwrap_or(false) {
            return None;
        }
        StreamExt::next(self).now_or_never().flatten()
    }
}

/// The terminal's events, with an Escape-prefixed key joined into one, each
/// stamped with when it was read: a key that waited behind slow work keeps
/// the moment it came in.
pub(crate) struct TerminalInput<S = EventStream> {
    source: S,
    /// Events already read and decoded, not handed out yet: each with when
    /// it was taken from the terminal and the number of the read that
    /// brought it.
    ready: VecDeque<Queued>,
    /// When the event `next` handed out last was read.
    read_at: Instant,
    /// The read whose decoded events are still coming from the source, if
    /// it was not taken to its end: what the source hands over next came
    /// with it. Once the source has nothing more, the next event is a read
    /// of its own.
    batch: Option<u64>,
    /// How many reads there have been, which numbers them.
    reads: u64,
    /// The last moment the terminal was known to have nothing waiting.
    quiet_at: Instant,
    /// Whether the terminal hands a paste over as the keys that would type
    /// it, as the Windows console does.
    pastes_as_keys: bool,
    /// How many events at the front of `ready` were found to be no paste.
    typed: usize,
    /// When the last key that writes text was read, of those handed out.
    wrote_at: Option<Instant>,
}

/// An event taken from the terminal.
pub(crate) struct Queued {
    pub(crate) event: io::Result<Event>,
    /// It came after this moment, when nothing was waiting.
    pub(crate) since: Instant,
    /// When it was taken. The time is the event's own: a read numbered
    /// earlier can still be handing over events.
    pub(crate) read_at: Instant,
    /// The number of its read, which only tells which events came together.
    read: u64,
}

/// Notes when a wait for the terminal ends, by an event or by being dropped
/// for something else to do: until then nothing was waiting there.
struct Waiting<'a> {
    waited: bool,
    quiet_at: &'a mut Instant,
    batch: &'a mut Option<u64>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.waited {
            *self.quiet_at = Instant::now();
            *self.batch = None;
        }
    }
}

impl TerminalInput {
    pub(crate) fn new() -> Self {
        Self {
            pastes_as_keys: cfg!(windows),
            ..Self::reading(EventStream::new())
        }
    }
}

impl<S: Source> TerminalInput<S> {
    fn reading(source: S) -> Self {
        Self {
            source,
            ready: VecDeque::new(),
            read_at: Instant::now(),
            batch: None,
            reads: 0,
            quiet_at: Instant::now(),
            pastes_as_keys: false,
            typed: 0,
            wrote_at: None,
        }
    }

    /// The number of the read the source is handing over, a new one when
    /// the last was taken to its end.
    fn read_number(&mut self) -> u64 {
        if let Some(read) = self.batch {
            return read;
        }
        self.reads += 1;
        self.batch = Some(self.reads);
        self.reads
    }

    /// Queues `event`, stamped now and with its read.
    fn queue(&mut self, event: io::Result<Event>) {
        let entry = Queued {
            event,
            since: self.quiet_at,
            read_at: Instant::now(),
            read: self.read_number(),
        };
        self.ready.push_back(entry);
    }

    /// Queues an event the source already has; false when it has none.
    fn queue_ready(&mut self) -> bool {
        let Some(event) = self.source.ready() else {
            self.batch = None;
            self.quiet_at = Instant::now();
            return false;
        };
        self.queue(event);
        true
    }

    /// Waits for an event and queues it; false once the terminal is closed.
    /// Cancel safe: an event taken is queued.
    async fn queue_next(&mut self) -> bool {
        let event = {
            let mut waiting = Waiting {
                waited: false,
                quiet_at: &mut self.quiet_at,
                batch: &mut self.batch,
            };
            let mut next = pin!(self.source.next());
            poll_fn(|context| {
                let polled = next.as_mut().poll(context);
                waiting.waited |= polled.is_pending();
                polled
            })
            .await
        };
        let Some(event) = event else {
            return false;
        };
        self.queue(event);
        true
    }

    /// When the event [`Self::next`] handed out last was read.
    pub(crate) const fn read_at(&self) -> Instant {
        self.read_at
    }

    /// Whether a key, a paste or a click is already here, read or not: it
    /// came before now. What the terminal sent is read (and stamped) to
    /// tell; pointer motion, scrolling, focus and resizes do not count.
    pub(crate) fn input_waiting(&mut self) -> bool {
        while self.ready.len() < READ_AHEAD && self.queue_ready() {}
        self.ready.iter().any(|entry| match &entry.event {
            Ok(Event::Key(key)) => key.kind != KeyEventKind::Release,
            Ok(Event::Paste(_)) => true,
            Ok(Event::Mouse(mouse)) => matches!(mouse.kind, MouseEventKind::Down(_)),
            _ => false,
        })
    }

    /// The next event. Cancel safe: what it takes while waiting is queued.
    pub(crate) async fn next(&mut self) -> Option<io::Result<Event>> {
        if self.ready.is_empty() && !self.queue_next().await {
            return None;
        }
        if self.pastes_as_keys
            && let Some(text) = self.take_paste().await
        {
            return Some(Ok(Event::Paste(text)));
        }
        let Queued {
            event,
            read_at,
            read,
            ..
        } = self.ready.pop_front()?;
        self.typed = self.typed.saturating_sub(1);
        self.read_at = read_at;
        if pasted_keys::writes(&event) {
            self.wrote_at = Some(read_at);
        }
        if !escape(&event) {
            return Some(event);
        }
        // Several Option+arrows can come in one read (a held key, bunched
        // SSH packets, a slow frame), so this runs for every Escape, queued
        // or new: what else that read brought tops the queue up.
        while self.ready.len() < LONGEST
            && self.queue_ready()
            && matches!(
                self.ready.back(),
                Some(Queued {
                    event: Ok(Event::Key(_)),
                    ..
                })
            )
        {}
        Some(join(event, read, &mut self.ready))
    }

    /// The paste at the front of the queue, when the keys there are one.
    async fn take_paste(&mut self) -> Option<String> {
        if self.typed > 0 {
            return None;
        }
        let mut run = pasted_keys::Run::default();
        for entry in &self.ready {
            if !run.add(entry) {
                break;
            }
        }
        loop {
            while run.events == self.ready.len()
                && self.queue_ready()
                && self.ready.back().is_some_and(|entry| run.add(entry))
            {}
            // The rest of a paste can be a moment behind one of its Enters.
            let Some(until) = run
                .may_go_on_until(self.wrote_at)
                .filter(|_| run.events == self.ready.len())
            else {
                break;
            };
            match tokio::time::timeout_at(until.into(), self.queue_next()).await {
                Ok(true) => {
                    if let Some(entry) = self.ready.back() {
                        run.add(entry);
                    }
                }
                Ok(false) | Err(_) => break,
            }
        }
        let events = run.events;
        let Some(text) = run.paste() else {
            // Looked at once: they are handed out as the keys they are.
            self.typed = events;
            return None;
        };
        self.read_at = self.ready.drain(..events).next_back()?.read_at;
        self.wrote_at = Some(self.read_at);
        Some(text)
    }
}

fn escape(event: &io::Result<Event>) -> bool {
    matches!(event, Ok(Event::Key(key)) if bare_escape(key))
}

/// `event` as it is, or, when it is an Escape of read `read` and the keys at
/// the front of `ready` that came with it (in the same read) spell a cursor
/// key, that key with Alt, which takes them out of `ready`. An Escape read
/// ahead, before the keys after it were sent, stays an Escape.
fn join(event: io::Result<Event>, read: u64, ready: &mut VecDeque<Queued>) -> io::Result<Event> {
    if !escape(&event) {
        return event;
    }
    let keys = ready
        .iter()
        .map_while(|entry| match &entry.event {
            Ok(Event::Key(key)) if entry.read == read => Some(*key),
            _ => None,
        })
        .collect::<Vec<_>>();
    let Some((key, taken)) = escaped_key(&keys) else {
        return event;
    };
    ready.drain(..taken);
    Ok(Event::Key(key))
}

fn bare_escape(key: &KeyEvent) -> bool {
    key.code == KeyCode::Esc && key.modifiers.is_empty() && key.kind == KeyEventKind::Press
}

/// The Alt key that `keys`, read right after an Escape, spell, and how many of
/// them it takes: `[`, `A` is Alt+Up and `[`, `1`, `;`, `2`, `A` Alt+Shift+Up.
pub(crate) fn escaped_key(keys: &[KeyEvent]) -> Option<(KeyEvent, usize)> {
    let mut sequence = String::new();
    for (index, key) in keys.iter().take(LONGEST).enumerate() {
        let KeyCode::Char(character) = key.code else {
            return None;
        };
        if key.kind != KeyEventKind::Press || !KeyModifiers::SHIFT.contains(key.modifiers) {
            return None;
        }
        sequence.push(character);
        if let Some((code, modifiers)) = decode(&sequence) {
            return Some((
                KeyEvent::new(code, modifiers | KeyModifiers::ALT),
                index + 1,
            ));
        }
    }
    None
}

/// A complete cursor or editing key sequence after its Escape: `[A`,
/// `[1;2A`, `[5~` or `[5;2~`. Not the `OA` form: the TUI never turns on
/// application cursor keys, and Escape then a typed "OH" must stay text.
fn decode(sequence: &str) -> Option<(KeyCode, KeyModifiers)> {
    let letter = |character| match character {
        'A' => Some(KeyCode::Up),
        'B' => Some(KeyCode::Down),
        'C' => Some(KeyCode::Right),
        'D' => Some(KeyCode::Left),
        'H' => Some(KeyCode::Home),
        'F' => Some(KeyCode::End),
        _ => None,
    };
    let rest = sequence.strip_prefix('[')?;
    let last = rest.chars().last()?;
    let body = &rest[..rest.len() - last.len_utf8()];
    let (number, modifier) = body.split_once(';').unwrap_or((body, ""));
    let modifiers = if modifier.is_empty() {
        KeyModifiers::NONE
    } else {
        modifiers(modifier.parse().ok()?)?
    };
    let code = if last == '~' {
        match number {
            "1" => KeyCode::Home,
            "2" => KeyCode::Insert,
            "3" => KeyCode::Delete,
            "4" => KeyCode::End,
            "5" => KeyCode::PageUp,
            "6" => KeyCode::PageDown,
            _ => return None,
        }
    } else {
        // `[A`, or `[1;2A` with its modifier.
        if !(number.is_empty() && modifier.is_empty() || number == "1" && !modifier.is_empty()) {
            return None;
        }
        letter(last)?
    };
    Some((code, modifiers))
}

/// An xterm modifier parameter: one more than the Shift, Alt, Control and
/// Super bits.
fn modifiers(parameter: u8) -> Option<KeyModifiers> {
    let bits = parameter.checked_sub(1).filter(|bits| *bits < 16)?;
    let mut modifiers = KeyModifiers::NONE;
    for (bit, modifier) in [
        (1, KeyModifiers::SHIFT),
        (2, KeyModifiers::ALT),
        (4, KeyModifiers::CONTROL),
        (8, KeyModifiers::SUPER),
    ] {
        if bits & bit != 0 {
            modifiers |= modifier;
        }
    }
    Some(modifiers)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What crossterm makes of the bytes after `ESC ESC`.
    fn typed(text: &str) -> Vec<KeyEvent> {
        text.chars()
            .map(|character| {
                KeyEvent::new(
                    KeyCode::Char(character),
                    if character.is_uppercase() {
                        KeyModifiers::SHIFT
                    } else {
                        KeyModifiers::NONE
                    },
                )
            })
            .collect()
    }

    fn joined(text: &str) -> Option<(KeyCode, KeyModifiers, usize)> {
        escaped_key(&typed(text)).map(|(key, taken)| (key.code, key.modifiers, taken))
    }

    #[test]
    fn terminal_app_option_arrows_are_alt_arrows() {
        let alt = KeyModifiers::ALT;
        assert_eq!(joined("[A"), Some((KeyCode::Up, alt, 2)));
        assert_eq!(joined("[B"), Some((KeyCode::Down, alt, 2)));
        assert_eq!(joined("[C"), Some((KeyCode::Right, alt, 2)));
        assert_eq!(joined("[D"), Some((KeyCode::Left, alt, 2)));
        assert_eq!(joined("[H"), Some((KeyCode::Home, alt, 2)));
        assert_eq!(joined("[F"), Some((KeyCode::End, alt, 2)));
        assert_eq!(joined("[5~"), Some((KeyCode::PageUp, alt, 3)));
        assert_eq!(joined("[6~"), Some((KeyCode::PageDown, alt, 3)));
        assert_eq!(
            joined("[1;2A"),
            Some((KeyCode::Up, alt | KeyModifiers::SHIFT, 5))
        );
        assert_eq!(
            joined("[1;5B"),
            Some((KeyCode::Down, alt | KeyModifiers::CONTROL, 5))
        );
        assert_eq!(
            joined("[5;2~"),
            Some((KeyCode::PageUp, alt | KeyModifiers::SHIFT, 5))
        );
        // Keys typed after the sequence stay keys of their own.
        assert_eq!(joined("[Axyz"), Some((KeyCode::Up, alt, 2)));
    }

    /// What `TerminalInput` hands out when one read brought `events`.
    fn read(events: Vec<KeyEvent>) -> Vec<KeyEvent> {
        let mut ready = events
            .into_iter()
            .map(|key| Queued {
                event: Ok(Event::Key(key)),
                since: Instant::now(),
                read_at: Instant::now(),
                read: 1,
            })
            .collect::<VecDeque<_>>();
        let mut out = Vec::new();
        while let Some(Queued { event, read, .. }) = ready.pop_front() {
            let Ok(Event::Key(key)) = join(event, read, &mut ready) else {
                panic!("not a key");
            };
            out.push(key);
        }
        out
    }

    fn escape() -> KeyEvent {
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
    }

    #[test]
    fn several_option_arrows_in_one_read_are_each_one_key() {
        let option_up = || [vec![escape()], typed("[A")].concat();
        let alt_up = KeyEvent::new(KeyCode::Up, KeyModifiers::ALT);
        assert_eq!(read(option_up()), [alt_up]);
        assert_eq!(read([option_up(), option_up()].concat()), [alt_up, alt_up]);
        assert_eq!(
            read([option_up(), option_up(), option_up()].concat()),
            [alt_up, alt_up, alt_up]
        );
        // Typed text around them stays text.
        assert_eq!(
            read([typed("d"), option_up(), typed("x")].concat()),
            [typed("d"), vec![alt_up], typed("x")].concat()
        );
    }

    #[test]
    fn an_escape_with_text_or_alone_stays_an_escape() {
        assert_eq!(read(vec![escape()]), [escape()]);
        assert_eq!(
            read([vec![escape()], typed("hi")].concat()),
            [vec![escape()], typed("hi")].concat()
        );
        assert_eq!(read(vec![escape(), escape()]), [escape(), escape()]);
        // A lone Escape after a joined key is still a lone Escape.
        assert_eq!(
            read([vec![escape()], typed("[A"), vec![escape()]].concat()),
            [KeyEvent::new(KeyCode::Up, KeyModifiers::ALT), escape()]
        );
    }

    /// A test's terminal: each inner queue is what one read brought.
    struct Reads(VecDeque<VecDeque<KeyEvent>>);

    impl Source for Reads {
        fn next(&mut self) -> impl Future<Output = Option<io::Result<Event>>> {
            while self.0.front().is_some_and(VecDeque::is_empty) {
                self.0.pop_front();
            }
            std::future::ready(self.ready())
        }

        fn ready(&mut self) -> Option<io::Result<Event>> {
            Some(Ok(Event::Key(self.0.front_mut()?.pop_front()?)))
        }
    }

    /// A terminal whose source hands over what was sent since the last look,
    /// as a live terminal does, so a test can send more between reads.
    struct Live(VecDeque<KeyEvent>);

    impl Source for Live {
        fn next(&mut self) -> impl Future<Output = Option<io::Result<Event>>> {
            std::future::ready(self.ready())
        }

        fn ready(&mut self) -> Option<io::Result<Event>> {
            Some(Ok(Event::Key(self.0.pop_front()?)))
        }
    }

    /// An Escape read ahead (by `input_waiting`, at an approval's deadline)
    /// stays an Escape when the arrow keys come in a later read: joined into
    /// Alt+↑ it would send a settling answer that the Escape takes back. Keys
    /// read with it still join.
    #[tokio::test]
    async fn an_escape_read_ahead_never_joins_keys_from_a_later_read() {
        let mut input = TerminalInput::reading(Live(VecDeque::from([escape()])));
        assert!(input.input_waiting());
        input.source.0.extend(typed("[A"));
        let mut out = Vec::new();
        while let Some(Ok(Event::Key(key))) = input.next().await {
            out.push(key);
        }
        assert_eq!(out, [vec![escape()], typed("[A")].concat());

        let mut input = TerminalInput::reading(Live([vec![escape()], typed("[A")].concat().into()));
        assert!(input.input_waiting());
        let Some(Ok(Event::Key(key))) = input.next().await else {
            panic!("no key");
        };
        assert_eq!(key, KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    }

    /// A key is stamped when it is taken from the terminal, not when the read
    /// before it began: the settling window of an approval counts from it.
    #[tokio::test]
    async fn each_key_is_stamped_when_it_is_taken() {
        let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        let mut input = TerminalInput::reading(Live(VecDeque::from([key('a')])));
        let Some(Ok(Event::Key(_))) = input.next().await else {
            panic!("no key");
        };
        let first = input.read_at();
        std::thread::sleep(std::time::Duration::from_millis(20));
        input.source.0.push_back(key('y'));
        let Some(Ok(Event::Key(_))) = input.next().await else {
            panic!("no key");
        };
        assert!(input.read_at() >= first + std::time::Duration::from_millis(20));
    }

    /// Keys waiting count as input that came first, and are still handed
    /// out in order, stamped when they were read.
    #[tokio::test]
    async fn waiting_keys_are_read_ahead_and_handed_out_in_order() {
        let key = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        let mut input = TerminalInput::reading(Reads(VecDeque::from([VecDeque::from([
            key('y'),
            key('e'),
        ])])));
        assert!(input.input_waiting());
        let mut out = Vec::new();
        while let Some(Ok(Event::Key(key))) = input.next().await {
            out.push(key.code);
        }
        assert_eq!(out, [KeyCode::Char('y'), KeyCode::Char('e')]);
        assert!(!input.input_waiting());
    }

    async fn handed_out(reads: Vec<Vec<KeyEvent>>) -> Vec<KeyEvent> {
        let mut input =
            TerminalInput::reading(Reads(reads.into_iter().map(VecDeque::from).collect()));
        let mut out = Vec::new();
        while let Some(Ok(Event::Key(key))) = input.next().await {
            out.push(key);
        }
        out
    }

    #[tokio::test]
    async fn the_reader_joins_queued_escapes_and_never_across_reads() {
        let option_up = || [vec![escape()], typed("[A")].concat();
        let alt_up = KeyEvent::new(KeyCode::Up, KeyModifiers::ALT);
        // Three in one read: the first top-up stops at six events, so the
        // second and third Escapes are joined from the queue.
        assert_eq!(
            handed_out(vec![[option_up(), option_up(), option_up()].concat()]).await,
            [alt_up, alt_up, alt_up]
        );
        // An Escape that ends one read is an Escape, whatever the next brings.
        assert_eq!(
            handed_out(vec![vec![escape()], typed("[A")]).await,
            [vec![escape()], typed("[A")].concat()
        );
        assert_eq!(
            handed_out(vec![option_up(), vec![escape()], typed("x")]).await,
            [vec![alt_up, escape()], typed("x")].concat()
        );
    }

    #[test]
    fn anything_else_after_an_escape_is_left_alone() {
        for text in [
            "", "[", "[1", "[1;", "[x", "x[A", "[2A", "[;3A", "[1;0A", "[9~", "OA", "OH", "OF",
        ] {
            assert_eq!(joined(text), None, "{text:?}");
        }
        // Only plain presses take part: a modified key was typed on purpose.
        let mut keys = typed("[A");
        keys[1].modifiers = KeyModifiers::CONTROL;
        assert_eq!(escaped_key(&keys), None);
        keys = typed("[A");
        keys[0].kind = KeyEventKind::Release;
        assert_eq!(escaped_key(&keys), None);
        keys = typed("[A");
        keys.insert(1, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(escaped_key(&keys), None);
    }

    /// A Windows console: what was written to it so far, and nothing more
    /// until more is written.
    struct Console(tokio::sync::mpsc::UnboundedReceiver<Event>);

    impl Source for Console {
        async fn next(&mut self) -> Option<io::Result<Event>> {
            self.0.recv().await.map(Ok)
        }

        fn ready(&mut self) -> Option<io::Result<Event>> {
            self.0.try_recv().ok().map(Ok)
        }
    }

    type Written = tokio::sync::mpsc::UnboundedSender<Event>;

    fn console() -> (Written, TerminalInput<Console>) {
        let (written, source) = tokio::sync::mpsc::unbounded_channel();
        let input = TerminalInput {
            pastes_as_keys: true,
            ..TerminalInput::reading(Console(source))
        };
        (written, input)
    }

    /// Writes the keys that type `text`, each pressed and let go.
    fn write(to: &Written, text: &str) {
        for character in text.chars() {
            let (code, modifiers) = match character {
                '\n' => (KeyCode::Enter, KeyModifiers::NONE),
                '\t' => (KeyCode::Tab, KeyModifiers::NONE),
                c if c.is_uppercase() => (KeyCode::Char(c), KeyModifiers::SHIFT),
                c => (KeyCode::Char(c), KeyModifiers::NONE),
            };
            for kind in [KeyEventKind::Press, KeyEventKind::Release] {
                to.send(Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
                    .unwrap();
            }
        }
    }

    /// What the prompt makes of the next events, until the terminal has been
    /// silent for a while: text typed as it is, an Enter as `⏎` and a paste
    /// between `«»`.
    async fn prompt(input: &mut TerminalInput<Console>) -> String {
        let mut out = String::new();
        while let Ok(Some(Ok(event))) =
            tokio::time::timeout(Duration::from_millis(200), input.next()).await
        {
            match event {
                Event::Paste(text) => out.extend(["«", &text, "»"]),
                Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Char(character) => out.push(character),
                    KeyCode::Enter => out.push('⏎'),
                    KeyCode::Tab => out.push('⇥'),
                    _ => out.push('?'),
                },
                _ => {}
            }
        }
        out
    }

    /// 46 messages went out in eight seconds, one for each line pasted into
    /// the prompt on Windows.
    #[tokio::test]
    async fn lines_pasted_on_windows_are_one_paste_and_send_nothing() {
        let (written, mut input) = console();
        write(&written, "First line\n\tsecond, indented\n\nLast\n");
        assert_eq!(
            prompt(&mut input).await,
            "«First line\n\tsecond, indented\n\nLast\n»"
        );
        // The next Enter is a person's.
        write(&written, "\n");
        assert_eq!(prompt(&mut input).await, "⏎");
        // Where the terminal sends pastes as pastes, keys stay keys.
        input.pastes_as_keys = false;
        write(&written, "a\nb");
        assert_eq!(prompt(&mut input).await, "a⏎b");
    }

    #[tokio::test]
    async fn a_paste_written_in_pieces_never_sends_at_a_line_end() {
        for pieces in [
            ["One line\n", "and another\nand more"],
            ["One line", "\nand another\nand more"],
            ["One line\nand", " another\nand more"],
        ] {
            let (written, mut input) = console();
            let writing = tokio::spawn(async move {
                for piece in pieces {
                    write(&written, piece);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                written
            });
            let seen = prompt(&mut input).await;
            assert!(!seen.contains('⏎'), "{pieces:?}: {seen}");
            assert_eq!(seen.replace(['«', '»'], ""), pieces.concat());
            drop(writing.await.unwrap());
        }
    }

    /// The loop drops the wait for a key whenever something else comes up:
    /// the paste under way is still whole, and its end still comes.
    #[tokio::test]
    async fn a_paste_survives_waits_that_are_dropped() {
        let (written, mut input) = console();
        write(&written, "One line\nanother\n");
        for _ in 0..3 {
            let dropped = tokio::time::timeout(Duration::from_millis(5), input.next()).await;
            assert!(dropped.is_err(), "more could still come");
        }
        write(&written, "the last");
        assert_eq!(prompt(&mut input).await, "«One line\nanother\nthe last»");
    }

    /// Keys typed while the screen was busy all come at once too, but a hand
    /// had the whole wait to type them.
    #[tokio::test]
    async fn keys_typed_during_a_slow_frame_still_send() {
        let (written, mut input) = console();
        write(&written, "a");
        assert_eq!(prompt(&mut input).await, "a");
        std::thread::sleep(Duration::from_millis(400));
        write(&written, "yes\nno\n");
        assert_eq!(prompt(&mut input).await, "yes⏎no⏎");
    }

    /// One line and an Enter is a message to send, however fast it came: a
    /// dictation tool or a script types so.
    #[tokio::test]
    async fn one_line_and_an_enter_is_sent() {
        let (written, mut input) = console();
        write(&written, "Fix the tests\n");
        assert_eq!(prompt(&mut input).await, "Fix the tests⏎");
    }

    #[tokio::test]
    async fn a_shortcut_ends_a_paste_and_stays_a_key() {
        let (written, mut input) = console();
        write(&written, "One\ntwo");
        written
            .send(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)))
            .unwrap();
        write(&written, "x");
        assert_eq!(prompt(&mut input).await, "«One\ntwo»?x");
    }
}
