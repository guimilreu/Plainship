//! Terminals inside the containers of apps, for the browser. What they show
//! waits here until the browser has it, so a lost connection loses nothing.

use std::{
    collections::HashMap,
    future::pending,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures_util::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    apps::App,
    auth,
    docker::Terminal as Opened,
    error::{Error, Result},
    programs::{Programs, session},
};

const MAX_TERMINALS: usize = 8;
/// What a browser that lost the connection can still get.
const KEPT: usize = 256 * 1024;
/// How much of that can wait for a browser that is slow. The program waits too.
const AHEAD: u64 = 128 * 1024;
const CHUNK: usize = 32 * 1024;
/// Slower than a browser can draw, so that it never falls behind.
const PACE: Duration = Duration::from_millis(12);
const MAX_INPUT: usize = 64 * 1024;
/// How many times someone can type while the program does not read.
const WAITING_INPUTS: usize = 64;
/// How long it can go on without anyone typing.
const IDLE: Duration = Duration::from_secs(30 * 60);
/// How long a browser has to come back. One that closes says so.
const AWAY: Duration = Duration::from_secs(60);
const LOOK: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Size {
    columns: u16,
    rows: u16,
}

#[derive(Deserialize)]
pub struct Input {
    /// Counts from 0, so that nothing is typed twice or out of order.
    number: u64,
    text: String,
}

/// What a browser gets.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Shown {
    /// The text, where it ends, and whether something before it is missing.
    Text {
        text: String,
        #[serde(skip)]
        end: u64,
        restart: bool,
    },
    /// Why there is nothing more.
    Ended { reason: String },
}

#[derive(Clone)]
pub struct Terminals(Arc<Inner>);

struct Inner {
    programs: Programs,
    open: Mutex<HashMap<String, Arc<Terminal>>>,
    slots: Arc<Semaphore>,
}

struct Terminal {
    app_id: i64,
    /// The session of the browser that opened it, which is the only one that
    /// can use it.
    owner: String,
    exec: String,
    screen: watch::Sender<Screen>,
    /// The number of the next input.
    typed: Mutex<u64>,
    input: mpsc::Sender<String>,
    closed: CancellationToken,
}

struct Screen {
    text: String,
    /// Where `text` begins, counting everything that was ever shown.
    start: u64,
    /// Which browser listens. A new one takes the place of the last.
    reader: u64,
    /// How far that one is, or nothing while there is none.
    read: Option<u64>,
    away_since: Instant,
    used_at: Instant,
    ended: Option<String>,
}

impl Screen {
    fn new() -> Self {
        Self {
            text: String::new(),
            start: 0,
            reader: 0,
            read: None,
            away_since: Instant::now(),
            used_at: Instant::now(),
            ended: None,
        }
    }

    fn end(&self) -> u64 {
        self.start + self.text.len() as u64
    }

    fn show(&mut self, text: &str) {
        self.text.push_str(text);
        if self.text.len() > KEPT {
            let cut = self.text.ceil_char_boundary(self.text.len() - KEPT);
            self.text.drain(..cut);
            self.start += cut as u64;
        }
    }

    /// What comes after a position.
    fn after(&self, position: u64) -> Option<Shown> {
        // One from before a restart of the panel says nothing here.
        let known = (self.start..=self.end()).contains(&position);
        let from = if known {
            (position - self.start) as usize
        } else {
            0
        };
        let from = self.text.ceil_char_boundary(from);
        let to = self.text.floor_char_boundary(from + CHUNK);
        (from < to).then(|| Shown::Text {
            text: self.text[from..to].to_owned(),
            end: self.start + to as u64,
            restart: !known,
        })
    }
}

impl Terminals {
    pub fn new(programs: Programs) -> Self {
        Self(Arc::new(Inner {
            programs,
            open: Mutex::default(),
            slots: Arc::new(Semaphore::new(MAX_TERMINALS)),
        }))
    }

    /// Opens one, which ends at the latest when `over` does.
    pub async fn open(
        &self,
        app: &App,
        owner: &str,
        size: Size,
        over: impl Future<Output = ()> + Send + 'static,
    ) -> Result<String> {
        size.validate()?;
        let slot = self.0.slots.clone().try_acquire_owned().map_err(|_| {
            Error::Conflict(format!(
                "There are {MAX_TERMINALS} terminals open already. Close one first."
            ))
        })?;
        let programs = &self.0.programs;
        let container = programs.container(app).await?;
        let shell = programs.shell(&container).await?;
        let id = session()?;
        let env = vec![Programs::mark(&id), "TERM=xterm-256color".to_owned()];
        let engine = &programs.engine;
        let opened = engine
            .open_terminal(&container, &[&shell], env, (size.columns, size.rows))
            .await?;
        let (input, typed) = mpsc::channel(WAITING_INPUTS);
        let terminal = Arc::new(Terminal {
            app_id: app.id,
            owner: owner.to_owned(),
            exec: opened.exec.clone(),
            screen: watch::Sender::new(Screen::new()),
            typed: Mutex::new(0),
            input,
            closed: CancellationToken::new(),
        });
        let mut open = self.0.open.lock().unwrap();
        open.insert(id.clone(), terminal.clone());
        drop(open);
        let session = Session {
            id: id.clone(),
            app: app.name.clone(),
            container,
            terminal,
            slot,
        };
        let terminals = self.clone();
        tokio::spawn(async move { terminals.follow(session, opened, typed, over).await });
        Ok(id)
    }

    /// Stays with a terminal until it ends, for whichever reason.
    async fn follow(
        &self,
        session: Session,
        opened: Opened,
        typed: mpsc::Receiver<String>,
        over: impl Future<Output = ()>,
    ) {
        let Session {
            id,
            app,
            container,
            terminal,
            slot,
        } = session;
        let reason = tokio::select! {
            () = show(opened.output, &terminal.screen) => {
                let engine = &self.0.programs.engine;
                // It takes a moment to stop after its programs did.
                sleep(Duration::from_millis(300)).await;
                match engine.container(&container).await {
                    Ok(Some(container)) if container.running => "The shell ended.".to_owned(),
                    _ => format!("{app} stopped or was updated."),
                }
            }
            () = write(opened.input, typed) => "The shell ended.".to_owned(),
            () = over => "You signed out, or Plainship stopped.".to_owned(),
            () = terminal.closed.cancelled() => "It was closed.".to_owned(),
            reason = unused(&terminal.screen) => reason.to_owned(),
        };
        self.0.open.lock().unwrap().remove(&id);
        terminal
            .screen
            .send_modify(|screen| screen.ended = Some(reason));
        self.0.programs.end(&container, &id).await;
        drop(slot);
    }

    /// Another person does not even learn that it exists.
    fn find(&self, app: &App, owner: &str, id: &str) -> Result<Arc<Terminal>> {
        let found = self.0.open.lock().unwrap().get(id).cloned();
        found
            .filter(|found| found.app_id == app.id && auth::same(&found.owner, owner))
            .ok_or_else(|| Error::NotFound("This terminal ended.".into()))
    }

    /// Everything after a position, and then what comes, until it ends.
    pub fn listen(
        &self,
        app: &App,
        owner: &str,
        id: &str,
        after: u64,
    ) -> Result<impl Stream<Item = Shown> + Send + use<>> {
        let terminal = self.find(app, owner, id)?;
        let mut number = 0;
        terminal.screen.send_modify(|screen| {
            screen.reader += 1;
            screen.read = Some(after);
            number = screen.reader;
        });
        let reader = Reader {
            screen: terminal.screen.subscribe(),
            terminal,
            number,
        };
        Ok(stream::unfold(Some((reader, after)), async |state| {
            let (mut reader, position) = state?;
            let number = reader.number;
            let changed = reader.screen.wait_for(|screen| {
                screen.reader != number || screen.end() != position || screen.ended.is_some()
            });
            let (shown, ended) = {
                let screen = changed.await.ok()?;
                if screen.reader != number {
                    return None;
                }
                (screen.after(position), screen.ended.clone())
            };
            match shown {
                Some(Shown::Text { end, .. }) => {
                    let read = |screen: &mut Screen| {
                        if screen.reader == number {
                            screen.read = Some(end);
                        }
                    };
                    reader.terminal.screen.send_modify(read);
                    sleep(PACE).await;
                    Some((shown?, Some((reader, end))))
                }
                _ => {
                    // Nothing new, after a position that is not known here.
                    let Some(reason) = ended else {
                        let end = reader.terminal.screen.borrow().end();
                        let nothing = Shown::Text {
                            text: String::new(),
                            end,
                            restart: true,
                        };
                        return Some((nothing, Some((reader, end))));
                    };
                    Some((Shown::Ended { reason }, None))
                }
            }
        }))
    }

    pub fn write(&self, app: &App, owner: &str, id: &str, input: Input) -> Result<()> {
        if input.text.len() > MAX_INPUT {
            return Err(Error::Invalid("That is too much text at once.".into()));
        }
        let terminal = self.find(app, owner, id)?;
        let mut next = terminal.typed.lock().unwrap();
        if input.number < *next {
            // The browser did not hear that it had arrived.
            return Ok(());
        }
        if input.number > *next {
            return Err(Error::Conflict(
                "Something that was typed before did not arrive.".into(),
            ));
        }
        terminal.input.try_send(input.text).map_err(|_| {
            Error::Conflict("The program is not reading what you type. Try again.".into())
        })?;
        *next += 1;
        let used = |screen: &mut Screen| screen.used_at = Instant::now();
        terminal.screen.send_modify(used);
        Ok(())
    }

    pub async fn resize(&self, app: &App, owner: &str, id: &str, size: Size) -> Result<()> {
        size.validate()?;
        let terminal = self.find(app, owner, id)?;
        let engine = &self.0.programs.engine;
        engine
            .resize_terminal(&terminal.exec, (size.columns, size.rows))
            .await
    }

    pub fn end(&self, app: &App, owner: &str, id: &str) -> Result<()> {
        self.find(app, owner, id)?.closed.cancel();
        Ok(())
    }

    /// Waits until every program ended, once `over` said so for all of them.
    pub async fn close(&self) {
        let all = self.0.slots.acquire_many(MAX_TERMINALS as u32);
        let _ = timeout(CLOSE_TIMEOUT, all).await;
    }
}

struct Session {
    id: String,
    app: String,
    container: String,
    terminal: Arc<Terminal>,
    slot: OwnedSemaphorePermit,
}

/// Someone who looks at a terminal, until it is dropped.
struct Reader {
    terminal: Arc<Terminal>,
    screen: watch::Receiver<Screen>,
    number: u64,
}

impl Drop for Reader {
    fn drop(&mut self) {
        let leave = |screen: &mut Screen| {
            if screen.reader == self.number {
                screen.read = None;
                screen.away_since = Instant::now();
            }
        };
        self.terminal.screen.send_modify(leave);
    }
}

impl Size {
    fn validate(self) -> Result<()> {
        if (1..=1000).contains(&self.columns) && (1..=1000).contains(&self.rows) {
            Ok(())
        } else {
            Err(Error::Invalid("A terminal cannot have that size.".into()))
        }
    }
}

/// Keeps what a program prints, until it ends.
async fn show(
    mut output: Pin<Box<dyn Stream<Item = Result<axum::body::Bytes>> + Send>>,
    screen: &watch::Sender<Screen>,
) {
    let mut screens = screen.subscribe();
    let mut letters = Letters::default();
    while let Some(Ok(bytes)) = output.next().await {
        let text = letters.read(&bytes);
        screen.send_modify(|screen| screen.show(&text));
        // Without anyone there, it goes on, and only the end is kept.
        let has_room = |screen: &Screen| {
            screen
                .read
                .is_none_or(|read| screen.end().saturating_sub(read) < AHEAD)
        };
        let _ = screens.wait_for(has_room).await;
    }
}

async fn write(mut input: Pin<Box<dyn AsyncWrite + Send>>, mut typed: mpsc::Receiver<String>) {
    while let Some(text) = typed.recv().await {
        let written = async {
            input.write_all(text.as_bytes()).await?;
            input.flush().await
        };
        if written.await.is_err() {
            break;
        }
    }
    // The output says better how it ended.
    pending().await
}

async fn unused(screen: &watch::Sender<Screen>) -> &'static str {
    loop {
        sleep(LOOK).await;
        let screen = screen.borrow();
        if screen.used_at.elapsed() >= IDLE {
            return "Nobody typed anything for 30 minutes.";
        }
        if screen.read.is_none() && screen.away_since.elapsed() >= AWAY {
            return "The browser went away.";
        }
    }
}

/// Turns bytes into text, when a letter can arrive in two halves.
#[derive(Default)]
struct Letters(Vec<u8>);

impl Letters {
    fn read(&mut self, bytes: &[u8]) -> String {
        self.0.extend(bytes);
        let mut text = String::new();
        let mut unfinished = Vec::new();
        let mut chunks = self.0.utf8_chunks().peekable();
        while let Some(chunk) = chunks.next() {
            text.push_str(chunk.valid());
            let invalid = chunk.invalid();
            if chunks.peek().is_none() && could_go_on(invalid) {
                unfinished = invalid.to_vec();
            } else if !invalid.is_empty() {
                text.push(char::REPLACEMENT_CHARACTER);
            }
        }
        drop(chunks);
        self.0 = unfinished;
        text
    }
}

fn could_go_on(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_err_and(|err| err.error_len().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_that_arrive_in_pieces_are_whole() {
        let text = "olá 🚀 fim";
        for size in 1..5 {
            let mut letters = Letters::default();
            let read: String = text
                .as_bytes()
                .chunks(size)
                .map(|chunk| letters.read(chunk))
                .collect();
            assert_eq!(read, text, "in pieces of {size}");
        }
        let mut letters = Letters::default();
        assert_eq!(letters.read(b"a\xffb\xc3"), "a\u{fffd}b");
        assert_eq!(letters.read(b"c"), "\u{fffd}c");
    }

    #[test]
    fn a_browser_gets_what_it_missed() {
        let mut screen = Screen::new();
        screen.show("hello");
        let shown = |screen: &Screen, after| match screen.after(after) {
            Some(Shown::Text { text, end, restart }) => Some((text, end, restart)),
            _ => None,
        };
        assert_eq!(shown(&screen, 0), Some(("hello".into(), 5, false)));
        assert_eq!(shown(&screen, 3), Some(("lo".into(), 5, false)));
        assert_eq!(shown(&screen, 5), None);
        assert_eq!(shown(&screen, 900), Some(("hello".into(), 5, true)));

        for _ in 0..KEPT {
            screen.show("é");
        }
        assert!(screen.text.len() <= KEPT);
        assert_eq!(screen.end(), 5 + 2 * KEPT as u64);
        let (text, end, restart) = shown(&screen, 5).unwrap();
        assert!(restart && text.starts_with('é') && text.len() <= CHUNK);
        let (_, next, restart) = shown(&screen, end).unwrap();
        assert!(!restart && next > end);
    }
}
