//! Telegram's live side: the bot's state in memory, its background threads
//! (a poller that long-polls `getUpdates`, a sender that empties the queue in
//! order, a worker that carries out the taps), the work behind the Settings
//! commands, and the phone's answers to a parked ticket (spec §8).
//!
//! Limits and rules:
//! - The threads only loop, wait and call the steps of [`Core`]
//!   (`poll_step`, `send_step`, `run_tap`); every decision is in a step,
//!   tested against a fake `Tg`, fake [`Hooks`] and a fake [`PhoneDeps`],
//!   without an `AppHandle`.
//! - No lock is held across a network call: a step copies what the call needs
//!   out of the state, drops the lock, calls, then takes the lock again to act
//!   on the answer. `Core::inner` and the app's `Db` are never held together.
//!   `Core::writes` orders the stored writes (pairing, Connect, the alerts
//!   switch, an alert's row and its message id) against Disconnect, which
//!   clears the list of sent alerts under it; it is taken before `Db`, never
//!   while `inner` is held, and never across a Keychain call. `Core::keys` is
//!   taken only around one Keychain call and its epoch check (Connect and
//!   Disconnect write the Keychain only while they are the latest account
//!   change). `Core::work` (the worker's channel) is a leaf. No lock of this
//!   module is taken under `OrchState`. The Keychain is read at launch on a
//!   thread of its own, never on the main thread.
//! - A panic in a message's or a tap's handler is caught; the batch goes on.
//! - A thread carries a [`Ticket`] (its generation and its own id). It ends
//!   when the state's generation differs or quit is set; a thread of an old
//!   generation records no trouble and acts on nothing it read. At most one
//!   poller and one sender of the current generation hold a slot. A tap, a
//!   note offer and an answer's line keep the generation they were read
//!   under and are dropped under another.
//! - Every wait is a condvar wait of at most 250 ms that checks the generation
//!   and quit. Threads are never joined: a poller inside its 25-second call at
//!   quit or at Disconnect ends by itself when the call returns.
//! - The token lives in the Keychain and, once read, in memory only. It is in
//!   no view, event, log line or error. `alert` and `say` only push to the
//!   bounded queue (`alert` writes its row, one short local write first), so
//!   Telegram never blocks a run.
//! - The phone can do three things: ask (a read-only chat turn, [`on_ask`]),
//!   answer a parked ticket with what its notice offers, and start a stopped
//!   run again; the last two only through `answer_run::answer` and
//!   `start_again`, called on the worker thread (never the poller's, never a
//!   run's). A tap names a row of the list of sent alerts and a fixed code;
//!   everything else about an answer (the engine, the path) comes from the
//!   stored notice. Text reaches a ticket only as a note, after a confirming
//!   tap. An answer's lines reach the phone by one path, `answer_result`.
//!   An answer from either side that settles a notice removes its alert's
//!   buttons (`settled`). Both only hand the work to the worker (the
//!   generation read under `inner`, then `work`), in order: a run's thread
//!   calls them (`answer_run::told_after_take`), so neither touches `Db`,
//!   Telegram or a wait there; the worker looks the alert's row up and acts
//!   only while that generation is live.
//! - A refused Start's line ("… is Ready, but the run did not start: …")
//!   told to the phone carries one button, "Try again" (`TapCode::Pump`, the
//!   reference of the answered notice's alert row, so `db.rs` keeps one row
//!   per alert). Its tap passes the same gate as an alert's and, on the
//!   worker, calls `answer_run::retry_start` (the pump for that project): no
//!   new power, the Start of an accepted answer is tried again. The line's
//!   button goes when it is tapped, or when a `settled` finds the answer no
//!   longer waiting (a run took it); the lines' message ids are in memory
//!   only (`start_lines`), so after a restart a button stays until tapped.
//! - Production construction (`RealTg`, the Keychain, `Db`, the clock) is in
//!   one place: [`TgState::new`], `stored`, `AppHooks`, `AppPhone` and the
//!   commands below.

use crate::answer_run::{Again, Outcome, Retry};
use crate::answers::Kind as AnswerKind;
use crate::chat_prompt::ProjectStatus;
use crate::chat_store::{self, Message};
use crate::chat_turn::{self, Ended};
use crate::db::{self, AlertRow, Db};
use crate::secrets;
use crate::telegram::{
    self, Ask, Outgoing, Pairing, Pick, PollNext, Read, SendNext, TapCode, Waiting, BACKOFF_FIRST, CODE_TTL_SECS,
    LINE_BLOCKED, LINE_LINKED, LINE_TOKEN, LINE_TRYING, POLL_SECS, SEND_GAP_SECS, SERVER_TRIES,
};
use crate::telegram_api::{Found, OutText, RealTg, Tg, TgError, Update};
use crate::timeline::{self, Notification};
use serde::Serialize;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

pub const TG_EVENT: &str = "telegram-state";

/// The longest single wait: quit and Disconnect are seen within this.
const SLICE: Duration = Duration::from_millis(250);

const K_BOT: &str = "telegram_bot";
const K_CHAT: &str = "telegram_chat_id";
const K_USER: &str = "telegram_user_id";
const K_FIRST: &str = "telegram_first_name";
const K_USERNAME: &str = "telegram_username";
const K_ALERTS: &str = "telegram_alerts";
const KEYS: [&str; 6] = [K_BOT, K_CHAT, K_USER, K_FIRST, K_USERNAME, K_ALERTS];
const PLATFORM: &str = "telegram";
const FIELD: &str = "token";

const PAIRED_LINE: &str = "Paired with Mezkaa. Send status, or ask a question.";
const TEST_LINE: &str = "Test message from Mezkaa.";
const NOT_TEXT_LINE: &str = "I can only read text for now.";
const STALE_LINE: &str = "Mezkaa was not running when you sent that. Send it again.";
const BAD_PASTE: &str = "Telegram did not accept this token";
const NO_REACH: &str = "Could not reach Telegram";
const SAFE_LINE: &str = "Safe: Telegram found no link in it.";
const PAIR_FIRST: &str = "Pair with Telegram first";
const CONNECT_FIRST: &str = "Connect a bot first";
const DISCONNECT_FIRST: &str = "Already paired. Disconnect first to pair again.";
const DEV_ONLY: &str = "The link-safety sample is only in a development build";
const STARTING: &str = "Telegram is still starting. Try again in a moment.";
const LINE_KEYCHAIN: &str = "Could not read the bot token from the Keychain. Restart Mezkaa, or connect again.";
const LINE_UNSAVED: &str = "Paired, but the pairing could not be saved. It will be lost when Mezkaa closes.";
const EXPIRED_LINE: &str = "That offer has expired. Reply to the alert again.";
/// How long a note offer stays open, and how many are remembered.
const OFFER_SECS: i64 = 3600;
const OFFERS_MAX: usize = 20;
/// How many answers from the phone remember the generation their tap was read under.
const TOLD_MAX: usize = 200;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The bot token in memory. Its `Debug` never prints it.
#[derive(Clone)]
pub(crate) struct Token(String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(…)")
    }
}

/// Which kind of call a trouble line belongs to: a poll or a send that works
/// clears its own kind; a `Lasting` line (a dead token, a linked alert) stays
/// until a newer line replaces it or Connect/Disconnect clears it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Poll,
    Send,
    Lasting,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Trouble {
    pub(crate) kind: Kind,
    pub(crate) text: &'static str,
}

/// What a thread carries: the generation it started under and its own id, so
/// an ending thread frees only its own slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ticket {
    pub(crate) gen: u64,
    id: u64,
}

/// What the app's settings hold between launches, read once by `stored`
/// (the token is read from the Keychain afterwards, off the main thread).
pub(crate) struct Stored {
    pub(crate) bot: Option<String>,
    pub(crate) pairing: Option<Pairing>,
    pub(crate) alerts: bool,
}

/// Where the bot token stands. Only `Ready` lets a thread run; `Loading` (the
/// Keychain is being read at launch) still lets alerts wait in the queue.
#[derive(Debug, Clone)]
pub(crate) enum Key {
    Absent,
    Loading,
    Ready(Token),
    /// The Keychain answered with an error: the pairing stays, nothing runs.
    Unreadable,
    /// Telegram answered 401: nothing runs or queues until Connect.
    Refused,
}

pub(crate) struct Inner {
    gen: u64,
    quit: bool,
    key: Key,
    bot: Option<String>,
    pairing: Option<Pairing>,
    alerts: bool,
    waiting: Option<Waiting>,
    trouble: Option<Trouble>,
    /// "Sending is stopped": the user blocked the bot.
    stopped: bool,
    queue: telegram::Queue,
    offset: Option<i64>,
    poller: Option<Ticket>,
    sender: Option<Ticket>,
    next_id: u64,
    /// The head message's position and how many server refusals (5xx) it got.
    server_fails: Option<(u64, u32)>,
    /// Moves at each Connect and Disconnect only (not at a 401): the Keychain
    /// is written only by the latest of them.
    epoch: u64,
    /// The note offers waiting for a tap, oldest first (at most 20, each for
    /// an hour); gone at Connect, Disconnect and quit.
    offers: VecDeque<Offer>,
    /// The notices answered from the phone in this process, with the
    /// generation the tap was read under: a later line goes out only under it.
    told: VecDeque<(String, u64)>,
    /// The notices whose alert's buttons this process removed (at most 200),
    /// so a notice told twice is cleared once; gone at Connect and Disconnect.
    cleared: VecDeque<String>,
    /// The refused Starts' lines queued with "Try again" (at most 200), their
    /// message ids once sent; gone at Connect and Disconnect.
    start_lines: VecDeque<StartLine>,
}

/// A refused Start's line queued with "Try again": the alert row its button
/// refers to, and the line's message id once Telegram has answered the send.
#[derive(Debug, Clone)]
struct StartLine {
    row: AlertRow,
    message_id: Option<i64>,
}

/// A text reply to a parked alert, offered as a note and waiting for a tap.
#[derive(Debug, Clone)]
struct Offer {
    r: String,
    text: String,
    row: AlertRow,
    at: i64,
    gen: u64,
}

/// A tap of the paired account, read by the poller under generation `gen`
/// at `now`, carried out by the worker thread. `row` is its alert's row
/// (`None` for a note offer's buttons, whose reference is in memory).
pub(crate) struct TapWork {
    gen: u64,
    r: String,
    code: TapCode,
    /// The message the tapped buttons are on.
    message_id: Option<i64>,
    row: Option<AlertRow>,
    now: i64,
    phone: Arc<dyn PhoneDeps + Send + Sync>,
}

/// A notice answered (from the app or the phone) whose alert may still show
/// buttons: the worker removes them once the notice is settled.
pub(crate) struct SettleWork {
    gen: u64,
    group_id: i64,
    notice_id: String,
    phone: Arc<dyn PhoneDeps + Send + Sync>,
}

/// A line of an answer from Telegram (`answer_result`), handed over under
/// generation `gen`: the worker looks up the notice's alert and queues the
/// line as a reply to it, only while `gen` is still the current one.
pub(crate) struct LineWork {
    gen: u64,
    group_id: i64,
    notice_id: String,
    line: String,
    /// The line offers "Try again" (a refused Start's, `answer_run::to_phone`).
    retry: bool,
    phone: Arc<dyn PhoneDeps + Send + Sync>,
}

/// What the worker thread is handed, in order.
enum Work {
    Tap(Box<TapWork>),
    Settle(Box<SettleWork>),
    Line(Box<LineWork>),
    #[cfg(test)]
    Flush(mpsc::Sender<()>),
}

impl Inner {
    fn live(&self, gen: u64) -> bool {
        !self.quit && self.gen == gen
    }

    fn token(&self) -> Option<&Token> {
        match &self.key {
            Key::Ready(t) => Some(t),
            _ => None,
        }
    }

    fn polls(&self, now: i64) -> bool {
        self.token().is_some() && (self.pairing.is_some() || self.waiting.as_ref().is_some_and(|w| now < w.expires_at))
    }

    fn sends(&self) -> bool {
        self.token().is_some() && self.pairing.is_some()
    }

    fn ticket(&mut self) -> Ticket {
        self.next_id += 1;
        Ticket { gen: self.gen, id: self.next_id }
    }

    /// Ends every thread of the current generation.
    fn end_threads(&mut self) {
        self.gen += 1;
    }

    /// The newest line wins; true when what Settings shows changed.
    fn set_trouble(&mut self, kind: Kind, text: &'static str) -> bool {
        let t = Some(Trouble { kind, text });
        let changed = self.trouble != t;
        self.trouble = t;
        changed
    }

    fn clear_trouble(&mut self, kind: Kind) -> bool {
        if self.trouble.is_some_and(|t| t.kind == kind) {
            self.trouble = None;
            return true;
        }
        false
    }

    /// Queues `o` when there is a pairing, a token that is or may be usable,
    /// and sending is not stopped.
    fn push(&mut self, o: Outgoing) -> bool {
        if !self.can_push() {
            return false;
        }
        self.queue.push(o);
        true
    }

    fn can_push(&self) -> bool {
        let usable = matches!(self.key, Key::Loading | Key::Ready(_));
        !self.quit && usable && self.pairing.is_some() && !self.stopped
    }

    fn push_say(&mut self, m: OutText) -> bool {
        self.push(Outgoing { msg: m, is_alert: false, allowed_url: None, late: None })
    }

    /// The state a refused send leaves, from the sender or the test message.
    fn blocked(&mut self) -> bool {
        self.queue.clear();
        self.stopped = true;
        self.set_trouble(Kind::Send, LINE_BLOCKED)
    }

    /// Telegram answered 401: both threads end, the queue goes, and nothing
    /// queues until the next Connect.
    fn bad_token(&mut self) -> bool {
        self.end_threads();
        self.key = Key::Refused;
        self.queue.clear();
        self.set_trouble(Kind::Lasting, LINE_TOKEN)
    }

    /// Whether nothing is left for a `settle` of `notice_id` here: its
    /// alert's buttons were removed and none of its lines offers "Try again".
    fn settled_here(&self, notice_id: &str) -> bool {
        self.cleared.iter().any(|n| n == notice_id) && !self.start_lines.iter().any(|l| l.row.notice_id == notice_id)
    }

    #[cfg(test)]
    fn queue_texts(&self) -> Vec<String> {
        self.queue.texts()
    }
}

impl Default for Inner {
    fn default() -> Inner {
        Inner {
            gen: 0,
            quit: false,
            key: Key::Absent,
            bot: None,
            pairing: None,
            alerts: true,
            waiting: None,
            trouble: None,
            stopped: false,
            queue: telegram::Queue::new(),
            offset: None,
            poller: None,
            sender: None,
            next_id: 0,
            server_fails: None,
            epoch: 0,
            offers: VecDeque::new(),
            told: VecDeque::new(),
            cleared: VecDeque::new(),
            start_lines: VecDeque::new(),
        }
    }
}

/// What a step hands to the app: the clock, the stored pairing, an ask, and
/// "what Settings shows changed". Called with no lock of `Core` held.
pub(crate) trait Hooks {
    fn now(&self) -> i64;
    /// The clock in milliseconds, for an alert's lateness.
    fn now_ms(&self) -> u64;
    /// Stores the new pairing (and starts the sender); `Err` when the stored
    /// write failed.
    fn paired(&self, t: Ticket, p: &Pairing) -> Result<(), String>;
    /// The paired user asked `a`, read by a poller of generation `gen`.
    fn ask(&self, gen: u64, a: Ask);
    fn changed(&self);
    /// The app's side of a tap or a reply read under generation `gen`.
    fn phone(&self, gen: u64) -> Arc<dyn PhoneDeps + Send + Sync>;
    /// A fresh random reference (a note offer's); `None` when none can be made.
    fn new_ref(&self) -> Option<String>;
    /// The alert with reference `r`, sent under generation `gen`, is message `message_id`.
    fn alert_sent(&self, gen: u64, r: &str, message_id: i64);
}

/// What a poll read from the paired account, handled in order once the lock
/// is dropped.
enum Incoming {
    Ask(Ask),
    Reply { message_id: i64, text: String },
    Tap { tap_id: String, r: String, code: TapCode, message_id: Option<i64> },
}

pub(crate) enum PollBegin {
    Call(Token, Option<i64>),
    /// The poller has no reason to run; `emit` when a waiting code expired.
    End { emit: bool },
}

pub(crate) enum SendBegin {
    Send { token: Token, chat: i64, head: u64, out: Box<Outgoing> },
    Idle,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SendStep {
    /// Nothing to send: wait on the queue's condvar.
    Idle,
    /// Wait this many seconds, then go on.
    Wait(u64),
    End,
}

pub(crate) struct Core {
    tg: Arc<dyn Tg>,
    inner: Mutex<Inner>,
    cv: Condvar,
    writes: Mutex<()>,
    /// Taken only around one Keychain call and its epoch check.
    keys: Mutex<()>,
    /// The worker thread's channel, once it runs; a leaf lock.
    work: Mutex<Option<mpsc::Sender<Work>>>,
}

impl Core {
    pub(crate) fn new(tg: Arc<dyn Tg>) -> Core {
        Core {
            tg,
            inner: Mutex::new(Inner::default()),
            cv: Condvar::new(),
            writes: Mutex::new(()),
            keys: Mutex::new(()),
            work: Mutex::new(None),
        }
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    /// Launch, first half (the app's settings only): a stored bot waits for
    /// its token, so the pairing is in memory and alerts can queue meanwhile.
    /// Returns the generation the Keychain's answer belongs to.
    pub(crate) fn begin_launch(&self, s: Stored) -> u64 {
        let mut g = self.lock();
        g.alerts = s.alerts;
        if s.bot.is_some() {
            g.key = Key::Loading;
            g.bot = s.bot;
            g.pairing = s.pairing;
        } else {
            g.key = Key::Absent;
            g.bot = None;
            g.pairing = None;
        }
        g.gen
    }

    /// Launch, second half: the Keychain's answer. No entry is the "none"
    /// state; an error keeps the pairing, starts nothing and says so. Ignored
    /// when Connect or Disconnect came first (the generation moved).
    pub(crate) fn finish_launch(&self, gen: u64, key: Result<Option<String>, String>) {
        let mut g = self.lock();
        if g.gen != gen || !matches!(g.key, Key::Loading) {
            return;
        }
        match key {
            Ok(Some(t)) => g.key = Key::Ready(Token(t)),
            Ok(None) => {
                g.key = Key::Absent;
                g.bot = None;
                g.pairing = None;
                g.queue.clear();
            }
            Err(_) => {
                g.key = Key::Unreadable;
                g.queue.clear();
                g.set_trouble(Kind::Lasting, LINE_KEYCHAIN);
            }
        }
    }

    pub(crate) fn view(&self, now: i64) -> TgView {
        view_of(&self.lock(), now)
    }

    pub(crate) fn say(&self, m: OutText) {
        let pushed = self.lock().push_say(m);
        if pushed {
            self.cv.notify_all();
        }
    }

    /// An alert as it is, with no row (the tests' shortcut; the app queues
    /// through `alert_with`).
    #[cfg(test)]
    pub(crate) fn alert(&self, o: Outgoing) {
        let pushed = {
            let mut g = self.lock();
            g.alerts && g.push(o)
        };
        if pushed {
            self.cv.notify_all();
        }
    }

    pub(crate) fn set_alerts(&self, on: bool) {
        self.lock().alerts = on;
    }

    #[cfg(test)]
    pub(crate) fn set_waiting(&self, w: Waiting) {
        self.lock().waiting = Some(w);
    }

    /// Replaces the waiting code: needs a token and no pairing.
    fn new_code(&self, w: Waiting) -> Result<(), String> {
        let mut g = self.lock();
        if g.token().is_none() {
            return Err(CONNECT_FIRST.into());
        }
        if g.pairing.is_some() {
            return Err(DISCONNECT_FIRST.into());
        }
        g.waiting = Some(w);
        Ok(())
    }

    /// A new bot: every old thread ends and everything of the old one goes.
    /// Returns the new epoch.
    fn connected(&self, token: String, bot: String, w: Waiting) -> u64 {
        let epoch = {
            let mut g = self.lock();
            g.end_threads();
            g.epoch += 1;
            g.key = Key::Ready(Token(token));
            g.bot = Some(bot);
            g.pairing = None;
            g.waiting = Some(w);
            g.trouble = None;
            g.stopped = false;
            g.queue.clear();
            g.offset = None;
            g.offers.clear();
            g.told.clear();
            g.cleared.clear();
            g.start_lines.clear();
            g.epoch
        };
        self.cv.notify_all();
        epoch
    }

    /// Disconnect, in memory: both threads end and nothing of the bot stays.
    /// Returns the new epoch.
    pub(crate) fn forget(&self) -> u64 {
        let epoch = {
            let mut g = self.lock();
            g.end_threads();
            let (gen, next_id, quit, epoch) = (g.gen, g.next_id, g.quit, g.epoch + 1);
            *g = Inner { gen, next_id, quit, epoch, ..Inner::default() };
            epoch
        };
        self.cv.notify_all();
        epoch
    }

    /// Runs `f` (one Keychain call) only while `epoch` is the latest account
    /// change. The check and the call sit under `keys` together, so of a
    /// Connect and a Disconnect that overlap, the Keychain ends as the later
    /// one leaves it. Nothing else takes `keys`, so a Keychain prompt blocks
    /// no other command and no thread.
    fn key_if_current<R>(&self, epoch: u64, f: impl FnOnce() -> R) -> Option<R> {
        let _k = lock(&self.keys);
        let current = self.lock().epoch == epoch;
        current.then(f)
    }

    /// Quit: every thread ends at its next check; the queue and the code go.
    pub(crate) fn quit(&self) {
        {
            let mut g = self.lock();
            g.quit = true;
            g.queue.clear();
            g.waiting = None;
            g.offers.clear();
        }
        self.cv.notify_all();
    }

    pub(crate) fn claim_poller(&self, now: i64) -> Option<Ticket> {
        let mut g = self.lock();
        if g.quit || !g.polls(now) || g.poller.is_some_and(|p| p.gen == g.gen) {
            return None;
        }
        let t = g.ticket();
        g.poller = Some(t);
        Some(t)
    }

    pub(crate) fn claim_sender(&self) -> Option<Ticket> {
        let mut g = self.lock();
        if g.quit || !g.sends() || g.sender.is_some_and(|s| s.gen == g.gen) {
            return None;
        }
        let t = g.ticket();
        g.sender = Some(t);
        Some(t)
    }

    /// Waits `secs`, in condvar waits of at most 250 ms. False as soon as the
    /// thread must end (its generation changed or quit).
    pub(crate) fn pause(&self, t: Ticket, secs: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut g = self.lock();
        loop {
            if !g.live(t.gen) {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            g = self.cv.wait_timeout(g, (deadline - now).min(SLICE)).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// One wait of at most 250 ms for something to send.
    fn idle(&self, t: Ticket) {
        let g = self.lock();
        if g.live(t.gen) && g.queue.is_empty() {
            let _ = self.cv.wait_timeout(g, SLICE);
        }
    }

    /// Whether the poller still has a reason to run, decided and (when not)
    /// its slot freed in one hold of the lock, so "New link" pressed at the
    /// same moment either keeps this poller or starts the next.
    pub(crate) fn poll_begin(&self, t: Ticket, now: i64) -> PollBegin {
        let mut g = self.lock();
        if !g.live(t.gen) {
            return PollBegin::End { emit: false };
        }
        if g.polls(now) {
            if let Some(token) = g.token().cloned() {
                return PollBegin::Call(token, g.offset);
            }
        }
        if g.poller == Some(t) {
            g.poller = None;
        }
        PollBegin::End { emit: g.waiting.take().is_some() }
    }

    /// Acts on one `getUpdates` answer. Asks and the stored pairing are handed
    /// to `hooks` after the lock is dropped.
    pub(crate) fn poll_end(
        &self,
        t: Ticket,
        res: Result<Vec<Update>, TgError>,
        backoff: &mut u64,
        hooks: &dyn Hooks,
    ) -> PollNext {
        let mut g = self.lock();
        if !g.live(t.gen) {
            return PollNext::Stop;
        }
        let updates = match res {
            Ok(u) => u,
            Err(e) => {
                let (next, line) = telegram::after_poll(&e, *backoff);
                let mut changed = false;
                match next {
                    PollNext::Stop => changed = g.bad_token(),
                    PollNext::RetryIn(_) => {
                        if let Some(l) = line {
                            changed = g.set_trouble(Kind::Poll, l);
                        }
                        if matches!(e, TgError::Network | TgError::Blocked | TgError::Refused { .. }) {
                            *backoff = telegram::next_backoff(*backoff);
                        }
                    }
                    PollNext::Go => {}
                }
                drop(g);
                if next == PollNext::Stop {
                    self.cv.notify_all();
                }
                if changed {
                    hooks.changed();
                }
                return next;
            }
        };
        *backoff = BACKOFF_FIRST;
        let mut changed = g.clear_trouble(Kind::Poll);
        g.offset = telegram::next_offset(g.offset, &updates);
        let now = hooks.now();
        let mut paired = None;
        let mut items = Vec::new();
        let mut stale = false;
        for u in &updates {
            if let Some(m) = &u.message {
                let read = telegram::read_message(m, g.pairing.as_ref(), g.waiting.as_ref(), now);
                if matches!(read, Read::Ask(_) | Read::ReplyTo { .. } | Read::Stale) && g.stopped {
                    // the paired user wrote: sending starts again
                    g.stopped = false;
                    changed = true;
                }
                match read {
                    Read::Pair(p) => {
                        g.pairing = Some(p.clone());
                        g.waiting = None;
                        g.push_say(OutText::plain(PAIRED_LINE));
                        paired = Some(p);
                        changed = true;
                    }
                    Read::Ask(Ask::NotText) => {
                        g.push_say(OutText::plain(NOT_TEXT_LINE));
                    }
                    Read::Ask(a) => items.push(Incoming::Ask(a)),
                    Read::ReplyTo { message_id, text } => items.push(Incoming::Reply { message_id, text }),
                    Read::Tap { .. } => {}
                    Read::Stale => stale = true,
                    Read::Drop => {}
                }
            }
            // A tap is read only from the paired sender in the paired chat;
            // anything else is ignored as a stranger's message is.
            if let Some(tap) = &u.tap {
                if let Read::Tap { tap_id, r#ref, code } = telegram::read_tap(g.pairing.as_ref(), tap) {
                    items.push(Incoming::Tap { tap_id, r: r#ref, code, message_id: tap.message_id });
                }
            }
        }
        if stale {
            g.push_say(OutText::plain(STALE_LINE));
        }
        let token = g.token().cloned();
        drop(g);
        self.cv.notify_all();
        if let Some(p) = paired {
            // A panic in a handler ends neither the poller nor its batch.
            match catch_unwind(AssertUnwindSafe(|| hooks.paired(t, &p))) {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    let mut g = self.lock();
                    if g.live(t.gen) {
                        changed |= g.set_trouble(Kind::Lasting, LINE_UNSAVED);
                    }
                }
                Err(_) => eprintln!("[mezkaa] Telegram: storing the pairing panicked"),
            }
        }
        // The app's side, made once for a batch with a tap or a reply.
        let mut phone: Option<Arc<dyn PhoneDeps + Send + Sync>> = None;
        for it in items {
            let handled = catch_unwind(AssertUnwindSafe(|| match it {
                Incoming::Ask(a) => hooks.ask(t.gen, a),
                Incoming::Reply { message_id, text } => {
                    let d = phone.get_or_insert_with(|| hooks.phone(t.gen)).clone();
                    if !self.offer_note(t.gen, message_id, &text, &*d, now, &|| hooks.new_ref()) {
                        hooks.ask(t.gen, telegram::parse_ask(&text));
                    }
                }
                Incoming::Tap { tap_id, r, code, message_id } => {
                    let d = phone.get_or_insert_with(|| hooks.phone(t.gen)).clone();
                    self.take_tap(t.gen, token.as_ref(), &tap_id, r, code, message_id, d, now);
                }
            }));
            if handled.is_err() {
                eprintln!("[mezkaa] Telegram: handling a message panicked; going on with the next");
            }
        }
        if changed {
            hooks.changed();
        }
        PollNext::Go
    }

    /// One turn of the poller: decide, call with no lock held, act.
    pub(crate) fn poll_step(&self, t: Ticket, backoff: &mut u64, hooks: &dyn Hooks) -> PollNext {
        match self.poll_begin(t, hooks.now()) {
            PollBegin::End { emit } => {
                if emit {
                    hooks.changed();
                }
                PollNext::Stop
            }
            PollBegin::Call(token, offset) => {
                let started = Instant::now();
                let res = self.tg.get_updates(&token.0, offset, POLL_SECS);
                let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                let read = res.as_ref().ok().map(Vec::len);
                match (self.poll_end(t, res, backoff, hooks), read) {
                    (PollNext::Go, Some(n)) => telegram::after_ok_poll(n, elapsed_ms),
                    (next, _) => next,
                }
            }
        }
    }

    /// The front message, copied out, without removing it, as it is sent at
    /// `now_ms` (an alert that leaves late shows its time).
    pub(crate) fn send_begin(&self, t: Ticket, now_ms: u64) -> SendBegin {
        let mut g = self.lock();
        if !g.live(t.gen) {
            return SendBegin::End;
        }
        let (Some(token), Some(chat)) = (g.token().cloned(), g.pairing.as_ref().map(|p| p.chat_id)) else {
            if g.sender == Some(t) {
                g.sender = None;
            }
            return SendBegin::End;
        };
        match g.queue.front() {
            None => SendBegin::Idle,
            Some(o) => SendBegin::Send { token, chat, head: g.queue.head_id(), out: Box::new(o.at(now_ms)) },
        }
    }

    /// Acts on one `sendMessage` answer for the message that was the front
    /// at `head`.
    pub(crate) fn send_end(
        &self,
        t: Ticket,
        head: u64,
        out: &Outgoing,
        res: Result<Vec<Found>, TgError>,
        backoff: &mut u64,
        hooks: &dyn Hooks,
    ) -> SendStep {
        let mut g = self.lock();
        if !g.live(t.gen) {
            return SendStep::End;
        }
        let still_front = g.queue.head_id() == head;
        let mut changed = false;
        let mut next = telegram::after_send(&res, *backoff);
        if let Err(TgError::Refused { code, .. }) = &res {
            if *code >= 500 {
                // Telegram's own trouble is retried, but not for ever: the
                // same message refused `SERVER_TRIES` times is dropped.
                let tries = match g.server_fails {
                    Some((h, n)) if h == head => n + 1,
                    _ => 1,
                };
                g.server_fails = Some((head, tries));
                if tries >= SERVER_TRIES {
                    next = SendNext::DropOne;
                }
            }
        }
        let step = match next {
            SendNext::Sent => {
                if still_front {
                    g.queue.pop();
                }
                *backoff = BACKOFF_FIRST;
                changed |= g.clear_trouble(Kind::Send);
                if let (true, Ok(found)) = (out.is_alert, &res) {
                    if !telegram::linked(found, &out.msg, out.allowed_url.as_deref()).is_empty() {
                        changed |= g.set_trouble(Kind::Lasting, LINE_LINKED);
                    }
                }
                SendStep::Wait(SEND_GAP_SECS)
            }
            SendNext::RetryIn(n) => {
                // The message stays at the head. `RealTg` reports a 200 whose
                // body could not be read as `Network`, so a message Telegram
                // did deliver can be sent again here: a rare duplicate beats a
                // lost alert.
                changed |= g.set_trouble(Kind::Send, LINE_TRYING);
                *backoff = telegram::next_backoff(*backoff);
                SendStep::Wait(n)
            }
            SendNext::WaitFor(n) => SendStep::Wait(n),
            SendNext::StopBadToken => {
                changed |= g.bad_token();
                SendStep::End
            }
            SendNext::StopBlocked => {
                changed |= g.blocked();
                SendStep::Wait(0)
            }
            SendNext::DropOne => {
                if still_front {
                    g.queue.pop();
                }
                *backoff = BACKOFF_FIRST;
                if let Err(TgError::Refused { code, description }) = &res {
                    eprintln!("[mezkaa] Telegram refused a message ({code}): {description}");
                }
                SendStep::Wait(SEND_GAP_SECS)
            }
        };
        drop(g);
        if step == SendStep::End {
            self.cv.notify_all();
        }
        if changed {
            hooks.changed();
        }
        step
    }

    /// One turn of the sender: copy the front, send with no lock held, act.
    pub(crate) fn send_step(&self, t: Ticket, backoff: &mut u64, hooks: &dyn Hooks) -> SendStep {
        match self.send_begin(t, hooks.now_ms()) {
            SendBegin::End => SendStep::End,
            SendBegin::Idle => SendStep::Idle,
            SendBegin::Send { token, chat, head, out } => {
                let res = self.tg.send_message(&token.0, chat, &out.msg);
                let id = res.as_ref().ok().and_then(|s| s.message_id);
                let step = self.send_end(t, head, &out, res.map(|s| s.found), backoff, hooks);
                // An alert with buttons: its row learns the message's id.
                if let (Some(id), Some(r)) = (id, sent_ref(&out)) {
                    hooks.alert_sent(t.gen, &r, id);
                }
                // A refused Start's line with "Try again": remembered by its id.
                if let (Some(id), Some(r)) = (id, start_ref(&out)) {
                    self.line_sent(t.gen, &r, id);
                }
                step
            }
        }
    }

    /// The token and the paired chat, for a direct send.
    fn target(&self) -> Result<(u64, String, i64), String> {
        let g = self.lock();
        match (&g.key, &g.pairing) {
            (Key::Ready(t), Some(p)) => Ok((g.gen, t.0.clone(), p.chat_id)),
            (Key::Unreadable, Some(_)) => Err(LINE_KEYCHAIN.into()),
            (Key::Refused, Some(_)) => Err(LINE_TOKEN.into()),
            (Key::Loading, Some(_)) => Err(STARTING.into()),
            _ => Err(PAIR_FIRST.into()),
        }
    }

    /// The test message's start: needs a pairing, clears "sending is stopped".
    pub(crate) fn begin_test(&self) -> Result<(u64, String, i64), String> {
        let target = self.target()?;
        self.lock().stopped = false;
        Ok(target)
    }

    /// The test message's answer: the binding line on an error, and the
    /// trouble state the sender would set (none of an old generation).
    pub(crate) fn after_test(&self, gen: u64, res: Result<Vec<Found>, TgError>) -> Result<(), String> {
        let mut g = self.lock();
        let live = g.live(gen);
        match res {
            Ok(_) => {
                if live {
                    g.clear_trouble(Kind::Send);
                }
                Ok(())
            }
            Err(e) => {
                if live {
                    match e {
                        TgError::BadToken => {
                            g.bad_token();
                        }
                        TgError::Blocked => {
                            g.blocked();
                        }
                        _ => {}
                    }
                }
                drop(g);
                self.cv.notify_all();
                Err(send_error_line(&e))
            }
        }
    }

    /// Runs `f` (a stored write) only while generation `gen` is current, under
    /// `writes`, so a write of an old generation never lands after Disconnect.
    fn write_if_current<R>(&self, gen: u64, f: impl FnOnce() -> R) -> Option<R> {
        let _w = lock(&self.writes);
        let live = self.lock().live(gen);
        live.then(f)
    }
}

/// Frees a thread's slot when the thread ends, also on a panic; only its own.
pub(crate) struct SlotGuard {
    core: Arc<Core>,
    t: Ticket,
    poller: bool,
}

impl SlotGuard {
    pub(crate) fn poller(core: Arc<Core>, t: Ticket) -> SlotGuard {
        SlotGuard { core, t, poller: true }
    }

    pub(crate) fn sender(core: Arc<Core>, t: Ticket) -> SlotGuard {
        SlotGuard { core, t, poller: false }
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut g = self.core.lock();
        let slot = if self.poller { &mut g.poller } else { &mut g.sender };
        if *slot == Some(self.t) {
            *slot = None;
        }
    }
}

fn send_error_line(e: &TgError) -> String {
    match e {
        TgError::Network => NO_REACH.to_string(),
        TgError::BadToken => LINE_TOKEN.to_string(),
        TgError::Blocked => LINE_BLOCKED.to_string(),
        other => other.to_string(),
    }
}

fn inert_answer(found: &[Found], sample: &OutText) -> String {
    let kinds = telegram::linked(found, sample, None);
    if kinds.is_empty() {
        SAFE_LINE.to_string()
    } else {
        format!("Telegram linked: {}", kinds.join(", "))
    }
}

/// The three help lines.
fn help_text() -> OutText {
    OutText::plain(
        "status: where every project stands\nproject <name>: switch the project your questions are about\nAnything else: a question for Mohawer",
    )
}

/// What Settings shows. Never carries the token.
#[derive(Debug, Serialize, Clone)]
pub struct TgView {
    pub state: String,
    pub bot: Option<String>,
    pub link: Option<String>,
    pub expires_at: Option<i64>,
    pub paired_name: Option<String>,
    pub paired_username: Option<String>,
    pub alerts: bool,
    pub trouble: Option<String>,
    pub dev: bool,
}

impl TgView {
    pub fn none() -> TgView {
        TgView {
            state: "none".into(),
            bot: None,
            link: None,
            expires_at: None,
            paired_name: None,
            paired_username: None,
            alerts: true,
            trouble: None,
            dev: cfg!(debug_assertions),
        }
    }
}

fn view_of(g: &Inner, now: i64) -> TgView {
    let mut v = TgView::none();
    v.alerts = g.alerts;
    if matches!(g.key, Key::Absent) {
        return v;
    }
    v.bot = g.bot.clone();
    v.trouble = g.trouble.map(|t| t.text.to_string());
    if let Some(p) = &g.pairing {
        v.state = "paired".into();
        v.paired_name = Some(p.first_name.clone()).filter(|n| !n.is_empty());
        v.paired_username = p.username.clone();
    } else if let Some(w) = g.waiting.as_ref().filter(|w| now < w.expires_at) {
        v.state = "waiting".into();
        v.link = Some(telegram::pair_link(g.bot.as_deref().unwrap_or(""), &w.code));
        v.expires_at = Some(w.expires_at);
    } else {
        v.state = "connected".into();
    }
    v
}

// ---- production glue: the app, the Keychain, the database, the clock ----

/// The managed state: one `Core` over the real client.
pub struct TgState(Arc<Core>);

impl TgState {
    pub fn new() -> TgState {
        TgState(Arc::new(Core::new(Arc::new(RealTg::new()))))
    }
}

impl Default for TgState {
    fn default() -> Self {
        TgState::new()
    }
}

fn core(app: &AppHandle) -> Arc<Core> {
    app.state::<TgState>().0.clone()
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// What the last launch left in the app's settings. The Keychain is not read
/// here (see `start_at_launch`).
fn stored(app: &AppHandle) -> Stored {
    let read = |conn: &rusqlite::Connection, k: &str| db::get_app_state(conn, k).ok().flatten().filter(|v| !v.is_empty());
    let (bot, chat, user, first, username, alerts) = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        (
            read(&conn, K_BOT),
            read(&conn, K_CHAT),
            read(&conn, K_USER),
            read(&conn, K_FIRST),
            read(&conn, K_USERNAME),
            read(&conn, K_ALERTS),
        )
    };
    let pairing = match (chat.and_then(|c| c.parse().ok()), user.and_then(|u| u.parse().ok())) {
        (Some(chat_id), Some(user_id)) => {
            Some(Pairing { chat_id, user_id, first_name: first.unwrap_or_default(), username })
        }
        _ => None,
    };
    Stored { bot, pairing, alerts: alerts.as_deref() != Some("0") }
}

fn save_pairing(app: &AppHandle, p: &Pairing) -> Result<(), String> {
    let db = app.state::<Db>();
    let conn = lock(&db.0);
    db::set_app_state(&conn, K_CHAT, &p.chat_id.to_string())?;
    db::set_app_state(&conn, K_USER, &p.user_id.to_string())?;
    db::set_app_state(&conn, K_FIRST, &p.first_name)?;
    db::set_app_state(&conn, K_USERNAME, p.username.as_deref().unwrap_or(""))
}

/// A new bot's settings: its username, and no pairing of an earlier bot.
fn save_connected(app: &AppHandle, bot: &str) -> Result<(), String> {
    let db = app.state::<Db>();
    let conn = lock(&db.0);
    for k in [K_CHAT, K_USER, K_FIRST, K_USERNAME] {
        db::set_app_state(&conn, k, "")?;
    }
    // A new bot, perhaps a new account: the old bot's alerts are forgotten.
    db::clear_alerts(&conn)?;
    db::set_app_state(&conn, K_BOT, bot)
}

fn clear_stored(app: &AppHandle) -> Result<(), String> {
    let db = app.state::<Db>();
    let conn = lock(&db.0);
    for k in KEYS {
        db::set_app_state(&conn, k, "")?;
    }
    db::clear_alerts(&conn)
}

/// A reference for one sent alert or note offer: 16 characters from 12
/// bytes of the operating system's random source.
fn fresh_ref() -> Result<String, String> {
    use std::io::Read as _;
    let mut b = [0u8; 12];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| format!("Could not make a reference: {e}"))?;
    Ok(telegram::new_ref(&b))
}

/// 32 characters from 24 bytes of the operating system's random source.
fn fresh_code() -> Result<String, String> {
    use std::io::Read as _;
    let mut b = [0u8; 24];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| format!("Could not make a pairing code: {e}"))?;
    Ok(telegram::code_from(&b))
}

struct AppHooks(AppHandle);

impl Hooks for AppHooks {
    fn now(&self) -> i64 {
        now_secs()
    }

    fn now_ms(&self) -> u64 {
        now_ms()
    }

    fn paired(&self, t: Ticket, p: &Pairing) -> Result<(), String> {
        let saved = core(&self.0).write_if_current(t.gen, || save_pairing(&self.0, p)).unwrap_or(Ok(()));
        if let Err(e) = &saved {
            eprintln!("[mezkaa] Telegram: the pairing could not be stored: {e}");
        }
        start_sender(&self.0);
        saved
    }

    fn ask(&self, gen: u64, a: Ask) {
        on_ask(&self.0, gen, a);
    }

    fn changed(&self) {
        emit_view(&self.0);
    }

    fn phone(&self, gen: u64) -> Arc<dyn PhoneDeps + Send + Sync> {
        Arc::new(AppPhone(self.0.clone(), gen))
    }

    fn new_ref(&self) -> Option<String> {
        fresh_ref().ok()
    }

    /// Under `writes`, then `Db`; only while `gen` is current.
    fn alert_sent(&self, gen: u64, r: &str, message_id: i64) {
        let saved = core(&self.0).write_if_current(gen, || {
            let db = self.0.state::<Db>();
            let conn = lock(&db.0);
            db::set_alert_message(&conn, r, message_id)
        });
        if let Some(Err(e)) = saved {
            eprintln!("[mezkaa] Telegram: an alert's message id could not be stored: {e}");
        }
    }
}

fn emit_view(app: &AppHandle) {
    let _ = app.emit(TG_EVENT, view(app));
}

/// Starts the poller when it has a reason to run and none of this generation
/// runs. The thread is detached: it ends itself, it is never joined.
fn start_poller(app: &AppHandle) {
    let core = core(app);
    // The taps the poller reads are carried out there.
    start_worker(&core);
    let Some(t) = core.claim_poller(now_secs()) else { return };
    let (c, app2) = (core.clone(), app.clone());
    let spawned = std::thread::Builder::new().name("telegram-poll".into()).spawn(move || {
        let _slot = SlotGuard::poller(c.clone(), t);
        let hooks = AppHooks(app2);
        let mut backoff = BACKOFF_FIRST;
        loop {
            match c.poll_step(t, &mut backoff, &hooks) {
                PollNext::Go => {}
                PollNext::RetryIn(n) => {
                    if !c.pause(t, n) {
                        break;
                    }
                }
                PollNext::Stop => break,
            }
        }
    });
    if let Err(e) = spawned {
        drop(SlotGuard::poller(core, t));
        eprintln!("[mezkaa] Telegram: the poller could not start: {e}");
    }
}

/// Starts the sender when there is a pairing and none of this generation runs.
fn start_sender(app: &AppHandle) {
    let core = core(app);
    let Some(t) = core.claim_sender() else { return };
    let (c, app2) = (core.clone(), app.clone());
    let spawned = std::thread::Builder::new().name("telegram-send".into()).spawn(move || {
        let _slot = SlotGuard::sender(c.clone(), t);
        let hooks = AppHooks(app2);
        let mut backoff = BACKOFF_FIRST;
        loop {
            match c.send_step(t, &mut backoff, &hooks) {
                SendStep::Idle => c.idle(t),
                SendStep::Wait(n) => {
                    if !c.pause(t, n) {
                        break;
                    }
                }
                SendStep::End => break,
            }
        }
    });
    if let Err(e) = spawned {
        drop(SlotGuard::sender(core, t));
        eprintln!("[mezkaa] Telegram: the sender could not start: {e}");
    }
}

pub fn view(app: &AppHandle) -> TgView {
    core(app).view(now_secs())
}

pub fn connect(app: &AppHandle, pasted: &str) -> Result<TgView, String> {
    let token = telegram::clean_token(pasted)?;
    let core = core(app);
    let bot = core.tg.get_me(&token).map_err(|e| match e {
        TgError::BadToken => BAD_PASTE.to_string(),
        _ => NO_REACH.to_string(),
    })?;
    let code = fresh_code()?;
    // The settings and the memory first, under `writes` (no Keychain call
    // there): the epoch this makes says which account change came last.
    let epoch = {
        let _w = lock(&core.writes);
        save_connected(app, &bot.username)?;
        core.connected(token.clone(), bot.username, Waiting { code, expires_at: now_secs() + CODE_TTL_SECS })
    };
    // Then the Keychain, only while this Connect is still the latest.
    if let Some(Err(_)) = core.key_if_current(epoch, || secrets::set_secret(PLATFORM, FIELD, &token)) {
        // Nothing of this bot is kept, unless a Disconnect already undid it.
        {
            let _w = lock(&core.writes);
            if core.lock().epoch == epoch {
                core.forget();
                let _ = clear_stored(app);
            }
        }
        emit_view(app);
        return Err("Could not save the token in the Keychain".to_string());
    }
    start_poller(app);
    emit_view(app);
    Ok(view(app))
}

pub fn new_link(app: &AppHandle) -> Result<TgView, String> {
    let core = core(app);
    let code = fresh_code()?;
    core.new_code(Waiting { code, expires_at: now_secs() + CODE_TTL_SECS })?;
    start_poller(app);
    emit_view(app);
    Ok(view(app))
}

pub fn disconnect(app: &AppHandle) -> Result<TgView, String> {
    let core = core(app);
    // Memory and settings under `writes`; the Keychain after, without it.
    let (epoch, stored) = core.disconnect_with(|| clear_stored(app));
    emit_view(app);
    // Skipped when a Connect came after: the Keychain then holds its token.
    let key = core
        .key_if_current(epoch, || secrets::clear_platform(PLATFORM, &[FIELD]))
        .unwrap_or(Ok(()))
        .map_err(|_| "Could not remove the token from the Keychain".to_string());
    stored.and(key).map(|_| view(app))
}

pub fn set_alerts(app: &AppHandle, on: bool) -> Result<TgView, String> {
    let core = core(app);
    {
        let _w = lock(&core.writes);
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        db::set_app_state(&conn, K_ALERTS, if on { "1" } else { "0" })?;
    }
    core.set_alerts(on);
    emit_view(app);
    Ok(view(app))
}

/// Sends the test message directly (not through the queue).
pub fn test(app: &AppHandle) -> Result<(), String> {
    let core = core(app);
    let (gen, token, chat) = core.begin_test()?;
    let res = core.tg.send_message(&token, chat, &OutText::plain(TEST_LINE)).map(|s| s.found);
    let out = core.after_test(gen, res);
    emit_view(app);
    out
}

/// Sends the link-safety sample directly and says what Telegram linked.
pub fn inert_check(app: &AppHandle) -> Result<String, String> {
    if !cfg!(debug_assertions) {
        return Err(DEV_ONLY.into());
    }
    let core = core(app);
    let (_, token, chat) = core.target()?;
    let sample = telegram::inert_sample("Sample");
    let found = core.tg.send_message(&token, chat, &sample).map_err(|e| send_error_line(&e))?.found;
    Ok(inert_answer(&found, &sample))
}

/// Loads what was stored and starts what it calls for. Never in a UI test copy.
pub fn start_at_launch(app: &AppHandle) {
    if !crate::uitest::telegram_allowed() {
        return;
    }
    // The app's settings now (the database, quick), so an alert from a run
    // that resumes at launch can already queue. The Keychain, which may show
    // a prompt, is read on a thread of its own; the view follows its answer.
    let core = core(app);
    let gen = core.begin_launch(stored(app));
    if !matches!(core.lock().key, Key::Loading) {
        return;
    }
    // Before the Keychain answers: an answer's line from the launch's pump
    // is handed to it and queues meanwhile, as an alert does.
    start_worker(&core);
    let app2 = app.clone();
    let spawned = std::thread::Builder::new().name("telegram-launch".into()).spawn(move || {
        let key = secrets::get_secret(PLATFORM, FIELD);
        if let Err(e) = &key {
            eprintln!("[mezkaa] Telegram: the bot token could not be read from the Keychain: {e}");
        }
        self::core(&app2).finish_launch(gen, key);
        start_poller(&app2);
        start_sender(&app2);
        emit_view(&app2);
    });
    if let Err(e) = spawned {
        eprintln!("[mezkaa] Telegram: the launch thread could not start: {e}");
        core.finish_launch(gen, Err(e.to_string()));
    }
}

/// Ends both threads at their next check (within 250 ms, or when a poll in
/// flight returns) and drops the queue. Joins nothing.
pub fn quit(app: &AppHandle) {
    core(app).quit();
}

/// Queues `m` whatever the alerts switch says; nothing without a pairing or
/// while sending is stopped.
pub fn say(app: &AppHandle, m: OutText) {
    core(app).say(m);
}

/// Queues the alert for a notice of project `group_id`, only with a pairing
/// and the switch on; one with buttons has its row written first (one short
/// local write, `writes` then `Db`). Called on a run's thread: no network
/// call. Never in a UI test copy.
pub fn alert(app: &AppHandle, group_id: i64, project: &str, slugs: &[String], n: &Notification) {
    if !crate::uitest::telegram_allowed() {
        return;
    }
    let add_row = |row: &AlertRow| {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        db::add_alert(&conn, row)
    };
    let out = |r: Option<&str>| telegram::alert_out(project, n, slugs, &crate::outcome::local_hhmm, r);
    core(app).alert_with(group_id, n, now_ms(), &|| fresh_ref().ok(), &out, &add_row);
}

/// An answer to notice `notice_id` of project `group_id` was told, from any
/// source (`AnswerDeps::tell_result` / `tell_again`): its Telegram alert
/// loses its buttons once the notice is settled (spec §7.6). Only hands the
/// work to the worker thread; no network call, no `Db` here. Never in a UI
/// test copy.
pub fn settled(app: &AppHandle, group_id: i64, notice_id: &str) {
    if !crate::uitest::telegram_allowed() {
        return;
    }
    let app2 = app.clone();
    core(app).settle(group_id, notice_id, &|gen| Arc::new(AppPhone(app2.clone(), gen)));
}

/// A line of an answer or a "Start again" given from Telegram: the first one
/// and every later one, also after a restart (`AnswerDeps::tell_result` and
/// `tell_again` call this; the tap handler never queues it itself). Only
/// hands the line to the worker under the current generation
/// (`Core::tell_line`); the worker looks up the notice's alert and queues the
/// line as a reply to it (`Core::run_line`), with "Try again" when `retry`
/// (a refused Start's line, `answer_run::to_phone`). No `Db`, no network
/// call, no wait here, so a run's thread may call it (`told_after_take`).
/// Never in a UI test copy.
pub fn answer_result(app: &AppHandle, group_id: i64, notice_id: &str, line: &str, retry: bool) {
    if !crate::uitest::telegram_allowed() {
        return;
    }
    let app2 = app.clone();
    core(app).tell_line(group_id, notice_id, line, retry, &|gen| Arc::new(AppPhone(app2.clone(), gen)));
}

const K_PHONE_GROUP: &str = "telegram_group";
const PHONE_CHAT_TITLE: &str = "Telegram";
const NO_PROJECT_LINE: &str = "There is no project in Mezkaa yet.";
const STILL_ANSWERING: &str = "Still answering your last question.";
/// How often the typing sign is sent, and for how long at most.
const TYPING_EVERY: Duration = Duration::from_secs(4);
const TYPING_MAX: Duration = Duration::from_secs(15 * 60);

/// What `handle` and the phone's answers need from the app; one production
/// implementation ([`AppPhone`]), fakes in the tests.
pub trait PhoneDeps {
    fn statuses(&self) -> Vec<ProjectStatus>;
    fn stored_project(&self) -> Option<i64>;
    fn store_project(&self, id: i64) -> Result<(), String>;
    fn last_selected(&self) -> Option<i64>;
    fn chat_for(&self, group: i64, fresh: bool) -> Result<i64, String>;
    fn ask(&self, chat_id: i64, text: &str, prefix: Option<String>) -> Result<(), String>;
    fn say(&self, m: OutText);
    /// Answers the alert's notice (`answer_run::answer`, `Source::Telegram`).
    /// Its lines reach the phone through `answer_result`, not through here.
    fn answer(&self, row: &AlertRow, kind: AnswerKind, note: Option<String>) -> Outcome;
    /// "Start again" on the alert's notice (`answer_run::start_again`, `Source::Telegram`).
    fn again(&self, row: &AlertRow) -> Again;
    /// "Try again" under a refused Start's line about the row's notice
    /// (`answer_run::retry_start`). Its lines, but a `Nothing`'s, reach the
    /// phone through `answer_result`.
    fn retry_start(&self, row: &AlertRow) -> Retry;
    /// Whether the answer to the row's notice is accepted and still waits
    /// (`answer_run::answer_waits`): its line keeps "Try again" only then.
    fn answer_waits(&self, row: &AlertRow) -> bool;
    /// The row of the list of sent alerts with reference `r`.
    fn alert_row(&self, r: &str) -> Option<AlertRow>;
    /// The row whose alert is message `id`.
    fn alert_row_by_message(&self, id: i64) -> Option<AlertRow>;
    /// The latest row of a notice of project `group_id`.
    fn alert_row_by_notice(&self, group_id: i64, notice_id: &str) -> Option<AlertRow>;
    /// The row's notice as stored now.
    fn notice(&self, row: &AlertRow) -> Option<Notification>;
    /// Whether the row's notice is still its ticket's latest parked notice.
    fn is_latest(&self, row: &AlertRow) -> bool;
}

/// The stored chat's id when it exists, is not archived and a new one was not
/// asked for; else `None` (make one).
pub fn chat_choice(stored: Option<(i64, bool)>, fresh: bool) -> Option<i64> {
    match stored {
        Some((id, false)) if !fresh => Some(id),
        _ => None,
    }
}

/// A new Telegram chat as one unit: made, titled, remembered. When a step
/// after the first fails, the row just made is removed and the error returned.
fn setup_chat(
    create: impl FnOnce() -> Result<i64, String>,
    rename: impl FnOnce(i64) -> Result<(), String>,
    remember: impl FnOnce(i64) -> Result<(), String>,
    remove: impl FnOnce(i64),
) -> Result<i64, String> {
    let id = create()?;
    match rename(id).and_then(|()| remember(id)) {
        Ok(()) => Ok(id),
        Err(e) => {
            remove(id);
            Err(e)
        }
    }
}

/// What follows `send_from`: typing starts only for an accepted question; a
/// refusal starts nothing and ends the flag.
fn after_send(sent: Result<(), String>, ended: &AtomicBool, start_typing: impl FnOnce()) -> Result<(), String> {
    match sent {
        Ok(()) => {
            start_typing();
            Ok(())
        }
        Err(e) => {
            ended.store(true, Ordering::SeqCst);
            Err(e)
        }
    }
}

/// The typing sign's loop: sends, then waits (`pause` is false when the thread
/// must end), until `max` has passed. `pause(ZERO)` before each send makes a
/// turn that already ended send nothing.
fn typing_loop(pause: &dyn Fn(Duration) -> bool, send: &dyn Fn(), max: Duration) {
    let started = Instant::now();
    while started.elapsed() < max {
        if !pause(Duration::ZERO) {
            return;
        }
        send();
        if !pause(TYPING_EVERY) {
            return;
        }
    }
}

/// What one message of the paired user does. Writes nothing itself: the only
/// stores are the phone's project and its Telegram chat, through `d`.
pub fn handle(ask: Ask, d: &dyn PhoneDeps) {
    let statuses = d.statuses();
    let projects: Vec<(i64, String)> = statuses.iter().map(|s| (s.id, s.name.clone())).collect();
    let running = statuses.iter().find(|s| s.mode != "stopped").map(|s| s.id);
    let phone = telegram::phone_project(&projects, d.stored_project(), running, d.last_selected());
    let name_of = |id: i64| projects.iter().find(|(p, _)| *p == id).map(|(_, n)| n.clone()).unwrap_or_default();
    match ask {
        Ask::Status => d.say(telegram::status_text(&statuses, phone)),
        Ask::Projects => d.say(telegram::projects_text(&projects, phone)),
        Ask::Project(q) => match telegram::match_project(&projects, &q) {
            Pick::One(id) => {
                let line = match d.store_project(id) {
                    Ok(()) => format!("Now on {}.", name_of(id)),
                    Err(_) => format!("Could not switch to {}.", name_of(id)),
                };
                d.say(OutText::plain(&line));
            }
            Pick::None | Pick::Many => d.say(telegram::projects_text(&projects, phone)),
        },
        Ask::New => match phone {
            None => d.say(OutText::plain(NO_PROJECT_LINE)),
            Some(g) => match d.chat_for(g, true) {
                Ok(_) => d.say(OutText::plain(&format!("New chat on {}.", name_of(g)))),
                Err(e) => d.say(OutText::plain(&e)),
            },
        },
        Ask::Help => d.say(help_text()),
        Ask::Question(t) => {
            let Some(g) = phone else {
                d.say(OutText::plain(NO_PROJECT_LINE));
                return;
            };
            ask_in(g, &t, &projects, d);
        }
        Ask::NotText => {}
    }
}

/// A question about project `g` (a read-only chat turn in its Telegram
/// chat); a refusal is said.
fn ask_in(g: i64, text: &str, projects: &[(i64, String)], d: &dyn PhoneDeps) {
    let name = projects.iter().find(|(p, _)| *p == g).map(|(_, n)| n.clone()).unwrap_or_default();
    let prefix = (projects.len() > 1).then_some(name);
    let res = d.chat_for(g, false).and_then(|chat| d.ask(chat, text, prefix));
    if let Err(e) = res {
        let line = if e == chat_turn::BUSY { STILL_ANSWERING.to_string() } else { e };
        d.say(OutText::plain(&line));
    }
}

/// "Ask Mohawer instead" on a note offer: the question is about the alert's
/// project, the one the reply was written under, without changing the
/// phone's current project (later typed questions go where they went). A
/// project that is gone: the phone's project, as a typed question.
fn ask_about(group_id: i64, text: &str, d: &dyn PhoneDeps) {
    let projects: Vec<(i64, String)> = d.statuses().iter().map(|s| (s.id, s.name.clone())).collect();
    if projects.iter().any(|(p, _)| *p == group_id) {
        ask_in(group_id, text, &projects, d);
    } else {
        handle(Ask::Question(text.to_string()), d);
    }
}

/// What the end hook does with the turn's end: nothing for a quit, else the
/// reply's messages.
pub(crate) fn hook_say(m: &Message, ended: Ended, prefix: Option<&str>, say: &dyn Fn(OutText)) {
    if ended == Ended::Quit {
        return;
    }
    for t in telegram::reply_texts(m, prefix, &crate::outcome::local_hhmm) {
        say(t);
    }
}

/// The end hook of a phone question asked under generation `gen`: ends the
/// typing sign and queues the reply's messages, only while `gen` is still
/// current (after Disconnect or Connect they would reach another account).
/// The chat's stored messages in the app are not touched here.
fn phone_hook(core: Arc<Core>, gen: u64, ended: Arc<AtomicBool>, prefix: Option<String>) -> chat_turn::EndHook {
    Box::new(move |m, e| {
        ended.store(true, Ordering::SeqCst);
        hook_say(m, e, prefix.as_deref(), &|t| core.say_under(gen, t));
    })
}

impl Core {
    /// `say`, only while `gen` is the current generation; the check and the
    /// push are one hold of the lock.
    fn say_under(&self, gen: u64, m: OutText) {
        let pushed = {
            let mut g = self.lock();
            g.gen == gen && g.push_say(m)
        };
        if pushed {
            self.cv.notify_all();
        }
    }

    /// The generation, token and paired chat for the typing sign; `None`
    /// once the generation is no longer `asked_gen`.
    fn typing_target(&self, asked_gen: u64) -> Option<(u64, String, i64)> {
        self.target().ok().filter(|(gen, _, _)| *gen == asked_gen)
    }

    /// Waits `d` in condvar waits of at most 250 ms. False as soon as the
    /// typing thread must end: its generation changed, quit, or `ended`.
    fn typing_pause(&self, gen: u64, ended: &AtomicBool, d: Duration) -> bool {
        let deadline = Instant::now() + d;
        let mut g = self.lock();
        loop {
            if !g.live(gen) || ended.load(Ordering::SeqCst) {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            g = self.cv.wait_timeout(g, (deadline - now).min(SLICE)).unwrap_or_else(|p| p.into_inner()).0;
        }
    }
}

/// Sends the typing sign every 4 seconds until `ended` is set, the generation
/// changes, quit, or 15 minutes pass. Errors are ignored; no lock is held
/// across a send. `ended` already set makes it end before the first send.
/// Nothing starts when the generation is no longer `asked_gen`, the one the
/// question arrived under.
fn start_typing(app: &AppHandle, asked_gen: u64, ended: Arc<AtomicBool>) {
    let core = core(app);
    let Some((gen, token, chat)) = core.typing_target(asked_gen) else { return };
    let spawned = std::thread::Builder::new().name("telegram-typing".into()).spawn(move || {
        typing_loop(
            &|d| core.typing_pause(gen, &ended, d),
            &|| {
                let _ = core.tg.send_typing(&token, chat);
            },
            TYPING_MAX,
        );
    });
    if let Err(e) = spawned {
        eprintln!("[mezkaa] Telegram: the typing sign could not start: {e}");
    }
}

/// The one production [`PhoneDeps`], with the generation the question, the
/// reply or the tap arrived under. Locks: `Db` alone, released before a
/// notice file is read; `answer` and `again` take none of this module's.
struct AppPhone(AppHandle, u64);

impl AppPhone {
    fn state(&self, key: &str) -> Option<String> {
        let db = self.0.state::<Db>();
        let conn = lock(&db.0);
        db::get_app_state(&conn, key).ok().flatten().filter(|v| !v.is_empty())
    }

    /// The project's root (its first component), where its notices live.
    fn root(&self, group_id: i64) -> Option<std::path::PathBuf> {
        let db = self.0.state::<Db>();
        let conn = lock(&db.0);
        db::group_component_paths(&conn, group_id).ok()?.into_iter().next().map(std::path::PathBuf::from)
    }
}

impl PhoneDeps for AppPhone {
    fn statuses(&self) -> Vec<ProjectStatus> {
        chat_turn::project_statuses(&self.0)
    }

    fn stored_project(&self) -> Option<i64> {
        self.state(K_PHONE_GROUP).and_then(|v| v.parse().ok())
    }

    fn store_project(&self, id: i64) -> Result<(), String> {
        let db = self.0.state::<Db>();
        let conn = lock(&db.0);
        db::set_app_state(&conn, K_PHONE_GROUP, &id.to_string())
    }

    fn last_selected(&self) -> Option<i64> {
        self.state("active_group_id").and_then(|v| v.parse().ok())
    }

    fn chat_for(&self, group: i64, fresh: bool) -> Result<i64, String> {
        let key = format!("telegram_chat:{group}");
        let db = self.0.state::<Db>();
        let conn = lock(&db.0);
        let stored = db::get_app_state(&conn, &key)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            .and_then(|id| chat_store::get_chat(&conn, id).ok().map(|c| (c.id, c.archived)));
        if let Some(id) = chat_choice(stored, fresh) {
            return Ok(id);
        }
        // `add_message` retitles only a chat still called "New chat", so the
        // rename here keeps "Telegram" through the first question.
        setup_chat(
            || chat_store::create_chat(&conn, Some(group), chat_turn::now_secs()).map(|c| c.id),
            |id| chat_store::rename_chat(&conn, id, PHONE_CHAT_TITLE).map(|_| ()),
            |id| db::set_app_state(&conn, &key, &id.to_string()),
            |id| {
                let _ = chat_store::delete_chat(&conn, id);
            },
        )
    }

    fn ask(&self, chat_id: i64, text: &str, prefix: Option<String>) -> Result<(), String> {
        // The flag exists before the turn can start; a hook that runs inside
        // `send_from` sets it, and the typing thread then ends at its first check.
        let ended = Arc::new(AtomicBool::new(false));
        let hook = phone_hook(core(&self.0), self.1, ended.clone(), prefix);
        let sent = chat_turn::send_from(&self.0, chat_id, text, chat_turn::Origin::Outside(hook)).map(|_| ());
        after_send(sent, &ended, || start_typing(&self.0, self.1, ended.clone()))
    }

    fn say(&self, m: OutText) {
        say(&self.0, m);
    }

    fn answer(&self, row: &AlertRow, kind: AnswerKind, note: Option<String>) -> Outcome {
        crate::phone_answer(&self.0, row.group_id, &row.notice_id, kind, note).unwrap_or_else(|why| Outcome::Refused { why })
    }

    fn again(&self, row: &AlertRow) -> Again {
        crate::phone_start_again(&self.0, row.group_id, &row.notice_id).unwrap_or_else(|why| Again::NotStarted { why })
    }

    fn retry_start(&self, row: &AlertRow) -> Retry {
        crate::phone_retry_start(&self.0, row.group_id, &row.notice_id).unwrap_or_else(Retry::Nothing)
    }

    fn answer_waits(&self, row: &AlertRow) -> bool {
        self.root(row.group_id).is_some_and(|root| crate::answer_run::answer_waits(&root, &row.story, &row.notice_id))
    }

    fn alert_row(&self, r: &str) -> Option<AlertRow> {
        let db = self.0.state::<Db>();
        let conn = lock(&db.0);
        db::alert_by_ref(&conn, r).ok().flatten()
    }

    fn alert_row_by_message(&self, id: i64) -> Option<AlertRow> {
        let db = self.0.state::<Db>();
        let conn = lock(&db.0);
        db::alert_by_message(&conn, id).ok().flatten()
    }

    fn alert_row_by_notice(&self, group_id: i64, notice_id: &str) -> Option<AlertRow> {
        let db = self.0.state::<Db>();
        let conn = lock(&db.0);
        db::alert_by_notice(&conn, group_id, notice_id).ok().flatten()
    }

    fn notice(&self, row: &AlertRow) -> Option<Notification> {
        let root = self.root(row.group_id)?;
        timeline::list_notifications(&root).into_iter().find(|n| n.id == row.notice_id)
    }

    fn is_latest(&self, row: &AlertRow) -> bool {
        let Some(root) = self.root(row.group_id) else { return false };
        timeline::latest_parked(&root, &row.story).is_some_and(|n| n.id == row.notice_id)
    }
}

/// What the paired user asked.
pub(crate) fn on_ask(app: &AppHandle, gen: u64, ask: Ask) {
    handle(ask, &AppPhone(app.clone(), gen));
}


// ---- answers from the phone: the alerts' rows, taps, note offers ----

/// Whether a notice's alert gets buttons, so a reference and a row: a parked
/// ticket's notice that offers an answer, or a stopped run's not yet answered.
fn wants_buttons(n: &Notification) -> bool {
    match timeline::notice_kind(n) {
        "parked" => !crate::answers::offered(n).is_empty(),
        "run_stopped" => n.answered.is_none(),
        _ => false,
    }
}

/// The reference of a sent alert with buttons (every button carries it).
fn sent_ref(o: &Outgoing) -> Option<String> {
    if !o.is_alert {
        return None;
    }
    o.msg.buttons.first().and_then(|b| telegram::parse_tap(&b.data)).map(|(r, _)| r)
}

/// The reference a refused Start's line's "Try again" carries, if it is one.
fn start_ref(o: &Outgoing) -> Option<String> {
    if o.is_alert {
        return None;
    }
    match o.msg.buttons.first().and_then(|b| telegram::parse_tap(&b.data)) {
        Some((r, TapCode::Pump)) => Some(r),
        _ => None,
    }
}

impl Core {
    /// Queues a notice's alert. One that gets buttons (`wants_buttons`) has
    /// a reference made and its row written first, under `writes` and only
    /// while the generation is still the one it is queued under, so no row
    /// of an old account lands after Disconnect cleared the list; a failed
    /// write queues it without buttons. Nothing is written for an alert that
    /// would not be queued. A parked ticket that waits for another gets the
    /// line naming it, and no row. No network call: a run's thread calls
    /// this. Locks: `inner`; then `writes`, `Db` (inside `add_row`); then `inner`.
    pub(crate) fn alert_with(
        &self,
        group_id: i64,
        n: &Notification,
        now_ms: u64,
        new_ref: &dyn Fn() -> Option<String>,
        out: &dyn Fn(Option<&str>) -> Outgoing,
        add_row: &dyn Fn(&AlertRow) -> Result<(), String>,
    ) {
        let gen = {
            let g = self.lock();
            if !(g.alerts && g.can_push()) {
                return;
            }
            g.gen
        };
        let r = if wants_buttons(n) {
            new_ref().filter(|r| {
                let row = AlertRow {
                    r#ref: r.clone(),
                    group_id,
                    notice_id: n.id.clone(),
                    story: n.story.clone(),
                    kind: timeline::notice_kind(n).to_string(),
                    message_id: None,
                    sent_ms: now_ms,
                };
                match self.write_if_current(gen, || add_row(&row)) {
                    Some(Ok(())) => true,
                    Some(Err(e)) => {
                        eprintln!("[mezkaa] Telegram: an alert's row could not be written; it goes without buttons: {e}");
                        false
                    }
                    None => false,
                }
            })
        } else if timeline::notice_kind(n) == "parked" {
            // No buttons: the text alone names the ticket to answer first.
            Some(String::new())
        } else {
            None
        };
        let o = out(r.as_deref());
        let pushed = {
            let mut g = self.lock();
            g.gen == gen && g.alerts && g.push(o)
        };
        if pushed {
            self.cv.notify_all();
        }
    }

    /// `answer_result`'s part, on the caller's thread (a run's among them):
    /// the generation is read under `inner`, then the line is handed to the
    /// worker (`Work::Line`), in order with what the same caller hands next
    /// (the `Settle` of `tell_result`). Only hands work over (one hold of
    /// `inner`, then `work`): no network call, no `Db`, no wait. Nothing
    /// when nothing can be queued (quit, no pairing, sending stopped) or no
    /// worker runs.
    pub(crate) fn tell_line(
        &self,
        group_id: i64,
        notice_id: &str,
        line: &str,
        retry: bool,
        phone: &dyn Fn(u64) -> Arc<dyn PhoneDeps + Send + Sync>,
    ) {
        let gen = {
            let g = self.lock();
            if !g.can_push() {
                return;
            }
            g.gen
        };
        if lock(&self.work).is_none() {
            return;
        }
        let w =
            LineWork { gen, group_id, notice_id: notice_id.to_string(), line: line.to_string(), retry, phone: phone(gen) };
        self.hand(Work::Line(Box::new(w)));
    }

    /// The worker's part of `tell_line`: under the generation it was handed
    /// in, the notice's row in the list of sent alerts is looked up (`Db`,
    /// released) and the line queued (`answer_line`, `inner`). A refused
    /// Start's line offers "Try again" only while its answer still waits.
    pub(crate) fn run_line(&self, w: LineWork) {
        if !self.lock().live(w.gen) {
            return;
        }
        let row = w.phone.alert_row_by_notice(w.group_id, &w.notice_id);
        let retry = w.retry && row.as_ref().is_some_and(|r| w.phone.answer_waits(r));
        self.answer_line(w.gen, &w.notice_id, row.as_ref(), &w.line, retry);
    }

    /// A line of an answer or a "Start again" from Telegram (through
    /// `run_line`), with the notice's row in the list of sent alerts, if
    /// any, queued only while `gen` (the generation it was handed in under)
    /// is live. It goes out as a reply to the alert (a plain message when its
    /// message id is unknown) and only to the account the tap came from: an
    /// answer this process carried out remembers the generation its tap was
    /// read under, and a line under another is dropped; one from before a
    /// restart is sent only while its row is on the list (Connect and
    /// Disconnect clear the list). With `retry` and the row, the line
    /// carries "Try again" (the row's reference, `TapCode::Pump`) and is
    /// remembered in `start_lines`. One hold of `inner`.
    pub(crate) fn answer_line(&self, gen: u64, notice_id: &str, row: Option<&AlertRow>, line: &str, retry: bool) {
        let pushed = {
            let mut g = self.lock();
            if !g.live(gen) {
                return;
            }
            let read = g.told.iter().rev().find(|(n, _)| n == notice_id).map(|(_, gen)| *gen);
            let ours = match read {
                Some(gen) => gen == g.gen,
                None => row.is_some(),
            };
            let mut m = OutText { reply_to: row.and_then(|r| r.message_id), ..OutText::plain(line) };
            let button = row.filter(|_| retry);
            if let Some(r) = button {
                m.buttons = vec![telegram::start_button(&r.r#ref)];
            }
            let pushed = ours && g.push_say(m);
            if let (true, Some(r)) = (pushed, button) {
                if g.start_lines.len() >= TOLD_MAX {
                    g.start_lines.pop_front();
                }
                g.start_lines.push_back(StartLine { row: r.clone(), message_id: None });
            }
            pushed
        };
        if pushed {
            self.cv.notify_all();
        }
    }

    /// Remembers that `notice` is being answered from a tap read under `gen`.
    fn note_told(&self, notice: &str, gen: u64) {
        let mut g = self.lock();
        g.told.retain(|(n, _)| n != notice);
        if g.told.len() >= TOLD_MAX {
            g.told.pop_front();
        }
        g.told.push_back((notice.to_string(), gen));
    }

    /// A text reply to message `message_id`, read under `gen` at `now`. When
    /// that message is the alert of a parked ticket whose notice is still the
    /// ticket's latest and not answered, the text is offered as a note (two
    /// buttons, as a reply to the alert) and remembered; true. Otherwise
    /// false: the caller reads it as a plain question. Local reads only.
    pub(crate) fn offer_note(
        &self,
        gen: u64,
        message_id: i64,
        text: &str,
        d: &dyn PhoneDeps,
        now: i64,
        new_ref: &dyn Fn() -> Option<String>,
    ) -> bool {
        // An empty note is no note (and Telegram refuses an empty entity).
        if text.trim().is_empty() {
            return false;
        }
        let Some(row) = d.alert_row_by_message(message_id) else { return false };
        if row.kind != "parked" || !d.notice(&row).is_some_and(|n| n.answered.is_none()) || !d.is_latest(&row) {
            return false;
        }
        let Some(r) = new_ref() else { return false };
        let mut m = telegram::note_offer(&row.story, text, &r);
        m.reply_to = Some(message_id);
        let pushed = {
            let mut g = self.lock();
            if g.gen != gen {
                return true;
            }
            g.offers.retain(|o| now - o.at < OFFER_SECS);
            while g.offers.len() >= OFFERS_MAX {
                g.offers.pop_front();
            }
            g.offers.push_back(Offer { r, text: text.to_string(), row, at: now, gen });
            g.push_say(m)
        };
        if pushed {
            self.cv.notify_all();
        }
        true
    }

    /// The poller's part of a tap of the paired account: an alert's tap whose
    /// reference is not on the list gets no answer at all; any other is
    /// acknowledged at once (no lock held) and handed to the worker thread.
    #[allow(clippy::too_many_arguments)]
    fn take_tap(
        &self,
        gen: u64,
        token: Option<&Token>,
        tap_id: &str,
        r: String,
        code: TapCode,
        message_id: Option<i64>,
        phone: Arc<dyn PhoneDeps + Send + Sync>,
        now: i64,
    ) {
        let row = match code {
            // A note offer's reference is in memory; one that is gone is told so.
            TapCode::NoteYes | TapCode::NoteAsk => None,
            _ => match phone.alert_row(&r) {
                Some(row) => Some(row),
                None => return,
            },
        };
        if let Some(t) = token {
            if let Err(e) = self.tg.answer_tap(&t.0, tap_id) {
                eprintln!("[mezkaa] Telegram: a tap could not be acknowledged: {e}");
            }
        }
        self.hand(Work::Tap(Box::new(TapWork { gen, r, code, message_id, row, now, phone })));
    }

    /// Hands work to the worker thread, in order.
    fn hand(&self, w: Work) {
        let tx = lock(&self.work).clone();
        match tx {
            Some(tx) => {
                if tx.send(w).is_err() {
                    eprintln!("[mezkaa] Telegram: the worker has ended; its work was dropped");
                }
            }
            None => eprintln!("[mezkaa] Telegram: no worker runs; its work was dropped"),
        }
    }

    /// The worker's part of a tap: nothing under another generation than the
    /// one it was read under. An alert's tap answers the stored notice (the
    /// engine of `Engine(i)` is the notice's own), through `answer_run`; a
    /// note offer's tap confirms or asks Mohawer. No lock is held across a
    /// call to the app or to Telegram.
    pub(crate) fn run_tap(&self, w: TapWork) {
        if !self.lock().live(w.gen) {
            return;
        }
        let d: &dyn PhoneDeps = &*w.phone;
        match (&w.code, &w.row) {
            (TapCode::NoteYes | TapCode::NoteAsk, _) => self.run_offer(&w, d),
            (TapCode::Pump, Some(row)) => self.run_retry(w.gen, row, w.message_id, d),
            (_, Some(row)) => self.run_answer(w.gen, row, &w.code, w.message_id, d),
            (_, None) => {}
        }
    }

    /// "Try again" under a refused Start's line (`TapCode::Pump`, a parked
    /// alert's reference): the line's button goes first, whatever follows;
    /// then what waits for that project is carried out
    /// (`PhoneDeps::retry_start`), its lines reaching the phone through
    /// `answer_result`. Nothing left to do: its one line, as a reply to the
    /// tapped line. Any other alert's reference: only the button goes.
    fn run_retry(&self, gen: u64, row: &AlertRow, tapped: Option<i64>, d: &dyn PhoneDeps) {
        self.clear_lines(gen, &[tapped]);
        if row.kind != "parked" {
            return;
        }
        self.note_told(&row.notice_id, gen);
        if let Retry::Nothing(line) = d.retry_start(row) {
            self.say_under(gen, OutText { reply_to: tapped, ..OutText::plain(&line) });
        }
    }

    /// A refused Start's line with "Try again", queued under `gen`, is
    /// message `id`: the oldest such line of reference `r` not yet sent.
    fn line_sent(&self, gen: u64, r: &str, id: i64) {
        let mut g = self.lock();
        if g.gen != gen {
            return;
        }
        if let Some(l) = g.start_lines.iter_mut().find(|l| l.row.r#ref == r && l.message_id.is_none()) {
            l.message_id = Some(id);
        }
    }

    /// Removes "Try again" from these lines (`clear_on`) and forgets them.
    fn clear_lines(&self, gen: u64, ids: &[Option<i64>]) {
        self.clear_on(gen, ids);
        let mut g = self.lock();
        if g.gen == gen {
            g.start_lines.retain(|l| !ids.contains(&l.message_id) || l.message_id.is_none());
        }
    }

    /// An alert's tap. A notice already answered: its buttons are cleared,
    /// nothing more. Otherwise the answer or the "Start again"; its lines go
    /// out through `answer_result` only. The buttons are cleared once the
    /// notice is settled: answered, or moved on (no longer the ticket's
    /// latest parked notice; for "Start again", a run since); a refusal that
    /// leaves the notice open leaves them.
    fn run_answer(&self, gen: u64, row: &AlertRow, code: &TapCode, tapped: Option<i64>, d: &dyn PhoneDeps) {
        let notice = d.notice(row);
        let on = [row.message_id, tapped];
        if notice.as_ref().is_some_and(|n| n.answered.is_some()) {
            self.clear_alert(gen, &row.notice_id, &on);
            return;
        }
        let answered_now = || d.notice(row).is_none_or(|n| n.answered.is_some());
        let settled = match (code, row.kind.as_str()) {
            (TapCode::Again, "run_stopped") => {
                self.note_told(&row.notice_id, gen);
                d.again(row) == Again::RunSince || answered_now()
            }
            (TapCode::Retry | TapCode::Allow | TapCode::Engine(_), "parked") => {
                let kind = match code {
                    TapCode::Retry => AnswerKind::Retry,
                    TapCode::Allow => AnswerKind::Allow,
                    TapCode::Engine(i) => match notice.as_ref().and_then(|n| n.engines.get(*i)) {
                        Some(e) => AnswerKind::Engine(e.clone()),
                        None => return,
                    },
                    _ => return,
                };
                self.note_told(&row.notice_id, gen);
                d.answer(row, kind, None) == Outcome::MovedOn || answered_now() || !d.is_latest(row)
            }
            _ => return,
        };
        if settled {
            self.clear_alert(gen, &row.notice_id, &on);
        }
    }

    /// A note offer's tap: the offer is taken (once). Gone (an hour, a quit,
    /// another generation, the ticket moved on): its buttons are cleared and
    /// the user told. "Try again with this note" answers with the whole
    /// text as the note; "Ask Mohawer instead" asks it as piece 1 asks a
    /// question (a read-only chat turn).
    fn run_offer(&self, w: &TapWork, d: &dyn PhoneDeps) {
        let taken = {
            let mut g = self.lock();
            let at = g.offers.iter().position(|o| o.r == w.r);
            at.and_then(|i| g.offers.remove(i))
        };
        let open = |o: &Offer| {
            o.gen == w.gen
                && w.now - o.at < OFFER_SECS
                && d.notice(&o.row).is_some_and(|n| n.answered.is_none())
                && d.is_latest(&o.row)
        };
        self.clear_on(w.gen, &[w.message_id]);
        let Some(o) = taken.filter(open) else {
            self.say_under(w.gen, OutText { reply_to: w.message_id, ..OutText::plain(EXPIRED_LINE) });
            return;
        };
        if w.code == TapCode::NoteYes {
            self.note_told(&o.row.notice_id, w.gen);
            let out = d.answer(&o.row, AnswerKind::Retry, Some(o.text.clone()));
            if out == Outcome::MovedOn || d.notice(&o.row).is_none_or(|n| n.answered.is_some()) || !d.is_latest(&o.row) {
                self.clear_alert(w.gen, &o.row.notice_id, &[o.row.message_id]);
            }
        } else {
            // The question names the alert's ticket, so Mohawer knows which one is meant.
            ask_about(o.row.group_id, &telegram::mohawer_question(d.notice(&o.row).as_ref(), &o.text), d);
        }
    }

    /// `clear_on` for a notice's alert, remembered so a later `settle` of the
    /// same notice makes no second call.
    fn clear_alert(&self, gen: u64, notice_id: &str, ids: &[Option<i64>]) {
        self.clear_on(gen, ids);
        let mut g = self.lock();
        if g.gen == gen && !g.cleared.iter().any(|n| n == notice_id) {
            if g.cleared.len() >= TOLD_MAX {
                g.cleared.pop_front();
            }
            g.cleared.push_back(notice_id.to_string());
        }
    }

    /// An answer to a notice of project `group_id` was told (from the app or
    /// the phone; `AnswerDeps::tell_result` / `tell_again` through `settled`):
    /// the worker removes its alert's buttons if the notice is settled. Only
    /// hands the work over (one hold of `inner`, then `work`): no network
    /// call, no `Db`, no wait, so any thread may call it, a run's too.
    /// Nothing without a pairing, a token, or a running worker.
    pub(crate) fn settle(&self, group_id: i64, notice_id: &str, phone: &dyn Fn(u64) -> Arc<dyn PhoneDeps + Send + Sync>) {
        let gen = {
            let g = self.lock();
            if g.quit || g.token().is_none() || g.pairing.is_none() || g.settled_here(notice_id) {
                return;
            }
            g.gen
        };
        if lock(&self.work).is_none() {
            return;
        }
        self.hand(Work::Settle(Box::new(SettleWork { gen, group_id, notice_id: notice_id.to_string(), phone: phone(gen) })));
    }

    /// The worker's part of `settle`: under the generation it was handed in,
    /// a notice whose alert is a known message and that is now answered or
    /// moved on (no longer its ticket's latest parked notice) loses the
    /// alert's buttons, once. A refusal that left it open keeps them. Its
    /// refused Starts' lines lose "Try again" once the answer no longer waits
    /// (a Start took it, or the ticket moved on).
    pub(crate) fn run_settle(&self, w: SettleWork) {
        let (lines, alert_cleared) = {
            let g = self.lock();
            if !g.live(w.gen) || g.settled_here(&w.notice_id) {
                return;
            }
            let lines: Vec<(AlertRow, Option<i64>)> = g
                .start_lines
                .iter()
                .filter(|l| l.row.group_id == w.group_id && l.row.notice_id == w.notice_id && l.message_id.is_some())
                .map(|l| (l.row.clone(), l.message_id))
                .collect();
            (lines, g.cleared.iter().any(|n| *n == w.notice_id))
        };
        let d: &dyn PhoneDeps = &*w.phone;
        if let Some((row, _)) = lines.first() {
            if !d.answer_waits(row) {
                let ids: Vec<Option<i64>> = lines.iter().map(|(_, id)| *id).collect();
                self.clear_lines(w.gen, &ids);
            }
        }
        if alert_cleared {
            return;
        }
        let Some(row) = d.alert_row_by_notice(w.group_id, &w.notice_id) else { return };
        if row.message_id.is_none() {
            return;
        }
        let settled = d.notice(&row).is_none_or(|n| n.answered.is_some()) || (row.kind == "parked" && !d.is_latest(&row));
        if settled {
            self.clear_alert(w.gen, &row.notice_id, &[row.message_id]);
        }
    }

    /// Removes the buttons of these messages (each once), only while `gen`
    /// is current. The token is copied out; no lock is held across a call.
    fn clear_on(&self, gen: u64, ids: &[Option<i64>]) {
        let Ok((now_gen, token, chat)) = self.target() else { return };
        if now_gen != gen {
            return;
        }
        let mut done: Vec<i64> = Vec::new();
        for id in ids.iter().flatten() {
            if done.contains(id) {
                continue;
            }
            done.push(*id);
            if let Err(e) = self.tg.clear_buttons(&token, chat, *id) {
                eprintln!("[mezkaa] Telegram: an alert's buttons could not be removed: {e}");
            }
        }
    }

    /// Disconnect, in memory and in the settings, under `writes`: the state
    /// is forgotten (the offers with it) and `clear` (the stored settings and
    /// the list of sent alerts) runs, so no row of the old account is written
    /// after it. Returns the new epoch and `clear`'s result.
    pub(crate) fn disconnect_with(&self, clear: impl FnOnce() -> Result<(), String>) -> (u64, Result<(), String>) {
        let _w = lock(&self.writes);
        let epoch = self.forget();
        (epoch, clear())
    }

    /// Waits until the worker has done everything handed to it before.
    #[cfg(test)]
    fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        self.hand(Work::Flush(tx));
        rx.recv_timeout(Duration::from_secs(10)).expect("the worker finishes");
    }
}

/// Starts the worker thread once: one long-lived thread that carries out
/// what it is handed (the taps the poller read, the settles and the
/// answers' lines from `settled` and `answer_result`) in order, never on the
/// poller's thread or a run's. It holds the state weakly and ends with it.
/// Started at launch when a bot is stored, and with the poller. Never in a
/// UI test copy.
pub(crate) fn start_worker(core: &Arc<Core>) {
    if !crate::uitest::telegram_allowed() {
        return;
    }
    let mut slot = lock(&core.work);
    if slot.is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel::<Work>();
    let weak = Arc::downgrade(core);
    let spawned = std::thread::Builder::new().name("telegram-work".into()).spawn(move || {
        while let Ok(w) = rx.recv() {
            let Some(core) = weak.upgrade() else { break };
            match w {
                Work::Tap(t) => {
                    if catch_unwind(AssertUnwindSafe(|| core.run_tap(*t))).is_err() {
                        eprintln!("[mezkaa] Telegram: carrying out a tap panicked; going on with the next");
                    }
                }
                Work::Settle(w) => {
                    if catch_unwind(AssertUnwindSafe(|| core.run_settle(*w))).is_err() {
                        eprintln!("[mezkaa] Telegram: removing an alert's buttons panicked; going on");
                    }
                }
                Work::Line(w) => {
                    if catch_unwind(AssertUnwindSafe(|| core.run_line(*w))).is_err() {
                        eprintln!("[mezkaa] Telegram: queueing an answer's line panicked; going on");
                    }
                }
                #[cfg(test)]
                Work::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    });
    match spawned {
        Ok(_) => *slot = Some(tx),
        Err(e) => eprintln!("[mezkaa] Telegram: the worker could not start: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::{Ask, Outgoing, Pairing, PollNext, Waiting};
    use crate::telegram_api::{BotInfo, Found, InMessage, OutText, Sent, Tg, TgError, Update};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, Weak};

    const TOKEN: &str = "123456:SECRETsecretSECRETsecretSECRETsecret";

    /// A `Tg` that records every call and answers from a script. When `probe`
    /// is set, each call checks that none of the state's locks is held.
    #[derive(Default)]
    struct FakeTg {
        sends: Mutex<VecDeque<Result<Vec<Found>, TgError>>>,
        polls: Mutex<VecDeque<Result<Vec<Update>, TgError>>>,
        sent: Mutex<Vec<String>>,
        polled: Mutex<Vec<Option<i64>>>,
        probe: Mutex<Option<Weak<Core>>>,
        held: Mutex<Vec<&'static str>>,
        /// Every tap acknowledged and every buttons removal, in order (the
        /// fake phone writes its answers here too).
        log: Arc<Mutex<Vec<String>>>,
        /// Every message sent, whole.
        msgs: Mutex<Vec<OutText>>,
        /// The message ids the sends answer with, in order.
        ids: Mutex<VecDeque<i64>>,
        /// The name of the thread each buttons removal ran on.
        clear_threads: Mutex<Vec<Option<String>>>,
    }

    impl FakeTg {
        fn check_locks(&self, call: &'static str) {
            let probe = self.probe.lock().unwrap().clone();
            if let Some(core) = probe.and_then(|w| w.upgrade()) {
                if core.inner.try_lock().is_err() || core.writes.try_lock().is_err() {
                    self.held.lock().unwrap().push(call);
                }
            }
        }
    }

    impl Tg for FakeTg {
        fn get_me(&self, _token: &str) -> Result<BotInfo, TgError> {
            Ok(BotInfo { id: 1, username: "mezkaa_bot".into() })
        }
        fn get_updates(&self, token: &str, offset: Option<i64>, timeout_secs: u64) -> Result<Vec<Update>, TgError> {
            assert_eq!((token, timeout_secs), (TOKEN, 25));
            self.check_locks("get_updates");
            self.polled.lock().unwrap().push(offset);
            self.polls.lock().unwrap().pop_front().unwrap_or(Ok(vec![]))
        }
        fn send_message(&self, token: &str, chat_id: i64, msg: &OutText) -> Result<Sent, TgError> {
            assert_eq!((token, chat_id), (TOKEN, 7));
            self.check_locks("send_message");
            self.sent.lock().unwrap().push(msg.text.clone());
            self.msgs.lock().unwrap().push(msg.clone());
            let id = self.ids.lock().unwrap().pop_front();
            self.sends.lock().unwrap().pop_front().unwrap_or(Ok(vec![])).map(|found| Sent { message_id: id, found })
        }
        fn send_typing(&self, _token: &str, _chat_id: i64) -> Result<(), TgError> {
            Ok(())
        }
        fn answer_tap(&self, token: &str, tap_id: &str) -> Result<(), TgError> {
            assert_eq!(token, TOKEN);
            self.check_locks("answer_tap");
            self.log.lock().unwrap().push(format!("answer_tap:{tap_id}"));
            Ok(())
        }
        fn clear_buttons(&self, token: &str, chat_id: i64, message_id: i64) -> Result<(), TgError> {
            assert_eq!((token, chat_id), (TOKEN, 7));
            self.check_locks("clear_buttons");
            self.clear_threads.lock().unwrap().push(std::thread::current().name().map(str::to_string));
            self.log.lock().unwrap().push(format!("clear_buttons:{message_id}"));
            Ok(())
        }
    }

    /// Records what a step handed to the app.
    #[derive(Default)]
    struct FakeHooks {
        now: i64,
        paired: Mutex<Vec<(u64, Pairing)>>,
        asks: Mutex<Vec<Ask>>,
        changed: Mutex<usize>,
        /// The pairing's stored write fails.
        save_fails: bool,
        /// An ask with this text panics in its handler.
        panic_on: Option<&'static str>,
        /// The app's side of taps and replies.
        phone: Option<Arc<FakePhone>>,
        refs: Mutex<u32>,
        /// What `alert_sent` was told: (generation, reference, message id).
        sent_ids: Mutex<Vec<(u64, String, i64)>>,
    }

    impl Hooks for FakeHooks {
        fn now(&self) -> i64 {
            self.now
        }
        fn now_ms(&self) -> u64 {
            self.now as u64 * 1000
        }
        fn paired(&self, t: Ticket, p: &Pairing) -> Result<(), String> {
            self.paired.lock().unwrap().push((t.gen, p.clone()));
            if self.save_fails { Err("disk full".into()) } else { Ok(()) }
        }
        fn ask(&self, _gen: u64, a: Ask) {
            if let (Some(bad), Ask::Question(q)) = (self.panic_on, &a) {
                if q == bad {
                    panic!("a handler panics on {q}");
                }
            }
            self.asks.lock().unwrap().push(a);
        }
        fn changed(&self) {
            *self.changed.lock().unwrap() += 1;
        }
        fn phone(&self, _gen: u64) -> Arc<dyn PhoneDeps + Send + Sync> {
            match &self.phone {
                Some(p) => p.clone(),
                None => Arc::new(FakePhone::default()),
            }
        }
        fn new_ref(&self) -> Option<String> {
            let mut n = self.refs.lock().unwrap();
            *n += 1;
            Some(format!("OFFER{:011}", *n))
        }
        fn alert_sent(&self, gen: u64, r: &str, message_id: i64) {
            self.sent_ids.lock().unwrap().push((gen, r.to_string(), message_id));
        }
    }

    const NOW: i64 = 10_000;

    fn hooks() -> FakeHooks {
        FakeHooks { now: NOW, ..Default::default() }
    }

    fn pairing() -> Pairing {
        Pairing { chat_id: 7, user_id: 7, first_name: "Sam".into(), username: Some("sam".into()) }
    }

    /// What a launch leaves: the stored settings, then the Keychain's answer.
    fn launched(core: &Core, pairing: Option<Pairing>, alerts: bool, key: Result<Option<String>, String>) {
        let gen = core.begin_launch(Stored { bot: Some("mezkaa_bot".into()), pairing, alerts });
        core.finish_launch(gen, key);
    }

    fn with(tg: &Arc<FakeTg>, paired: bool) -> Arc<Core> {
        let core = Arc::new(Core::new(tg.clone()));
        launched(&core, paired.then(pairing), true, Ok(Some(TOKEN.into())));
        *tg.probe.lock().unwrap() = Some(Arc::downgrade(&core));
        core
    }

    fn msg(chat: i64, from: i64, date: i64, text: Option<&str>) -> InMessage {
        InMessage {
            chat_id: chat,
            chat_type: "private".into(),
            from_id: Some(from),
            first_name: "Sam".into(),
            username: Some("sam".into()),
            date,
            text: text.map(str::to_string),
            message_id: 0,
            reply_to: None,
        }
    }

    fn upd(id: i64, m: InMessage) -> Update {
        Update { update_id: id, message: Some(m), tap: None }
    }

    fn texts(core: &Core) -> Vec<String> {
        core.lock().queue_texts()
    }

    fn polled(tg: &FakeTg, core: &Core, h: &FakeHooks, script: Result<Vec<Update>, TgError>) -> PollNext {
        tg.polls.lock().unwrap().push_back(script);
        let t = core.claim_poller(h.now).unwrap_or_else(|| core.lock().poller.expect("a poller may run"));
        let mut backoff = crate::telegram::BACKOFF_FIRST;
        core.poll_step(t, &mut backoff, h)
    }

    #[test]
    fn a_pairing_message_stores_the_pairing_and_drops_the_code() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, false);
        core.set_waiting(Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        let h = hooks();
        let next = polled(&tg, &core, &h, Ok(vec![upd(41, msg(7, 7, NOW, Some("/start CODE")))]));
        assert_eq!(next, PollNext::Go);
        {
            let g = core.lock();
            assert_eq!(g.pairing, Some(pairing()));
            assert_eq!(g.waiting, None);
            assert_eq!(g.offset, Some(42));
        }
        assert_eq!(texts(&core), vec!["Paired with Mezkaa. Send status, or ask a question."]);
        let p = h.paired.lock().unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].1, pairing());
        assert!(*h.changed.lock().unwrap() >= 1, "the view is emitted");
        assert_eq!(core.view(NOW).state, "paired");
        assert!(tg.held.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stale_batch_gets_one_line() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        let batch = vec![
            upd(1, msg(7, 7, NOW - 300, Some("status"))),
            upd(2, msg(7, 7, NOW - 200, Some("status"))),
            upd(3, msg(7, 7, NOW, Some("status"))),
        ];
        polled(&tg, &core, &h, Ok(batch));
        assert_eq!(texts(&core), vec!["Mezkaa was not running when you sent that. Send it again."]);
        assert_eq!(*h.asks.lock().unwrap(), vec![Ask::Status]);
        assert_eq!(core.lock().offset, Some(4));
    }

    #[test]
    fn a_stranger_gets_nothing() {
        let tg = Arc::new(FakeTg::default());
        // after pairing
        let core = with(&tg, true);
        let h = hooks();
        polled(&tg, &core, &h, Ok(vec![upd(5, msg(8, 8, NOW, Some("status"))), upd(6, msg(8, 8, NOW, None))]));
        assert!(texts(&core).is_empty());
        assert!(h.asks.lock().unwrap().is_empty());
        assert_eq!(core.lock().offset, Some(7));
        // before pairing, with a code waiting
        let tg2 = Arc::new(FakeTg::default());
        let core2 = with(&tg2, false);
        core2.set_waiting(Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        let h2 = hooks();
        polled(&tg2, &core2, &h2, Ok(vec![upd(9, msg(8, 8, NOW, Some("/start WRONG")))]));
        assert!(texts(&core2).is_empty());
        assert!(h2.paired.lock().unwrap().is_empty() && h2.asks.lock().unwrap().is_empty());
        assert_eq!(core2.lock().offset, Some(10));
        assert_eq!(core2.lock().pairing, None);
    }

    fn sent_once(tg: &FakeTg, core: &Core, h: &FakeHooks, script: Result<Vec<Found>, TgError>) -> SendStep {
        tg.sends.lock().unwrap().push_back(script);
        let t = core.claim_sender().unwrap_or_else(|| core.lock().sender.unwrap());
        let mut backoff = crate::telegram::BACKOFF_FIRST;
        core.send_step(t, &mut backoff, h)
    }

    #[test]
    fn a_blocked_send_clears_the_queue_and_stops_sending() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        for t in ["a", "b", "c"] {
            core.say(OutText::plain(t));
        }
        assert_eq!(sent_once(&tg, &core, &h, Err(TgError::Blocked)), SendStep::Wait(0));
        assert!(texts(&core).is_empty(), "the queue is dropped");
        assert_eq!(
            core.view(NOW).trouble.as_deref(),
            Some("You blocked the bot in Telegram. Unblock it, then send a test message.")
        );
        core.say(OutText::plain("d"));
        core.alert(Outgoing { msg: OutText::plain("e"), is_alert: true, allowed_url: None, late: None });
        assert!(texts(&core).is_empty(), "nothing is queued while sending is stopped");
        assert_eq!(sent_once(&tg, &core, &h, Ok(vec![])), SendStep::Idle);
    }

    #[test]
    fn a_message_from_the_user_starts_sending_again() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("a"));
        sent_once(&tg, &core, &h, Err(TgError::Blocked));
        assert!(core.lock().stopped);
        polled(&tg, &core, &h, Ok(vec![upd(1, msg(7, 7, NOW, Some("hello?")))]));
        assert!(!core.lock().stopped);
        core.say(OutText::plain("an answer"));
        assert_eq!(texts(&core), vec!["an answer"]);
        // the next send that works clears the blocked line
        assert_eq!(sent_once(&tg, &core, &h, Ok(vec![])), SendStep::Wait(1));
        assert_eq!(core.view(NOW).trouble, None);
    }

    #[test]
    fn a_failed_send_stays_at_the_head() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("first"));
        core.say(OutText::plain("second"));
        let t = core.claim_sender().unwrap();
        let mut backoff = crate::telegram::BACKOFF_FIRST;
        tg.sends.lock().unwrap().extend([Err(TgError::Network), Err(TgError::Network), Ok(vec![]), Ok(vec![])]);
        assert_eq!(core.send_step(t, &mut backoff, &h), SendStep::Wait(5));
        assert_eq!(core.view(NOW).trouble.as_deref(), Some("Could not reach Telegram. Trying again."));
        assert_eq!(core.send_step(t, &mut backoff, &h), SendStep::Wait(10), "the wait doubles");
        assert_eq!(texts(&core), vec!["first", "second"]);
        assert_eq!(core.send_step(t, &mut backoff, &h), SendStep::Wait(1));
        assert_eq!(core.view(NOW).trouble, None, "a send that works clears the line");
        assert_eq!(core.send_step(t, &mut backoff, &h), SendStep::Wait(1));
        assert_eq!(core.send_step(t, &mut backoff, &h), SendStep::Idle);
        assert_eq!(*tg.sent.lock().unwrap(), vec!["first", "first", "first", "second"]);
        assert!(texts(&core).is_empty());
        assert!(tg.held.lock().unwrap().is_empty(), "no lock is held across a send");
    }

    #[test]
    fn an_old_generation_records_nothing() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, false);
        core.set_waiting(Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        let h = hooks();
        // the poller is inside its call when the generation changes
        let t = core.claim_poller(NOW).unwrap();
        let PollBegin::Call(_, offset) = core.poll_begin(t, NOW) else { panic!("should poll") };
        assert_eq!(offset, None);
        core.lock().gen += 1;
        let mut backoff = 5;
        let next = core.poll_end(t, Ok(vec![upd(3, msg(7, 7, NOW, Some("/start CODE")))]), &mut backoff, &h);
        assert_eq!(next, PollNext::Stop);
        assert_eq!(core.lock().pairing, None);
        assert_eq!(core.lock().offset, None, "the offset does not move");
        assert!(h.paired.lock().unwrap().is_empty() && h.asks.lock().unwrap().is_empty());
        assert_eq!(core.poll_end(t, Err(TgError::Conflict), &mut backoff, &h), PollNext::Stop);
        assert_eq!(core.view(NOW).trouble, None, "an old poller records no trouble");
        // an old sender too
        let tg2 = Arc::new(FakeTg::default());
        let core2 = with(&tg2, true);
        core2.say(OutText::plain("a"));
        let s = core2.claim_sender().unwrap();
        let SendBegin::Send { head, out, .. } = core2.send_begin(s, h.now_ms()) else { panic!("should send") };
        core2.lock().gen += 1;
        assert_eq!(core2.send_end(s, head, &out, Err(TgError::Network), &mut backoff, &h), SendStep::End);
        assert_eq!(core2.send_end(s, head, &out, Err(TgError::BadToken), &mut backoff, &h), SendStep::End);
        assert_eq!(core2.view(NOW).trouble, None);
        assert_eq!(texts(&core2), vec!["a"], "nothing is popped");
        assert_eq!(*h.changed.lock().unwrap(), 0);
    }

    #[test]
    fn an_alert_is_not_queued_when_the_switch_is_off_but_an_answer_is() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        core.set_alerts(false);
        core.alert(Outgoing { msg: OutText::plain("alert"), is_alert: true, allowed_url: None, late: None });
        core.say(OutText::plain("answer"));
        assert_eq!(texts(&core), vec!["answer"]);
        core.set_alerts(true);
        core.alert(Outgoing { msg: OutText::plain("alert"), is_alert: true, allowed_url: None, late: None });
        assert_eq!(texts(&core), vec!["answer", "alert"]);
        // nothing at all without a pairing
        let tg2 = Arc::new(FakeTg::default());
        let core2 = with(&tg2, false);
        core2.say(OutText::plain("answer"));
        core2.alert(Outgoing { msg: OutText::plain("alert"), is_alert: true, allowed_url: None, late: None });
        assert!(texts(&core2).is_empty());
    }

    #[test]
    fn view_states() {
        let core = Core::new(Arc::new(FakeTg::default()));
        let v = core.view(NOW);
        assert_eq!(v.state, "none");
        assert_eq!((v.bot, v.link, v.expires_at, v.paired_name), (None, None, None, None));
        assert!(v.alerts);
        assert_eq!(v.dev, cfg!(debug_assertions));
        launched(&core, None, true, Ok(Some(TOKEN.into())));
        let v = core.view(NOW);
        assert_eq!((v.state.as_str(), v.bot.as_deref(), v.link.as_deref()), ("connected", Some("mezkaa_bot"), None));
        core.set_waiting(Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        let v = core.view(NOW);
        assert_eq!(v.state, "waiting");
        assert_eq!(v.link.as_deref(), Some("https://t.me/mezkaa_bot?start=CODE"));
        assert_eq!(v.expires_at, Some(NOW + 600));
        assert_eq!(core.view(NOW + 600).state, "connected", "an expired code is not waiting");
        launched(&core, Some(pairing()), false, Ok(Some(TOKEN.into())));
        let v = core.view(NOW);
        assert_eq!(v.state, "paired");
        assert_eq!((v.paired_name.as_deref(), v.paired_username.as_deref()), (Some("Sam"), Some("sam")));
        assert!(!v.alerts);
        assert_eq!(v.link, None);
        let none = TgView::none();
        assert_eq!((none.state.as_str(), none.alerts, none.dev), ("none", true, cfg!(debug_assertions)));
    }

    // ---- the invariants of this module ----

    #[test]
    fn the_token_is_never_in_the_view_or_a_debug_print() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        core.lock().trouble = Some(Trouble { kind: Kind::Send, text: crate::telegram::LINE_TRYING });
        let json = serde_json::to_string(&core.view(NOW)).unwrap();
        assert!(!json.contains("SECRET"), "{json}");
        let dbg = format!("{:?}", core.lock().key);
        assert!(!dbg.contains("SECRET"), "{dbg}");
    }

    #[test]
    fn one_poller_and_one_sender_per_generation() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let p = core.claim_poller(NOW).unwrap();
        assert!(core.claim_poller(NOW).is_none());
        let s = core.claim_sender().unwrap();
        assert!(core.claim_sender().is_none());
        core.lock().gen += 1;
        let p2 = core.claim_poller(NOW).unwrap();
        let s2 = core.claim_sender().unwrap();
        assert_ne!((p, s), (p2, s2));
        // a thread of the old generation that ends does not free the new one's slot
        drop(SlotGuard::poller(core.clone(), p));
        drop(SlotGuard::sender(core.clone(), s));
        assert!(core.claim_poller(NOW).is_none() && core.claim_sender().is_none());
        // the current one's guard frees its slot (also on a panic)
        drop(SlotGuard::poller(core.clone(), p2));
        assert!(core.claim_poller(NOW).is_some());
    }

    #[test]
    fn no_poller_without_a_reason_to_poll() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, false);
        assert!(core.claim_poller(NOW).is_none(), "a token, no pairing, no code");
        assert!(core.claim_sender().is_none(), "no sender without a pairing");
        core.set_waiting(Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        assert!(core.claim_poller(NOW + 600).is_none(), "an expired code");
        assert!(core.claim_poller(NOW).is_some());
        let none = Core::new(tg.clone());
        none.set_waiting(Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        assert!(none.claim_poller(NOW).is_none(), "no token");
    }

    /// The decision to end and the release of the slot happen in one hold of
    /// the lock, so a "New link" pressed at the same moment starts a poller.
    #[test]
    fn the_poller_ends_when_the_code_expires_and_frees_its_slot() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, false);
        core.set_waiting(Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        let t = core.claim_poller(NOW).unwrap();
        let h = FakeHooks { now: NOW + 600, ..Default::default() };
        let mut backoff = 5;
        assert_eq!(core.poll_step(t, &mut backoff, &h), PollNext::Stop);
        assert!(tg.polled.lock().unwrap().is_empty(), "no call once the code expired");
        assert_eq!(*h.changed.lock().unwrap(), 1, "the view is emitted");
        assert_eq!(core.view(NOW + 600).state, "connected");
        core.set_waiting(Waiting { code: "NEW".into(), expires_at: NOW + 1200 });
        assert!(core.claim_poller(NOW + 600).is_some(), "the slot is free");
    }

    #[test]
    fn poll_trouble_lines_and_their_clearing() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        let t = core.claim_poller(NOW).unwrap();
        let mut backoff = 5;
        tg.polls.lock().unwrap().extend([Err(TgError::Network), Err(TgError::Network), Err(TgError::Conflict), Ok(vec![])]);
        assert_eq!(core.poll_step(t, &mut backoff, &h), PollNext::RetryIn(5));
        assert_eq!(core.poll_step(t, &mut backoff, &h), PollNext::RetryIn(10));
        assert_eq!(core.poll_step(t, &mut backoff, &h), PollNext::RetryIn(30));
        assert_eq!(core.view(NOW).trouble.as_deref(), Some("Another program is using this bot."));
        // a send that works does not clear a poll line
        core.say(OutText::plain("a"));
        let s = core.claim_sender().unwrap();
        let mut sb = 5;
        assert_eq!(core.send_step(s, &mut sb, &h), SendStep::Wait(1));
        assert_eq!(core.view(NOW).trouble.as_deref(), Some("Another program is using this bot."));
        // the fake answers at once with nothing: the poller waits a second
        assert_eq!(core.poll_step(t, &mut backoff, &h), PollNext::RetryIn(1));
        assert_eq!(core.view(NOW).trouble, None);
        assert_eq!(backoff, 5, "a poll that works resets the wait");
        assert!(tg.held.lock().unwrap().is_empty(), "no lock is held across a poll");
    }

    #[test]
    fn a_bad_token_ends_both_threads() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("a"));
        let p = core.claim_poller(NOW).unwrap();
        assert_eq!(sent_once(&tg, &core, &h, Err(TgError::BadToken)), SendStep::End);
        assert_eq!(core.view(NOW).trouble.as_deref(), Some("Telegram no longer accepts the token. Connect again."));
        let mut backoff = 5;
        assert_eq!(core.poll_step(p, &mut backoff, &h), PollNext::Stop, "the poller of that generation ends");
        assert!(tg.polled.lock().unwrap().is_empty());
        // and the poller's own 401 ends the sender
        let tg2 = Arc::new(FakeTg::default());
        let core2 = with(&tg2, true);
        let s = core2.claim_sender().unwrap();
        assert_eq!(polled(&tg2, &core2, &h, Err(TgError::BadToken)), PollNext::Stop);
        assert_eq!(core2.send_step(s, &mut backoff, &h), SendStep::End);
        assert_eq!(core2.view(NOW).trouble.as_deref(), Some("Telegram no longer accepts the token. Connect again."));
    }

    #[test]
    fn a_send_whose_message_was_pushed_out_pops_nothing_else() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("old"));
        let s = core.claim_sender().unwrap();
        let SendBegin::Send { head, out, .. } = core.send_begin(s, h.now_ms()) else { panic!("should send") };
        for i in 0..200 {
            core.say(OutText::plain(&format!("n{i}")));
        }
        let mut backoff = 5;
        assert_eq!(core.send_end(s, head, &out, Ok(vec![]), &mut backoff, &h), SendStep::Wait(1));
        assert_eq!(core.lock().queue.len(), 200, "the front that replaced it stays");
        assert_eq!(texts(&core)[0], "n0");
    }

    #[test]
    fn a_refused_message_is_dropped_and_the_next_goes() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("bad"));
        core.say(OutText::plain("good"));
        let r = TgError::Refused { code: 400, description: "Bad Request: text is empty".into() };
        assert_eq!(sent_once(&tg, &core, &h, Err(r)), SendStep::Wait(1));
        assert_eq!(texts(&core), vec!["good"]);
        assert_eq!(sent_once(&tg, &core, &h, Err(TgError::Flood(12))), SendStep::Wait(12));
        assert_eq!(texts(&core), vec!["good"]);
    }

    #[test]
    fn the_link_check_runs_on_alerts_only() {
        let link = vec![Found { kind: "url".into(), offset: 0, length: 3 }];
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("abc"));
        sent_once(&tg, &core, &h, Ok(link.clone()));
        assert_eq!(core.view(NOW).trouble, None, "an answer may hold a link");
        core.alert(Outgoing { msg: OutText::plain("abc"), is_alert: true, allowed_url: None, late: None });
        sent_once(&tg, &core, &h, Ok(link.clone()));
        assert_eq!(
            core.view(NOW).trouble.as_deref(),
            Some("An alert's text became a link on the phone. Please report this.")
        );
        assert!(texts(&core).is_empty(), "the alert stays sent");
        // a later send that works keeps the report
        core.say(OutText::plain("x"));
        sent_once(&tg, &core, &h, Ok(vec![]));
        assert!(core.view(NOW).trouble.is_some());
        // the checked PR link is allowed
        let tg2 = Arc::new(FakeTg::default());
        let core2 = with(&tg2, true);
        core2.alert(Outgoing { msg: OutText::plain("abc"), is_alert: true, allowed_url: Some("abc".into()), late: None });
        sent_once(&tg2, &core2, &h, Ok(link));
        assert_eq!(core2.view(NOW).trouble, None);
    }

    #[test]
    fn a_text_less_message_gets_the_text_line_and_reaches_no_handler() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        polled(&tg, &core, &h, Ok(vec![upd(1, msg(7, 7, NOW, None))]));
        assert_eq!(texts(&core), vec!["I can only read text for now."]);
        assert!(h.asks.lock().unwrap().is_empty());
    }

    #[test]
    fn the_test_message_maps_each_error() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        core.lock().stopped = true;
        let (t, token, chat) = core.begin_test().unwrap();
        assert!(!core.lock().stopped, "the test clears 'sending is stopped' first");
        assert_eq!((token.as_str(), chat), (TOKEN, 7));
        assert_eq!(core.after_test(t, Err(TgError::Network)), Err("Could not reach Telegram".to_string()));
        assert_eq!(core.view(NOW).trouble, None);
        core.say(OutText::plain("queued"));
        assert_eq!(
            core.after_test(t, Err(TgError::Blocked)),
            Err("You blocked the bot in Telegram. Unblock it, then send a test message.".to_string())
        );
        assert!(core.lock().stopped && texts(&core).is_empty(), "the state the sender would set");
        core.begin_test().unwrap();
        assert_eq!(core.after_test(t, Ok(vec![])), Ok(()));
        assert_eq!(core.view(NOW).trouble, None, "a send that works clears the send line");
        assert_eq!(
            core.after_test(t, Err(TgError::BadToken)),
            Err("Telegram no longer accepts the token. Connect again.".to_string())
        );
        assert_ne!(core.lock().gen, t, "both threads end");
        let unpaired = with(&Arc::new(FakeTg::default()), false);
        assert_eq!(unpaired.begin_test().unwrap_err(), "Pair with Telegram first");
    }

    #[test]
    fn disconnect_forgets_everything_and_ends_the_threads() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        core.say(OutText::plain("a"));
        core.lock().trouble = Some(Trouble { kind: Kind::Lasting, text: crate::telegram::LINE_LINKED });
        let p = core.claim_poller(NOW).unwrap();
        core.forget();
        let g = core.lock();
        assert_ne!(g.gen, p.gen);
        assert!(matches!(g.key, Key::Absent));
        assert!(g.pairing.is_none() && g.waiting.is_none() && g.trouble.is_none());
        assert_eq!((g.queue.len(), g.offset, g.stopped, g.alerts), (0, None, false, true));
        drop(g);
        assert_eq!(core.view(NOW).state, "none");
    }

    #[test]
    fn quit_ends_a_wait_at_once() {
        let core = with(&Arc::new(FakeTg::default()), true);
        let t = core.claim_sender().unwrap();
        let c = core.clone();
        let start = std::time::Instant::now();
        let waiter = std::thread::spawn(move || c.pause(t, 60));
        std::thread::sleep(std::time::Duration::from_millis(50));
        core.quit();
        assert!(!waiter.join().unwrap(), "the wait reports the thread must end");
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        assert!(core.lock().queue.len() == 0);
        assert!(core.claim_poller(NOW).is_none() && core.claim_sender().is_none(), "nothing starts after quit");
        core.say(OutText::plain("late"));
        assert!(texts(&core).is_empty(), "quitting drops the queue and takes nothing new");
    }

    #[test]
    fn a_generation_change_ends_a_wait_at_once() {
        let core = with(&Arc::new(FakeTg::default()), true);
        let t = core.claim_sender().unwrap();
        let c = core.clone();
        let start = std::time::Instant::now();
        let waiter = std::thread::spawn(move || c.pause(t, 60));
        std::thread::sleep(std::time::Duration::from_millis(50));
        core.forget();
        assert!(!waiter.join().unwrap());
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        // a short wait of a current thread runs out and reports "go on"
        let core2 = with(&Arc::new(FakeTg::default()), true);
        let t2 = core2.claim_sender().unwrap();
        assert!(core2.pause(t2, 0));
    }

    #[test]
    fn a_panic_while_holding_the_state_leaves_it_usable() {
        let core = with(&Arc::new(FakeTg::default()), true);
        let c = core.clone();
        let _ = std::thread::spawn(move || {
            let _g = c.lock();
            panic!("a thread panics while holding the state");
        })
        .join();
        assert!(core.inner.is_poisoned());
        core.say(OutText::plain("still"));
        assert_eq!(texts(&core), vec!["still"]);
        assert_eq!(core.view(NOW).state, "paired");
    }

    #[test]
    fn the_link_safety_answer() {
        let sample = crate::telegram::inert_sample("Sample");
        assert_eq!(inert_answer(&[], &sample), "Safe: Telegram found no link in it.");
        let code = Found { kind: "code".into(), offset: 0, length: 3 };
        assert_eq!(inert_answer(&[code.clone()], &sample), "Safe: Telegram found no link in it.");
        let url = Found { kind: "url".into(), offset: 0, length: 3 };
        let tag = Found { kind: "hashtag".into(), offset: 0, length: 3 };
        assert_eq!(inert_answer(&[url, code, tag], &sample), "Telegram linked: url, hashtag");
    }

    // ---- fix round 1 ----

    const KEYCHAIN_LINE: &str = "Could not read the bot token from the Keychain. Restart Mezkaa, or connect again.";

    #[test]
    fn a_keychain_error_keeps_the_pairing_and_says_so() {
        let core = Core::new(Arc::new(FakeTg::default()));
        let gen = core.begin_launch(Stored { bot: Some("mezkaa_bot".into()), pairing: Some(pairing()), alerts: true });
        // an alert written while the Keychain is being read waits in the queue
        core.say(OutText::plain("early"));
        core.finish_launch(gen, Err("keychain read failed: denied".into()));
        let v = core.view(NOW);
        assert_eq!(v.state, "paired", "not the 'none' state");
        assert_eq!(v.trouble.as_deref(), Some(KEYCHAIN_LINE));
        assert_eq!(core.lock().pairing, Some(pairing()), "the pairing stays in memory");
        assert!(core.claim_poller(NOW).is_none() && core.claim_sender().is_none(), "no thread starts");
        assert!(texts(&core).is_empty());
        core.say(OutText::plain("late"));
        assert!(texts(&core).is_empty(), "nothing queues without a token");
        assert_eq!(core.begin_test().unwrap_err(), KEYCHAIN_LINE);
        // a connected bot with no pairing says so too
        let core2 = Core::new(Arc::new(FakeTg::default()));
        let gen2 = core2.begin_launch(Stored { bot: Some("mezkaa_bot".into()), pairing: None, alerts: true });
        core2.finish_launch(gen2, Err("x".into()));
        let v2 = core2.view(NOW);
        assert_eq!((v2.state.as_str(), v2.trouble.as_deref()), ("connected", Some(KEYCHAIN_LINE)));
    }

    #[test]
    fn no_token_entry_is_the_none_state() {
        let core = Core::new(Arc::new(FakeTg::default()));
        let gen = core.begin_launch(Stored { bot: Some("mezkaa_bot".into()), pairing: Some(pairing()), alerts: true });
        assert_eq!(core.view(NOW).state, "paired", "while the Keychain is read");
        core.say(OutText::plain("early"));
        core.finish_launch(gen, Ok(None));
        let v = core.view(NOW);
        assert_eq!((v.state.as_str(), v.trouble), ("none", None));
        assert_eq!(core.lock().pairing, None);
        assert!(texts(&core).is_empty());
        assert!(core.claim_sender().is_none());
        // no bot stored: nothing to read, "none" at once
        let core2 = Core::new(Arc::new(FakeTg::default()));
        core2.begin_launch(Stored { bot: None, pairing: Some(pairing()), alerts: true });
        assert_eq!(core2.view(NOW).state, "none");
        // a token found: the alerts written meanwhile are sent
        let core3 = Core::new(Arc::new(FakeTg::default()));
        let gen3 = core3.begin_launch(Stored { bot: Some("mezkaa_bot".into()), pairing: Some(pairing()), alerts: true });
        core3.say(OutText::plain("early"));
        core3.finish_launch(gen3, Ok(Some(TOKEN.into())));
        assert_eq!(texts(&core3), vec!["early"]);
        assert!(core3.claim_sender().is_some());
    }

    #[test]
    fn a_keychain_answer_after_connect_or_disconnect_is_ignored() {
        let core = Core::new(Arc::new(FakeTg::default()));
        let gen = core.begin_launch(Stored { bot: Some("old_bot".into()), pairing: Some(pairing()), alerts: true });
        core.forget();
        core.finish_launch(gen, Ok(Some(TOKEN.into())));
        assert_eq!(core.view(NOW).state, "none");
    }

    #[test]
    fn a_message_refused_five_times_by_the_server_is_dropped() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("a"));
        core.say(OutText::plain("b"));
        let t = core.claim_sender().unwrap();
        let mut backoff = crate::telegram::BACKOFF_FIRST;
        let e502 = || Err(TgError::Refused { code: 502, description: "Bad Gateway".into() });
        tg.sends.lock().unwrap().extend((0..5).map(|_| e502()));
        for want in [5, 10, 20, 40] {
            assert_eq!(core.send_step(t, &mut backoff, &h), SendStep::Wait(want));
            assert_eq!(texts(&core), vec!["a", "b"]);
        }
        assert_eq!(core.send_step(t, &mut backoff, &h), SendStep::Wait(1), "the fifth refusal drops it");
        assert_eq!(texts(&core), vec!["b"]);
        assert_eq!(core.send_step(t, &mut backoff, &h), SendStep::Wait(1));
        assert_eq!(*tg.sent.lock().unwrap(), vec!["a", "a", "a", "a", "a", "b"]);
    }

    #[test]
    fn a_network_failure_is_retried_without_a_cap() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("a"));
        let t = core.claim_sender().unwrap();
        let mut backoff = crate::telegram::BACKOFF_FIRST;
        tg.sends.lock().unwrap().extend((0..20).map(|_| Err(TgError::Network)));
        for _ in 0..20 {
            assert!(matches!(core.send_step(t, &mut backoff, &h), SendStep::Wait(n) if n >= 5));
            assert_eq!(texts(&core), vec!["a"]);
        }
        assert_eq!(backoff, 60);
    }

    #[test]
    fn nothing_is_queued_after_the_token_was_refused() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("a"));
        core.say(OutText::plain("b"));
        assert_eq!(sent_once(&tg, &core, &h, Err(TgError::BadToken)), SendStep::End);
        assert!(texts(&core).is_empty(), "the queue is dropped");
        core.say(OutText::plain("c"));
        core.alert(Outgoing { msg: OutText::plain("d"), is_alert: true, allowed_url: None, late: None });
        assert!(texts(&core).is_empty());
        assert_eq!(core.view(NOW).state, "paired");
        // the poller's 401 does the same
        let tg2 = Arc::new(FakeTg::default());
        let core2 = with(&tg2, true);
        core2.say(OutText::plain("a"));
        polled(&tg2, &core2, &h, Err(TgError::BadToken));
        assert!(texts(&core2).is_empty());
        core2.say(OutText::plain("b"));
        assert!(texts(&core2).is_empty());
    }

    #[test]
    fn a_panicking_handler_does_not_stop_the_batch() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = FakeHooks { now: NOW, panic_on: Some("boom"), ..Default::default() };
        let batch = vec![
            upd(1, msg(7, 7, NOW, Some("first"))),
            upd(2, msg(7, 7, NOW, Some("boom"))),
            upd(3, msg(7, 7, NOW, Some("third"))),
        ];
        assert_eq!(polled(&tg, &core, &h, Ok(batch)), PollNext::Go);
        assert_eq!(*h.asks.lock().unwrap(), vec![Ask::Question("first".into()), Ask::Question("third".into())]);
        assert_eq!(core.lock().offset, Some(4));
        assert!(!core.inner.is_poisoned());
    }

    #[test]
    fn an_instant_empty_poll_waits_a_second() {
        use crate::telegram::after_ok_poll;
        assert_eq!(after_ok_poll(0, 0), PollNext::RetryIn(1));
        assert_eq!(after_ok_poll(0, 999), PollNext::RetryIn(1));
        assert_eq!(after_ok_poll(0, 1000), PollNext::Go);
        assert_eq!(after_ok_poll(0, 25_000), PollNext::Go);
        assert_eq!(after_ok_poll(2, 0), PollNext::Go, "updates are read at once");
    }

    #[test]
    fn a_pairing_that_cannot_be_saved_says_so() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, false);
        core.set_waiting(Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        let h = FakeHooks { now: NOW, save_fails: true, ..Default::default() };
        polled(&tg, &core, &h, Ok(vec![upd(1, msg(7, 7, NOW, Some("/start CODE")))]));
        let v = core.view(NOW);
        assert_eq!(v.state, "paired", "the pairing works for this session");
        assert_eq!(
            v.trouble.as_deref(),
            Some("Paired, but the pairing could not be saved. It will be lost when Mezkaa closes.")
        );
        // a later poll or send that works keeps the line
        polled(&tg, &core, &h, Ok(vec![]));
        sent_once(&tg, &core, &h, Ok(vec![]));
        assert!(core.view(NOW).trouble.is_some());
    }

    #[test]
    fn a_strangers_message_leaves_sending_stopped() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("a"));
        sent_once(&tg, &core, &h, Err(TgError::Blocked));
        assert!(core.lock().stopped);
        polled(&tg, &core, &h, Ok(vec![upd(1, msg(8, 8, NOW, Some("status"))), upd(2, msg(8, 8, NOW - 300, Some("x")))]));
        assert!(core.lock().stopped);
        core.say(OutText::plain("b"));
        assert!(texts(&core).is_empty());
    }

    #[test]
    fn a_pairing_mid_batch_judges_the_later_messages_against_it() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, false);
        core.set_waiting(Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        let h = hooks();
        let batch = vec![
            upd(1, msg(7, 7, NOW, Some("/start CODE"))),
            upd(2, msg(7, 7, NOW, Some("status"))),
            upd(3, msg(8, 8, NOW, Some("status"))),
        ];
        polled(&tg, &core, &h, Ok(batch));
        assert_eq!(core.lock().pairing, Some(pairing()));
        assert_eq!(*h.asks.lock().unwrap(), vec![Ask::Status], "the paired user's is answered, the stranger's dropped");
        assert_eq!(texts(&core), vec!["Paired with Mezkaa. Send status, or ask a question."]);
    }

    #[test]
    fn a_cleared_queue_is_not_popped_by_a_send_in_flight() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        core.say(OutText::plain("a"));
        core.say(OutText::plain("b"));
        let s = core.claim_sender().unwrap();
        let SendBegin::Send { head, out, .. } = core.send_begin(s, h.now_ms()) else { panic!("should send") };
        // while "a" is in flight, the test message finds the bot blocked
        let (gen, _, _) = core.begin_test().unwrap();
        core.after_test(gen, Err(TgError::Blocked)).unwrap_err();
        // the user writes again, and an answer is queued
        polled(&tg, &core, &h, Ok(vec![upd(1, msg(7, 7, NOW, Some("hi")))]));
        core.say(OutText::plain("c"));
        let mut backoff = 5;
        assert_eq!(core.send_end(s, head, &out, Ok(vec![]), &mut backoff, &h), SendStep::Wait(1));
        assert_eq!(texts(&core), vec!["c"], "the answer queued after the clear stays");
    }

    /// Connect and Disconnect each write the Keychain only while they are
    /// still the latest of the two, so the Keychain always ends as the last
    /// one left it; a 401 between them changes nothing here.
    #[test]
    fn a_keychain_write_of_a_superseded_account_change_is_skipped() {
        let core = Core::new(Arc::new(FakeTg::default()));
        let w = || Waiting { code: "CODE".into(), expires_at: NOW + 600 };
        let connected = core.connected(TOKEN.into(), "mezkaa_bot".into(), w());
        assert_eq!(core.key_if_current(connected, || 1), Some(1));
        core.lock().bad_token();
        assert_eq!(core.key_if_current(connected, || 2), Some(2), "a 401 is no account change");
        let gone = core.forget();
        assert_eq!(core.key_if_current(connected, || 3), None, "the Connect was overtaken");
        assert_eq!(core.key_if_current(gone, || 4), Some(4));
        let again = core.connected(TOKEN.into(), "mezkaa_bot".into(), w());
        assert_eq!(core.key_if_current(gone, || 5), None, "the Disconnect was overtaken");
        assert_eq!(core.key_if_current(again, || 6), Some(6));
    }

    #[test]
    fn help_text_is_the_three_lines() {
        assert_eq!(
            help_text().text,
            "status: where every project stands\nproject <name>: switch the project your questions are about\nAnything else: a question for Mohawer"
        );
    }

    // ---- final fix wave ----

    fn notice_at(ts_ms: u64) -> Notification {
        Notification {
            id: "n1".into(),
            ts_ms,
            story: String::new(),
            title: "Done".into(),
            reason: "All fine".into(),
            tried: vec![],
            options: vec![],
            read: false,
            report: None,
            kind: "run_finished".into(),
            feature: None,
            url: None,
            session: None,
            allow_path: None,
            engines: vec![],
            waits_for: vec![],
            answered: None,
            unfinished: vec![],
        }
    }

    /// Whether an alert shows its time is decided when it is sent: queued at
    /// t and sent at t + 121 s it carries the notice's time on line 2; sent
    /// at t + 119 s it does not. The text sent is the text the link check reads.
    #[test]
    fn an_alert_shows_its_time_when_it_is_sent_late() {
        for (age, timed) in [(121, true), (119, false)] {
            let tg = Arc::new(FakeTg::default());
            let core = with(&tg, true);
            let h = hooks();
            let t_ms = (NOW - age) as u64 * 1000;
            core.alert(crate::telegram::alert_out("Tidepool", &notice_at(t_ms), &[], &|_| "02:51".to_string(), None));
            let s = core.claim_sender().unwrap();
            let SendBegin::Send { out, .. } = core.send_begin(s, h.now_ms()) else { panic!("should send") };
            assert_eq!(out.msg.text.lines().nth(1).unwrap().starts_with("02:51 · "), timed, "{age}: {}", out.msg.text);
            assert_eq!(sent_once(&tg, &core, &h, Ok(vec![])), SendStep::Wait(1));
            let sent = tg.sent.lock().unwrap()[0].clone();
            assert_eq!(sent, out.msg.text, "the sent text is the one checked");
            let want = if timed { "02:51 · All fine" } else { "All fine" };
            assert_eq!(sent.lines().nth(1).unwrap(), want, "{age}");
        }
        // a message that is not an alert is sent as queued
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        core.say(OutText::plain("an answer"));
        let s = core.claim_sender().unwrap();
        let SendBegin::Send { out, .. } = core.send_begin(s, u64::MAX) else { panic!("should send") };
        assert_eq!(*out, Outgoing { msg: OutText::plain("an answer"), is_alert: false, allowed_url: None, late: None });
    }

    fn answer() -> Message {
        Message {
            id: 1,
            chat_id: 1,
            role: "mohawer".into(),
            text: "the answer".into(),
            engine: String::new(),
            state: "complete".into(),
            error: None,
            actions: vec![],
            created_at: 0,
            idea_off: false,
        }
    }

    /// A phone question's answer goes only to the account it was asked from:
    /// after Disconnect and a new pairing, the old turn's end queues nothing.
    #[test]
    fn a_late_answer_does_not_reach_a_newly_paired_account() {
        // without an account change the answer is queued as before
        let core = with(&Arc::new(FakeTg::default()), true);
        let ended = Arc::new(AtomicBool::new(false));
        let hook = phone_hook(core.clone(), core.lock().gen, ended.clone(), None);
        hook(&answer(), Ended::Normal);
        assert_eq!(texts(&core), vec!["the answer"]);
        assert!(ended.load(Ordering::SeqCst));
        // asked, then Disconnect, Connect and a new pairing, then the end
        let core = with(&Arc::new(FakeTg::default()), true);
        let ended = Arc::new(AtomicBool::new(false));
        let hook = phone_hook(core.clone(), core.lock().gen, ended.clone(), None);
        core.forget();
        core.connected(TOKEN.into(), "mezkaa_bot".into(), Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        core.lock().pairing = Some(pairing());
        hook(&answer(), Ended::Normal);
        assert!(texts(&core).is_empty(), "nothing goes to the new account");
        assert!(ended.load(Ordering::SeqCst), "the typing sign still ends");
    }

    #[test]
    fn typing_does_not_start_for_an_older_generation() {
        let core = with(&Arc::new(FakeTg::default()), true);
        let asked = core.lock().gen;
        assert_eq!(core.typing_target(asked).map(|(g, _, c)| (g, c)), Some((asked, 7)));
        core.forget();
        core.connected(TOKEN.into(), "mezkaa_bot".into(), Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        core.lock().pairing = Some(pairing());
        assert!(core.typing_target(asked).is_none());
    }

    // ---- answers from the phone (Task 12) ----

    use crate::telegram::{tap_data, TapCode};
    use crate::telegram_api::Tap;

    const R1: &str = "RRRRRRRRRRRRRRR1";
    const R2: &str = "RRRRRRRRRRRRRRR2";
    const OFFER1: &str = "OFFER00000000001";
    const EXPIRED: &str = "That offer has expired. Reply to the alert again.";

    /// The app's side of taps and replies, in production's shape: `answer`
    /// and `again` tell their line the way `AppAnswers::tell_result` and
    /// `tell_again` do for an answer from Telegram (`answer_result`, that is
    /// `Core::tell_line`, which the worker carries out with the notice's
    /// row), and the line reaches the tap handler only as the returned outcome.
    #[derive(Default)]
    struct FakePhone {
        log: Arc<Mutex<Vec<String>>>,
        rows: Mutex<Vec<AlertRow>>,
        notices: Mutex<Vec<Notification>>,
        /// Notices that are no longer their ticket's latest parked notice.
        moved: Mutex<Vec<String>>,
        /// `answer` refuses ("not offered"), leaving the notice open.
        refuse: bool,
        /// What `again` gives (`Started` when unset).
        again_gives: Mutex<Option<Again>>,
        threads: Mutex<Vec<(std::thread::ThreadId, Option<String>)>>,
        core: Mutex<Option<Weak<Core>>>,
        /// Itself, for the settling it hands to the worker.
        me: Mutex<Option<Weak<FakePhone>>>,
        /// The phone's current project (piece 1's `project <name>`).
        stored: Option<i64>,
        /// Every row lookup by notice: the lines queued then, and the thread.
        looked_up: Mutex<Vec<(usize, Option<String>)>>,
        /// `answer` is accepted but its own Start is refused with this.
        start_refused: Mutex<Option<String>>,
        /// The notices whose accepted answer still waits (`answer_waits`).
        waits: Mutex<Vec<String>>,
        /// What `retry_start` gives; unset: the Start runs (`Told`, "Started a run").
        retry_gives: Mutex<Option<Retry>>,
    }

    impl FakePhone {
        fn core(&self) -> Option<Arc<Core>> {
            self.core.lock().unwrap().clone().and_then(|w| w.upgrade())
        }
        fn entered(&self, call: String) {
            if let Some(core) = self.core() {
                let free = core.inner.try_lock().is_ok() && core.writes.try_lock().is_ok();
                assert!(free, "{call} with a lock of the state held");
            }
            let t = std::thread::current();
            self.threads.lock().unwrap().push((t.id(), t.name().map(str::to_string)));
            self.log.lock().unwrap().push(call);
        }
        fn mark(&self, id: &str, note: Option<String>) {
            for n in self.notices.lock().unwrap().iter_mut().filter(|n| n.id == id) {
                let from = crate::answers::Source::Telegram;
                n.answered = Some(crate::answers::Answered { kind: AnswerKind::Retry, note: note.clone(), from, ts_ms: 0 });
            }
        }
        /// As `AppAnswers::tell_result` / `tell_again` for an answer from
        /// Telegram: the line, then the settling (`settled`) of any answer.
        fn tell(&self, notice_id: &str, line: &str) {
            self.tell_with(notice_id, line, false);
        }
        /// `tell`, the line offering "Try again" when `retry` (`answer_run::to_phone`).
        fn tell_with(&self, notice_id: &str, line: &str, retry: bool) {
            if let (Some(core), Some(me)) = (self.core(), self.me()) {
                core.tell_line(3, notice_id, line, retry, &|_| me.clone());
                self.settle(&core, notice_id);
            }
        }
        fn me(&self) -> Option<Arc<FakePhone>> {
            self.me.lock().unwrap().clone().and_then(|w| w.upgrade())
        }
        /// As `telegram_run::settled` (what `tell_result` calls for every answer).
        fn settle(&self, core: &Core, notice_id: &str) {
            if let Some(me) = self.me() {
                core.settle(3, notice_id, &|_| me.clone());
            }
        }
        fn acts(&self) -> Vec<String> {
            let log = self.log.lock().unwrap();
            log.iter()
                .filter(|l| l.starts_with("answer:") || *l == "again" || *l == "retry" || l.starts_with("ask:"))
                .cloned()
                .collect()
        }
    }

    impl PhoneDeps for FakePhone {
        fn statuses(&self) -> Vec<ProjectStatus> {
            [(3, "Tidepool"), (1, "Alpha")]
                .into_iter()
                .map(|(id, name)| ProjectStatus {
                    id,
                    name: name.into(),
                    mode: "stopped".into(),
                    running: 0,
                    queued: 0,
                    last_end: None,
                    needs: vec![],
                    done: 0,
                    total: 0,
                })
                .collect()
        }
        fn stored_project(&self) -> Option<i64> {
            self.stored
        }
        fn store_project(&self, id: i64) -> Result<(), String> {
            self.log.lock().unwrap().push(format!("store:{id}"));
            Ok(())
        }
        fn last_selected(&self) -> Option<i64> {
            None
        }
        fn chat_for(&self, group: i64, _fresh: bool) -> Result<i64, String> {
            Ok(group * 10)
        }
        fn ask(&self, chat_id: i64, text: &str, _prefix: Option<String>) -> Result<(), String> {
            self.entered(format!("ask:{chat_id}:{text}"));
            Ok(())
        }
        fn say(&self, m: OutText) {
            self.log.lock().unwrap().push(format!("say:{}", m.text));
        }
        fn answer(&self, row: &AlertRow, kind: AnswerKind, note: Option<String>) -> Outcome {
            self.entered(format!("answer:{kind:?}:{note:?}"));
            let refused = self.start_refused.lock().unwrap().clone();
            let o = if self.moved.lock().unwrap().contains(&row.notice_id) {
                Outcome::MovedOn
            } else if self.refuse {
                Outcome::Refused { why: format!("That answer is not offered for {}.", row.story) }
            } else if let Some(why) = refused {
                self.mark(&row.notice_id, note);
                self.waits.lock().unwrap().push(row.notice_id.clone());
                Outcome::NotStarted { why }
            } else {
                self.mark(&row.notice_id, note);
                Outcome::Started
            };
            let retry = matches!(o, Outcome::NotStarted { .. });
            self.tell_with(&row.notice_id, &crate::answer_run::line(&row.story, &o), retry);
            o
        }
        fn retry_start(&self, row: &AlertRow) -> Retry {
            self.entered("retry".into());
            if let Some(r) = self.retry_gives.lock().unwrap().clone() {
                return r;
            }
            self.waits.lock().unwrap().retain(|n| *n != row.notice_id);
            self.tell(&row.notice_id, &crate::answer_run::line(&row.story, &Outcome::Started));
            Retry::Told
        }
        fn answer_waits(&self, row: &AlertRow) -> bool {
            self.waits.lock().unwrap().contains(&row.notice_id)
        }
        fn again(&self, row: &AlertRow) -> Again {
            self.entered("again".into());
            let a = self.again_gives.lock().unwrap().clone().unwrap_or(Again::Started);
            if a == Again::Started {
                self.mark(&row.notice_id, None);
            }
            self.tell(&row.notice_id, &crate::answer_run::again_line(&a));
            a
        }
        fn alert_row(&self, r: &str) -> Option<AlertRow> {
            self.rows.lock().unwrap().iter().find(|x| x.r#ref == r).cloned()
        }
        fn alert_row_by_message(&self, id: i64) -> Option<AlertRow> {
            self.rows.lock().unwrap().iter().find(|x| x.message_id == Some(id)).cloned()
        }
        fn alert_row_by_notice(&self, group_id: i64, notice_id: &str) -> Option<AlertRow> {
            // How many lines were queued when this was asked, and on which thread.
            if let Some(core) = self.core() {
                let queued = core.lock().queue_texts().len();
                self.looked_up.lock().unwrap().push((queued, std::thread::current().name().map(str::to_string)));
            }
            self.rows.lock().unwrap().iter().rev().find(|x| x.group_id == group_id && x.notice_id == notice_id).cloned()
        }
        fn notice(&self, row: &AlertRow) -> Option<Notification> {
            self.notices.lock().unwrap().iter().find(|n| n.id == row.notice_id).cloned()
        }
        fn is_latest(&self, row: &AlertRow) -> bool {
            !self.moved.lock().unwrap().contains(&row.notice_id)
        }
    }

    fn parked_notice(id: &str) -> Notification {
        Notification {
            id: id.into(),
            story: "S-1".into(),
            title: "Add the cache".into(),
            reason: "Checks failed".into(),
            kind: "parked".into(),
            allow_path: Some("~/Library/Caches/x".into()),
            engines: vec!["codex".into(), "claude".into()],
            ..notice_at(NOW as u64 * 1000)
        }
    }

    fn stopped_notice(id: &str) -> Notification {
        Notification {
            id: id.into(),
            title: "Mezkaa stopped: time limit reached".into(),
            reason: "The time limit was reached; nothing more was started.".into(),
            kind: "run_stopped".into(),
            session: Some("s1".into()),
            ..notice_at(NOW as u64 * 1000)
        }
    }

    fn row_of(r: &str, notice: &str, kind: &str, message_id: Option<i64>) -> AlertRow {
        let story = if kind == "parked" { "S-1" } else { "" };
        AlertRow {
            r#ref: r.into(),
            group_id: 3,
            notice_id: notice.into(),
            story: story.into(),
            kind: kind.into(),
            message_id,
            sent_ms: 0,
        }
    }

    /// Paired, the worker running; a parked notice `n1` whose alert (R1) is
    /// message 50 and a stopped run's notice `n2` whose alert (R2) is 51.
    fn answering(phone: FakePhone) -> (Arc<FakeTg>, Arc<Core>, FakeHooks, Arc<FakePhone>) {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        start_worker(&core);
        let phone = Arc::new(FakePhone { log: tg.log.clone(), ..phone });
        *phone.core.lock().unwrap() = Some(Arc::downgrade(&core));
        *phone.me.lock().unwrap() = Some(Arc::downgrade(&phone));
        phone.rows.lock().unwrap().extend([row_of(R1, "n1", "parked", Some(50)), row_of(R2, "n2", "run_stopped", Some(51))]);
        phone.notices.lock().unwrap().extend([parked_notice("n1"), stopped_notice("n2")]);
        let h = FakeHooks { now: NOW, phone: Some(phone.clone()), ..Default::default() };
        (tg, core, h, phone)
    }

    fn tap(id: i64, from: i64, message_id: i64, data: &str) -> Update {
        let t = Tap { id: format!("q{id}"), from_id: from, chat_id: Some(7), message_id: Some(message_id), data: Some(data.into()) };
        Update { update_id: id, message: None, tap: Some(t) }
    }

    fn reply(id: i64, to: i64, text: &str) -> Update {
        let mut m = msg(7, 7, NOW, Some(text));
        m.reply_to = Some(to);
        upd(id, m)
    }

    /// One poll, then everything handed to the worker is done: the taps,
    /// then the lines and settles they handed over in turn.
    fn tapped(tg: &FakeTg, core: &Core, h: &FakeHooks, updates: Vec<Update>) {
        polled(tg, core, h, Ok(updates));
        core.flush();
        core.flush();
    }

    /// Sends everything queued; what went out.
    fn drain(tg: &FakeTg, core: &Core, h: &FakeHooks) -> Vec<OutText> {
        let before = tg.msgs.lock().unwrap().len();
        let s = core.claim_sender().unwrap_or_else(|| core.lock().sender.unwrap());
        let mut backoff = crate::telegram::BACKOFF_FIRST;
        while matches!(core.send_step(s, &mut backoff, h), SendStep::Wait(_)) {}
        tg.msgs.lock().unwrap()[before..].to_vec()
    }

    fn log(tg: &FakeTg) -> Vec<String> {
        tg.log.lock().unwrap().clone()
    }

    fn take_log(tg: &FakeTg) -> Vec<String> {
        std::mem::take(&mut *tg.log.lock().unwrap())
    }

    #[test]
    fn a_parked_alert_is_queued_with_buttons_and_its_row() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        let rows = Mutex::new(Vec::<AlertRow>::new());
        let add = |row: &AlertRow| {
            rows.lock().unwrap().push(row.clone());
            Ok(())
        };
        let queue = |n: &Notification, r: &str, add_row: &dyn Fn(&AlertRow) -> Result<(), String>| {
            let r = r.to_string();
            let out = |x: Option<&str>| telegram::alert_out("Tidepool", n, &[], &|_| "02:51".into(), x);
            core.alert_with(3, n, 123, &|| Some(r.clone()), &out, add_row);
        };
        queue(&parked_notice("n1"), R1, &add);
        assert_eq!(
            *rows.lock().unwrap(),
            vec![AlertRow {
                r#ref: R1.into(),
                group_id: 3,
                notice_id: "n1".into(),
                story: "S-1".into(),
                kind: "parked".into(),
                message_id: None,
                sent_ms: 123,
            }]
        );
        let sent = drain(&tg, &core, &h);
        let labels: Vec<&str> = sent[0].buttons.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(labels, ["Try again", "Allow once", "Use Codex", "Use Claude"]);
        assert!(sent[0].buttons.iter().all(|b| b.data.starts_with(&format!("a:{R1}:"))));
        assert!(sent[0].text.ends_with("Reply to this message to try again with a note."), "{}", sent[0].text);
        // a row that cannot be written: the alert goes without buttons
        queue(&parked_notice("n3"), R2, &|_| Err("disk full".into()));
        let sent = drain(&tg, &core, &h);
        assert!(sent[0].buttons.is_empty() && !sent[0].text.contains("Reply to this message"));
        // a ticket that waits for another: no row, no buttons, the ticket to answer named
        let waits = Notification { waits_for: vec!["S-0".into()], ..parked_notice("n4") };
        queue(&waits, "RRRRRRRRRRRRRRR4", &add);
        let sent = drain(&tg, &core, &h);
        assert!(sent[0].buttons.is_empty());
        assert!(sent[0].text.ends_with("Answer S-0 first."), "{}", sent[0].text);
        assert_eq!(rows.lock().unwrap().len(), 1);
        // a stopped run: its row and "Start again"
        queue(&stopped_notice("n2"), "RRRRRRRRRRRRRRR5", &add);
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent[0].buttons.len(), 1);
        assert_eq!(sent[0].buttons[0].text, "Start again");
        assert_eq!(rows.lock().unwrap()[1].kind, "run_stopped");
        // another kind of notice: no row, no buttons
        queue(&notice_at(NOW as u64 * 1000), "RRRRRRRRRRRRRRR6", &add);
        assert!(drain(&tg, &core, &h)[0].buttons.is_empty());
        assert_eq!(rows.lock().unwrap().len(), 2);
        // "New comments": no row a tap could refer to, no buttons
        let comments = Notification { kind: "pr_comments".into(), title: "2 new comments: F".into(), ..notice_at(NOW as u64 * 1000) };
        queue(&comments, "RRRRRRRRRRRRRRR8", &add);
        let sent = drain(&tg, &core, &h);
        assert!(sent[0].buttons.is_empty() && sent[0].text.starts_with("💬 "), "{}", sent[0].text);
        assert_eq!(rows.lock().unwrap().len(), 2);
        // an alert that is not queued writes no row
        core.set_alerts(false);
        queue(&parked_notice("n7"), "RRRRRRRRRRRRRRR7", &add);
        assert!(texts(&core).is_empty());
        assert_eq!(rows.lock().unwrap().len(), 2);
        assert!(tg.held.lock().unwrap().is_empty());
    }

    #[test]
    fn the_message_id_is_stored_after_the_send() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let h = hooks();
        let n = parked_notice("n1");
        let out = |x: Option<&str>| telegram::alert_out("Tidepool", &n, &[], &|_| "02:51".into(), x);
        core.alert_with(3, &n, 0, &|| Some(R1.into()), &out, &|_| Ok(()));
        core.say(OutText::plain("an answer"));
        let pr = Notification { kind: "pr_failed".into(), ..notice_at(NOW as u64 * 1000) };
        let pr_out = |x: Option<&str>| telegram::alert_out("Tidepool", &pr, &[], &|_| "02:51".into(), x);
        core.alert_with(3, &pr, 0, &|| Some(R2.into()), &pr_out, &|_| Ok(()));
        tg.ids.lock().unwrap().extend([77, 78, 79]);
        assert_eq!(drain(&tg, &core, &h).len(), 3);
        let gen = core.lock().gen;
        assert_eq!(*h.sent_ids.lock().unwrap(), vec![(gen, R1.to_string(), 77)], "only the alert with buttons");
    }

    #[test]
    fn a_tap_is_acknowledged_then_answered_then_its_buttons_cleared_and_the_line_replied() {
        let (tg, core, h, _phone) = answering(FakePhone::default());
        tapped(&tg, &core, &h, vec![tap(1, 7, 50, &tap_data(R1, &TapCode::Retry))]);
        assert_eq!(log(&tg), ["answer_tap:q1", "answer:Retry:None", "clear_buttons:50"]);
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 1, "the line reaches the phone once, by one path: {sent:?}");
        assert_eq!((sent[0].text.as_str(), sent[0].reply_to), ("Started a run for S-1.", Some(50)));
        assert!(tg.held.lock().unwrap().is_empty(), "no lock is held across a call");
    }

    #[test]
    fn a_tap_is_not_carried_out_on_the_pollers_thread() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        tapped(&tg, &core, &h, vec![tap(1, 7, 50, &tap_data(R1, &TapCode::Retry)), tap(2, 7, 51, &tap_data(R2, &TapCode::Again))]);
        let threads = phone.threads.lock().unwrap().clone();
        assert_eq!(threads.len(), 2);
        let poller = std::thread::current().id();
        assert!(threads.iter().all(|(id, _)| *id != poller), "never on the poller's thread");
        assert!(threads.iter().all(|(_, name)| name.as_deref() == Some("telegram-work")));
        assert_eq!(threads[0].0, threads[1].0, "one long-lived worker");
        assert_eq!(phone.acts(), ["answer:Retry:None", "again"], "in order");
    }

    #[test]
    fn a_second_tap_on_an_answered_notice_does_nothing_more() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        tapped(&tg, &core, &h, vec![tap(1, 7, 50, &tap_data(R1, &TapCode::Retry))]);
        assert_eq!(drain(&tg, &core, &h).len(), 1);
        take_log(&tg);
        // a double tap, or Telegram delivering it again after a restart
        tapped(&tg, &core, &h, vec![tap(2, 7, 50, &tap_data(R1, &TapCode::Allow))]);
        assert_eq!(log(&tg), ["answer_tap:q2", "clear_buttons:50"], "acknowledged, the buttons cleared, nothing more");
        assert!(drain(&tg, &core, &h).is_empty(), "no second line");
        assert!(phone.acts().is_empty(), "no second run");
        assert_eq!(phone.threads.lock().unwrap().len(), 1, "the app was asked once");
    }

    #[test]
    fn a_tap_with_an_unknown_reference_does_nothing() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        tapped(&tg, &core, &h, vec![tap(1, 7, 50, &tap_data("XXXXXXXXXXXXXXXX", &TapCode::Retry))]);
        // and taps that are not the paired account's: a stranger, another chat, no chat
        let mut no_chat = tap(4, 7, 50, &tap_data(R1, &TapCode::Retry));
        no_chat.tap.as_mut().unwrap().chat_id = None;
        let mut other_chat = tap(3, 7, 50, &tap_data(R1, &TapCode::Retry));
        other_chat.tap.as_mut().unwrap().chat_id = Some(8);
        tapped(&tg, &core, &h, vec![tap(2, 8, 50, &tap_data(R1, &TapCode::Retry)), other_chat, no_chat]);
        assert!(log(&tg).is_empty(), "no answer at all, not even the acknowledgement: {:?}", log(&tg));
        assert!(phone.acts().is_empty());
        assert!(texts(&core).is_empty());
        assert_eq!(core.lock().offset, Some(5));
    }

    #[test]
    fn a_refused_answer_leaves_the_buttons() {
        let (tg, core, h, phone) = answering(FakePhone { refuse: true, ..Default::default() });
        tapped(&tg, &core, &h, vec![tap(1, 7, 50, &tap_data(R1, &TapCode::Retry))]);
        assert_eq!(log(&tg), ["answer_tap:q1", "answer:Retry:None"], "no clear: the other buttons stay usable");
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].text.as_str(), sent[0].reply_to), ("That answer is not offered for S-1.", Some(50)));
        // a notice that moved on loses its buttons
        phone.moved.lock().unwrap().push("n1".into());
        take_log(&tg);
        tapped(&tg, &core, &h, vec![tap(2, 7, 50, &tap_data(R1, &TapCode::Retry))]);
        assert_eq!(log(&tg), ["answer_tap:q2", "answer:Retry:None", "clear_buttons:50"]);
        assert_eq!(drain(&tg, &core, &h)[0].text, "S-1 has moved on. Nothing was done.");
    }

    #[test]
    fn the_engine_of_a_tap_is_the_stored_notices() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        tapped(&tg, &core, &h, vec![tap(1, 7, 50, &tap_data(R1, &TapCode::Engine(5)))]);
        assert_eq!(log(&tg), ["answer_tap:q1"], "no engine there: nothing");
        tapped(&tg, &core, &h, vec![tap(2, 7, 50, &tap_data(R1, &TapCode::Engine(1)))]);
        assert_eq!(phone.acts(), ["answer:Engine(\"claude\"):None"]);
        // an answer's code on a stopped run's alert, or "Start again" on a parked one: nothing
        let (tg, core, h, phone) = answering(FakePhone::default());
        tapped(&tg, &core, &h, vec![tap(1, 7, 51, &tap_data(R2, &TapCode::Retry)), tap(2, 7, 50, &tap_data(R1, &TapCode::Again))]);
        assert!(phone.acts().is_empty());
        assert_eq!(log(&tg), ["answer_tap:q1", "answer_tap:q2"]);
    }

    #[test]
    fn a_reply_to_a_parked_alert_asks_first() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        polled(&tg, &core, &h, Ok(vec![reply(1, 50, "use the cache in ~/x")]));
        assert!(h.asks.lock().unwrap().is_empty(), "not a question");
        assert!(phone.acts().is_empty(), "nothing carried out yet");
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].text, "Try S-1 again with this note?\n\nuse the cache in ~/x");
        assert_eq!(sent[0].reply_to, Some(50));
        let data: Vec<&str> = sent[0].buttons.iter().map(|b| b.data.as_str()).collect();
        assert_eq!(data, [tap_data(OFFER1, &TapCode::NoteYes), tap_data(OFFER1, &TapCode::NoteAsk)]);
        assert_eq!(core.lock().offers.len(), 1);
    }

    #[test]
    fn the_confirming_tap_sends_the_whole_text_as_the_note() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        let text = format!("{}!", "a long note ".repeat(30));
        polled(&tg, &core, &h, Ok(vec![reply(1, 50, &text)]));
        drain(&tg, &core, &h);
        tapped(&tg, &core, &h, vec![tap(2, 7, 60, &tap_data(OFFER1, &TapCode::NoteYes))]);
        assert_eq!(
            log(&tg),
            ["answer_tap:q2".to_string(), "clear_buttons:60".into(), format!("answer:Retry:Some({text:?})"), "clear_buttons:50".into()]
        );
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].text.as_str(), sent[0].reply_to), ("Started a run for S-1.", Some(50)));
        assert!(core.lock().offers.is_empty());
        assert_eq!(phone.acts().len(), 1);
    }

    #[test]
    fn ask_mohawer_instead_starts_a_chat_turn_and_moves_no_ticket() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        polled(&tg, &core, &h, Ok(vec![reply(1, 50, "why did it fail?")]));
        drain(&tg, &core, &h);
        tapped(&tg, &core, &h, vec![tap(2, 7, 60, &tap_data(OFFER1, &TapCode::NoteAsk))]);
        assert_eq!(phone.acts(), ["ask:30:About S-1 \"Add the cache\" (parked: Checks failed): why did it fail?"], "a question about the alert's project, naming its ticket");
        assert!(log(&tg).contains(&"clear_buttons:60".to_string()));
        assert!(!log(&tg).contains(&"clear_buttons:50".to_string()), "the alert keeps its buttons");
        assert!(phone.notices.lock().unwrap()[0].answered.is_none(), "no ticket moved");
        assert!(core.lock().offers.is_empty());
    }

    #[test]
    fn an_expired_offer_says_so() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        polled(&tg, &core, &h, Ok(vec![reply(1, 50, "a note")]));
        drain(&tg, &core, &h);
        let later = FakeHooks { now: NOW + 3600, phone: Some(phone.clone()), ..Default::default() };
        tapped(&tg, &core, &later, vec![tap(2, 7, 60, &tap_data(OFFER1, &TapCode::NoteYes))]);
        assert_eq!(log(&tg), ["answer_tap:q2", "clear_buttons:60"]);
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].text.as_str(), sent[0].reply_to), (EXPIRED, Some(60)));
        // an offer Mezkaa does not know (it quit since)
        take_log(&tg);
        tapped(&tg, &core, &h, vec![tap(3, 7, 61, &tap_data("OFFER00000000099", &TapCode::NoteAsk))]);
        assert_eq!(log(&tg), ["answer_tap:q3", "clear_buttons:61"]);
        assert_eq!(drain(&tg, &core, &h)[0].text, EXPIRED);
        // the ticket moved on since the offer
        polled(&tg, &core, &h, Ok(vec![reply(4, 50, "another note")]));
        drain(&tg, &core, &h);
        phone.moved.lock().unwrap().push("n1".into());
        tapped(&tg, &core, &h, vec![tap(5, 7, 62, &tap_data("OFFER00000000002", &TapCode::NoteYes))]);
        assert_eq!(drain(&tg, &core, &h)[0].text, EXPIRED);
        assert!(phone.acts().is_empty(), "nothing carried out");
    }

    #[test]
    fn a_reply_to_another_message_is_a_plain_question() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        polled(&tg, &core, &h, Ok(vec![reply(1, 99, "what now?"), reply(2, 51, "and this?"), reply(3, 99, "status")]));
        // a reply to an alert whose notice is answered
        phone.mark("n1", None);
        polled(&tg, &core, &h, Ok(vec![reply(4, 50, "too late?")]));
        assert_eq!(
            *h.asks.lock().unwrap(),
            vec![Ask::Question("what now?".into()), Ask::Question("and this?".into()), Ask::Status, Ask::Question("too late?".into())]
        );
        assert!(texts(&core).is_empty() && core.lock().offers.is_empty());
    }

    #[test]
    fn start_again_from_the_alert() {
        let (tg, core, h, _phone) = answering(FakePhone::default());
        tapped(&tg, &core, &h, vec![tap(1, 7, 51, &tap_data(R2, &TapCode::Again))]);
        assert_eq!(log(&tg), ["answer_tap:q1", "again", "clear_buttons:51"]);
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].text.as_str(), sent[0].reply_to), ("Started the run.", Some(51)));
        // a Start that is refused: the button stays, and works again
        let refused = Again::NotStarted { why: "Sign in to Claude".into() };
        let (tg, core, h, phone) = answering(FakePhone { again_gives: Mutex::new(Some(refused)), ..Default::default() });
        tapped(&tg, &core, &h, vec![tap(1, 7, 51, &tap_data(R2, &TapCode::Again))]);
        assert_eq!(log(&tg), ["answer_tap:q1", "again"]);
        assert_eq!(drain(&tg, &core, &h)[0].text, "The run did not start: Sign in to Claude.");
        tapped(&tg, &core, &h, vec![tap(2, 7, 51, &tap_data(R2, &TapCode::Again))]);
        assert_eq!(phone.acts(), ["again", "again"]);
        // another run since: the button goes
        let (tg, core, h, _) = answering(FakePhone { again_gives: Mutex::new(Some(Again::RunSince)), ..Default::default() });
        tapped(&tg, &core, &h, vec![tap(1, 7, 51, &tap_data(R2, &TapCode::Again))]);
        assert_eq!(log(&tg), ["answer_tap:q1", "again", "clear_buttons:51"]);
        assert_eq!(drain(&tg, &core, &h)[0].text, "A run has started since. Nothing was done.");
    }

    #[test]
    fn disconnect_clears_the_list_and_the_offers() {
        let (tg, core, h, _phone) = answering(FakePhone::default());
        polled(&tg, &core, &h, Ok(vec![reply(1, 50, "a note")]));
        let gen = core.lock().gen;
        core.note_told("n1", gen);
        let held = |c: &Core| {
            let g = c.lock();
            (g.offers.len(), g.told.len())
        };
        assert_eq!(held(&core), (1, 1));
        let cleared = AtomicBool::new(false);
        let (_, res) = core.disconnect_with(|| {
            assert!(core.writes.try_lock().is_err(), "the list is cleared under `writes`");
            cleared.store(true, Ordering::SeqCst);
            Ok(())
        });
        assert_eq!(res, Ok(()));
        assert!(cleared.load(Ordering::SeqCst));
        assert_eq!(held(&core), (0, 0));
        // a row write of the generation before it lands nowhere
        assert_eq!(core.write_if_current(gen, || 1), None);
        // Connect forgets the offers too (a new bot, perhaps a new account)
        core.connected(TOKEN.into(), "mezkaa_bot".into(), Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        core.lock().pairing = Some(pairing());
        polled(&tg, &core, &h, Ok(vec![reply(2, 50, "a note")]));
        assert_eq!(core.lock().offers.len(), 1);
        core.connected(TOKEN.into(), "mezkaa_bot".into(), Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        assert!(core.lock().offers.is_empty());
        // and quit
        core.lock().pairing = Some(pairing());
        polled(&tg, &core, &h, Ok(vec![reply(3, 50, "a note")]));
        core.quit();
        assert!(core.lock().offers.is_empty());
    }

    #[test]
    fn a_tap_read_under_an_old_generation_is_dropped() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        let gen = core.lock().gen;
        let work = |code: TapCode| TapWork {
            gen,
            r: R1.into(),
            code,
            message_id: Some(50),
            row: Some(row_of(R1, "n1", "parked", Some(50))),
            now: NOW,
            phone: phone.clone(),
        };
        // Disconnect, Connect and a new pairing between the read and the work
        core.forget();
        core.connected(TOKEN.into(), "mezkaa_bot".into(), Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        core.lock().pairing = Some(pairing());
        core.run_tap(work(TapCode::Retry));
        core.run_tap(work(TapCode::NoteYes));
        assert!(log(&tg).is_empty(), "{:?}", log(&tg));
        assert!(phone.acts().is_empty());
        // a line of an answer read under the old generation is not queued either
        core.note_told("n1", gen);
        let now = core.lock().gen;
        core.answer_line(now, "n1", Some(&row_of(R1, "n1", "parked", Some(50))), "S-1 is going back into the run.", false);
        assert!(texts(&core).is_empty());
        // the same through the poller: a tap read just before the generation moved
        let t = core.claim_poller(NOW).unwrap();
        let PollBegin::Call(_, _) = core.poll_begin(t, NOW) else { panic!("should poll") };
        core.forget();
        let mut backoff = 5;
        core.poll_end(t, Ok(vec![tap(9, 7, 50, &tap_data(R1, &TapCode::Retry))]), &mut backoff, &h);
        core.flush();
        assert!(log(&tg).is_empty() && phone.acts().is_empty());
        // a note offer made under one generation is gone under the next
        let (tg, core, h, phone) = answering(FakePhone::default());
        polled(&tg, &core, &h, Ok(vec![reply(1, 50, "a note")]));
        drain(&tg, &core, &h);
        core.lock().gen += 1;
        tapped(&tg, &core, &h, vec![tap(2, 7, 60, &tap_data(OFFER1, &TapCode::NoteYes))]);
        assert!(phone.acts().is_empty(), "{:?}", phone.acts());
        assert_eq!(drain(&tg, &core, &h)[0].text, EXPIRED);
    }

    #[test]
    fn a_later_line_of_an_answer_replies_to_its_alert() {
        let tg = Arc::new(FakeTg::default());
        let core = with(&tg, true);
        let gen = core.lock().gen;
        let line = "S-1 will go in when the current run has ended.";
        // after a restart (nothing remembered): the row says where
        core.answer_line(gen, "n1", Some(&row_of(R1, "n1", "parked", Some(50))), line, false);
        core.answer_line(gen, "n1", Some(&row_of(R1, "n1", "parked", None)), line, false);
        // no row and nothing remembered: the list was cleared (Disconnect): nothing
        core.answer_line(gen, "n9", None, line, false);
        // remembered under this generation, the row gone: a plain message
        core.note_told("n8", gen);
        core.answer_line(gen, "n8", None, line, false);
        let q: Vec<(String, Option<i64>)> = drain(&tg, &core, &hooks()).into_iter().map(|m| (m.text, m.reply_to)).collect();
        assert_eq!(q, vec![(line.to_string(), Some(50)), (line.to_string(), None), (line.to_string(), None)]);
    }

    // ---- follow-up 1 ----

    /// Spec §7.6: an answer given in the app removes the alert's buttons,
    /// once, on the worker thread; the caller only hands it over.
    #[test]
    fn an_app_answer_clears_the_alerts_buttons_once() {
        let (tg, core, _h, phone) = answering(FakePhone::default());
        // the app answered n1 (its notice is marked), then told it twice
        // (a waiting answer's first line and its later one)
        phone.mark("n1", None);
        let me = phone.clone();
        let caller = std::thread::current().name().map(str::to_string);
        core.settle(3, "n1", &|_| me.clone());
        core.settle(3, "n1", &|_| me.clone());
        core.flush();
        assert_eq!(log(&tg), ["clear_buttons:50"], "cleared once");
        let threads = tg.clear_threads.lock().unwrap().clone();
        assert_eq!(threads, [Some("telegram-work".to_string())], "never on the calling thread");
        assert_ne!(threads[0], caller);
        // a refused Start again (its mark taken off again) leaves the button
        core.settle(3, "n2", &|_| me.clone());
        // no row, or a row whose message id is unknown: nothing
        core.settle(3, "n9", &|_| me.clone());
        phone.rows.lock().unwrap().push(row_of("RRRRRRRRRRRRRRR3", "n3", "parked", None));
        phone.notices.lock().unwrap().push(parked_notice("n3"));
        phone.mark("n3", None);
        core.settle(3, "n3", &|_| me.clone());
        // a notice that moved on loses its buttons too
        phone.rows.lock().unwrap().push(row_of("RRRRRRRRRRRRRRR4", "n4", "parked", Some(54)));
        phone.notices.lock().unwrap().push(parked_notice("n4"));
        phone.moved.lock().unwrap().push("n4".into());
        core.settle(3, "n4", &|_| me.clone());
        core.flush();
        assert_eq!(log(&tg), ["clear_buttons:50", "clear_buttons:54"]);
        assert!(texts(&core).is_empty(), "no line of its own");
    }

    #[test]
    fn settling_under_another_generation_or_without_a_worker_does_nothing() {
        let (tg, core, _h, phone) = answering(FakePhone::default());
        phone.mark("n1", None);
        let me = phone.clone();
        let gen = core.lock().gen;
        core.forget();
        core.connected(TOKEN.into(), "mezkaa_bot".into(), Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        core.lock().pairing = Some(pairing());
        core.run_settle(SettleWork { gen, group_id: 3, notice_id: "n1".into(), phone: me.clone() });
        assert!(log(&tg).is_empty());
        // no worker: nothing is handed, nothing waits, no call is made
        let tg2 = Arc::new(FakeTg::default());
        let core2 = with(&tg2, true);
        core2.settle(3, "n1", &|_| me.clone());
        assert!(log(&tg2).is_empty());
        // not paired: nothing
        let core3 = with(&Arc::new(FakeTg::default()), false);
        start_worker(&core3);
        core3.settle(3, "n1", &|_| me.clone());
        core3.flush();
    }

    /// A run's thread tells a line and then settles (`AppAnswers::tell_result`):
    /// both only go to the worker, which looks the row up and queues the line
    /// before it carries out the settle.
    #[test]
    fn a_line_and_its_settle_reach_the_worker_in_order() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        phone.mark("n1", None);
        let me = phone.clone();
        let caller = std::thread::current().name().map(str::to_string);
        core.tell_line(3, "n1", "S-1 is going back into the run.", false, &|_| me.clone());
        core.settle(3, "n1", &|_| me.clone());
        core.flush();
        let work = Some("telegram-work".to_string());
        assert_eq!(
            *phone.looked_up.lock().unwrap(),
            vec![(0, work.clone()), (1, work)],
            "the line's row first, nothing queued yet; then the settle's, the line queued"
        );
        assert_ne!(caller.as_deref(), Some("telegram-work"));
        assert_eq!(log(&tg), ["clear_buttons:50"]);
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].text.as_str(), sent[0].reply_to), ("S-1 is going back into the run.", Some(50)));
    }

    #[test]
    fn a_line_handed_over_under_an_old_generation_is_dropped() {
        let (_tg, core, _h, phone) = answering(FakePhone::default());
        let gen = core.lock().gen;
        let w = LineWork { gen, group_id: 3, notice_id: "n1".into(), line: "S-1 is going back into the run.".into(), retry: false, phone: phone.clone() };
        // Disconnect, Connect and a new pairing between the hand-over and the work
        core.forget();
        core.connected(TOKEN.into(), "mezkaa_bot".into(), Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        core.lock().pairing = Some(pairing());
        core.run_line(w);
        assert!(texts(&core).is_empty());
        assert!(phone.looked_up.lock().unwrap().is_empty(), "not even looked up");
        // The generation moved between the lookup and the queueing: still dropped.
        core.answer_line(gen, "n1", Some(&row_of(R1, "n1", "parked", Some(50))), "S-1 is going back into the run.", false);
        assert!(texts(&core).is_empty());
        // The same line under the current generation is queued.
        let now = core.lock().gen;
        core.run_line(LineWork { gen: now, group_id: 3, notice_id: "n1".into(), line: "x".into(), retry: false, phone: phone.clone() });
        assert_eq!(texts(&core), vec!["x".to_string()]);
        // Nothing is handed over without a worker, or while nothing can be queued.
        let me = phone.clone();
        let core2 = with(&Arc::new(FakeTg::default()), true);
        core2.tell_line(3, "n1", "y", false, &|_| me.clone());
        assert!(texts(&core2).is_empty());
        let core3 = with(&Arc::new(FakeTg::default()), false);
        start_worker(&core3);
        core3.tell_line(3, "n1", "y", false, &|_| me.clone());
        core3.flush();
        assert!(texts(&core3).is_empty());
        assert_eq!(phone.looked_up.lock().unwrap().len(), 1, "only the current line's lookup");
    }

    #[test]
    fn ask_mohawer_instead_asks_about_the_alerts_project() {
        // the phone's current project is Alpha (1); the alert is Tidepool's (3)
        let (tg, core, h, phone) = answering(FakePhone { stored: Some(1), ..Default::default() });
        polled(&tg, &core, &h, Ok(vec![reply(1, 50, "why did it fail?")]));
        drain(&tg, &core, &h);
        tapped(&tg, &core, &h, vec![tap(2, 7, 60, &tap_data(OFFER1, &TapCode::NoteAsk))]);
        assert_eq!(phone.acts(), ["ask:30:About S-1 \"Add the cache\" (parked: Checks failed): why did it fail?"]);
        // the next plain question still goes to the phone's project
        handle(Ask::Question("and now?".into()), &*phone);
        assert_eq!(phone.acts(), ["ask:30:About S-1 \"Add the cache\" (parked: Checks failed): why did it fail?", "ask:10:and now?"]);
        assert!(!log(&tg).iter().any(|l| l.starts_with("store:")), "the phone's project is not changed");
    }

    // ---- fix round 2, task C: "Try again" under a refused Start's line ----

    /// An answer from the phone whose own Start was refused, its line sent
    /// as message 70: what the tests below start from.
    fn refused_line() -> (Arc<FakeTg>, Arc<Core>, FakeHooks, Arc<FakePhone>) {
        let phone = FakePhone { start_refused: Mutex::new(Some("GitHub is unreachable".into())), ..Default::default() };
        let (tg, core, h, phone) = answering(phone);
        tapped(&tg, &core, &h, vec![tap(1, 7, 50, &tap_data(R1, &TapCode::Retry))]);
        tg.ids.lock().unwrap().push_back(70);
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].text.as_str(), sent[0].reply_to),
            ("S-1 is Ready, but the run did not start: GitHub is unreachable.", Some(50))
        );
        assert_eq!(sent[0].buttons, vec![telegram::start_button(R1)], "the alert's own reference, a fixed code");
        take_log(&tg);
        (tg, core, h, phone)
    }

    #[test]
    fn a_refused_starts_line_carries_try_again_and_no_other_line_does() {
        let (tg, core, h, phone) = refused_line();
        let me = phone.clone();
        // a line that does not offer it (the user's Stop: Ready for the next Start)
        core.tell_line(3, "n1", "S-1 is Ready and will run at the next Start.", false, &|_| me.clone());
        // a refused Start's line whose answer was carried out meanwhile
        phone.waits.lock().unwrap().clear();
        core.tell_line(3, "n1", "S-1 is Ready, but the run did not start: x.", true, &|_| me.clone());
        // a line with no alert row has no reference to carry
        phone.waits.lock().unwrap().push("n9".into());
        let gen = core.lock().gen;
        core.note_told("n9", gen);
        core.tell_line(3, "n9", "S-1 is Ready, but the run did not start: x.", true, &|_| me.clone());
        core.flush();
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 3);
        assert!(sent.iter().all(|m| m.buttons.is_empty()), "{sent:?}");
    }

    #[test]
    fn a_tap_on_try_again_carries_out_what_waits_on_the_worker_and_its_button_goes() {
        let (tg, core, h, phone) = refused_line();
        tapped(&tg, &core, &h, vec![tap(2, 7, 70, &tap_data(R1, &TapCode::Pump))]);
        assert_eq!(log(&tg), ["answer_tap:q2", "clear_buttons:70", "retry"]);
        let threads = phone.threads.lock().unwrap().clone();
        let poller = std::thread::current().id();
        assert!(threads.iter().all(|(id, name)| *id != poller && name.as_deref() == Some("telegram-work")));
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].text.as_str(), sent[0].reply_to), ("Started a run for S-1.", Some(50)));
        assert!(sent[0].buttons.is_empty());
        assert!(core.lock().start_lines.is_empty(), "forgotten once cleared");
        assert!(tg.held.lock().unwrap().is_empty(), "no lock is held across a call");
    }

    #[test]
    fn a_retry_refused_again_offers_try_again_again() {
        let (tg, core, h, phone) = refused_line();
        // the retry's Start is refused again: told as the pump tells it, with the button
        let me = phone.clone();
        *phone.retry_gives.lock().unwrap() = Some(Retry::Told);
        tapped(&tg, &core, &h, vec![tap(2, 7, 70, &tap_data(R1, &TapCode::Pump))]);
        core.tell_line(3, "n1", "S-1 is Ready, but the run did not start: GitHub is unreachable.", true, &|_| me.clone());
        core.flush();
        tg.ids.lock().unwrap().push_back(71);
        let sent = drain(&tg, &core, &h);
        assert_eq!(sent[0].buttons, vec![telegram::start_button(R1)]);
        assert_eq!(core.lock().start_lines.iter().map(|l| l.message_id).collect::<Vec<_>>(), vec![Some(71)]);
        take_log(&tg);
        tapped(&tg, &core, &h, vec![tap(3, 7, 71, &tap_data(R1, &TapCode::Pump))]);
        assert_eq!(log(&tg), ["answer_tap:q3", "clear_buttons:71", "retry"]);
    }

    #[test]
    fn a_tap_with_nothing_left_clears_its_button_and_says_one_line() {
        for line in ["A run for S-1 has started since. Nothing was done.", "S-1 has moved on. Nothing was done."] {
            let (tg, core, h, phone) = refused_line();
            *phone.retry_gives.lock().unwrap() = Some(Retry::Nothing(line.into()));
            tapped(&tg, &core, &h, vec![tap(2, 7, 70, &tap_data(R1, &TapCode::Pump))]);
            assert_eq!(log(&tg), ["answer_tap:q2", "clear_buttons:70", "retry"]);
            let sent = drain(&tg, &core, &h);
            assert_eq!(sent.len(), 1);
            assert_eq!((sent[0].text.as_str(), sent[0].reply_to), (line, Some(70)));
            assert!(sent[0].buttons.is_empty());
        }
        // the code on a stopped run's alert: its button goes, nothing is started
        let (tg, core, h, phone) = refused_line();
        tapped(&tg, &core, &h, vec![tap(2, 7, 72, &tap_data(R2, &TapCode::Pump))]);
        assert_eq!(log(&tg), ["answer_tap:q2", "clear_buttons:72"]);
        assert!(!phone.acts().contains(&"retry".to_string()));
        assert!(drain(&tg, &core, &h).is_empty());
    }

    #[test]
    fn a_retry_tap_of_another_generation_does_nothing() {
        let (tg, core, h, phone) = refused_line();
        let gen = core.lock().gen;
        let work = TapWork {
            gen,
            r: R1.into(),
            code: TapCode::Pump,
            message_id: Some(70),
            row: Some(row_of(R1, "n1", "parked", Some(50))),
            now: NOW,
            phone: phone.clone(),
        };
        // Disconnect and a new pairing between the read and the work: the
        // new account is not the one that tapped, the old one is gone.
        core.forget();
        core.connected(TOKEN.into(), "mezkaa_bot".into(), Waiting { code: "CODE".into(), expires_at: NOW + 600 });
        core.lock().pairing = Some(pairing());
        assert!(core.lock().start_lines.is_empty(), "the lines' memory goes with the account");
        core.run_tap(work);
        assert!(log(&tg).is_empty() && texts(&core).is_empty());
        assert!(!phone.acts().contains(&"retry".to_string()));
        // after Disconnect the list of sent alerts is empty: the line's tap gets no answer at all
        phone.rows.lock().unwrap().clear();
        tapped(&tg, &core, &h, vec![tap(2, 7, 70, &tap_data(R1, &TapCode::Pump))]);
        assert!(log(&tg).is_empty(), "{:?}", log(&tg));
        assert!(!phone.acts().contains(&"retry".to_string()));
    }

    #[test]
    fn the_button_goes_when_a_run_started_elsewhere_carries_the_answer_out() {
        let (tg, core, _h, phone) = refused_line();
        let me = phone.clone();
        // still waiting: a settle (another notice's, or the Start's own) leaves it
        core.settle(3, "n1", &|_| me.clone());
        core.flush();
        assert!(log(&tg).is_empty(), "{:?}", log(&tg));
        // a Start at the Mac took the record; the run's thread only hands over (`settled`)
        phone.waits.lock().unwrap().clear();
        core.settle(3, "n1", &|_| me.clone());
        core.flush();
        assert_eq!(log(&tg), ["clear_buttons:70"]);
        assert_eq!(tg.clear_threads.lock().unwrap().last().cloned().flatten().as_deref(), Some("telegram-work"));
        assert!(core.lock().start_lines.is_empty());
        // once
        core.settle(3, "n1", &|_| me.clone());
        core.flush();
        assert_eq!(log(&tg), ["clear_buttons:70"]);
        assert!(texts(&core).is_empty(), "no line of its own");
    }

    #[test]
    fn an_empty_reply_to_a_parked_alert_is_a_plain_message() {
        let (tg, core, h, phone) = answering(FakePhone::default());
        polled(&tg, &core, &h, Ok(vec![reply(1, 50, ""), reply(2, 50, "  \n\t ")]));
        assert_eq!(*h.asks.lock().unwrap(), vec![Ask::Help, Ask::Help], "piece 1's reading of an empty text");
        assert!(core.lock().offers.is_empty());
        assert!(drain(&tg, &core, &h).is_empty() && phone.acts().is_empty());
    }

    /// The paths of this task never run in the UI test copy, and the list of
    /// sent alerts goes with every account change.
    #[test]
    fn the_phone_paths_stay_out_of_the_test_copy() {
        let src = include_str!("telegram_run.rs");
        let body = |head: &str| {
            let at = src.find(head).unwrap_or_else(|| panic!("{head} not found"));
            let rest = &src[at..];
            &rest[rest.find("{\n").unwrap() + 2..]
        };
        let first = |b: &str| b.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("//")).unwrap_or("").to_string();
        for head in ["pub fn alert(app: &AppHandle", "pub fn answer_result(", "pub fn settled(", "pub(crate) fn start_worker("] {
            assert_eq!(first(body(head)), "if !crate::uitest::telegram_allowed() {", "{head}");
        }
        for head in ["fn clear_stored(", "fn save_connected("] {
            let b = body(head);
            assert!(b[..b.find("\n}\n").unwrap()].contains("db::clear_alerts(&conn)"), "{head}");
        }
    }

    /// A run's thread reaches `answer_result` and `settled` (through
    /// `answer_run::told_after_take` and `AppAnswers::tell_result`): they and
    /// what they call on that thread only hand work over. No `Db`, no call to
    /// Telegram, no wait; the worker looks the row up and queues the line.
    #[test]
    fn what_a_runs_thread_calls_only_hands_work_over() {
        let src = include_str!("telegram_run.rs");
        let code = src.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let body = |head: &str, end: &str| {
            let at = code.find(head).unwrap_or_else(|| panic!("{head} not found"));
            let rest = &code[at..];
            rest[..rest.find(end).unwrap()].to_string()
        };
        for (head, end) in [
            ("pub fn answer_result(", "\n}\n"),
            ("pub fn settled(", "\n}\n"),
            ("pub(crate) fn tell_line(", "\n    }\n"),
            ("pub(crate) fn settle(", "\n    }\n"),
        ] {
            let b = body(head, end);
            for banned in ["Db", "db::", ".tg.", "recv", "wait", "sleep", "flush", "alert_row"] {
                assert!(!b.contains(banned), "{head} has {banned}:\n{b}");
            }
        }
        assert!(body("pub fn answer_result(", "\n}\n").contains(".tell_line(group_id, notice_id, line,"));
        // The worker does the rest.
        let line = body("pub(crate) fn run_line(", "\n    }\n");
        assert!(line.contains("alert_row_by_notice(w.group_id, &w.notice_id)"));
        assert!(line.contains("self.answer_line(w.gen, &w.notice_id, row.as_ref(), &w.line, retry)"));
        // The answer's record is read on the worker too, never on the caller's thread.
        assert!(line.contains("w.phone.answer_waits(r)"));
        assert!(body("pub(crate) fn start_worker(", "\n}\n").contains("Work::Line(w) =>"));
        // After a restart the launch's pump tells its lines before the
        // Keychain answers: the worker is there for them.
        let launch = body("pub fn start_at_launch(", "\n}\n");
        assert!(launch.find("start_worker(&core);").unwrap() < launch.find("secrets::get_secret(").unwrap());
    }
}

#[cfg(test)]
mod phone_tests {
    use super::*;
    use crate::chat_prompt::ProjectStatus;
    use crate::chat_store::Message;
    use crate::chat_turn::{Ended, BUSY};
    use std::cell::RefCell;

    fn st(id: i64, name: &str, mode: &str) -> ProjectStatus {
        ProjectStatus {
            id,
            name: name.into(),
            mode: mode.into(),
            running: 0,
            queued: 0,
            last_end: None,
            needs: vec![],
            done: 0,
            total: 0,
        }
    }

    #[derive(Default)]
    struct Fake {
        statuses: Vec<ProjectStatus>,
        stored: Option<i64>,
        last: Option<i64>,
        ask_err: Option<String>,
        chat_err: Option<String>,
        store_err: bool,
        calls: RefCell<Vec<String>>,
        said: RefCell<Vec<String>>,
        stored_now: RefCell<Option<i64>>,
    }

    impl PhoneDeps for Fake {
        fn statuses(&self) -> Vec<ProjectStatus> {
            self.statuses.clone()
        }
        fn stored_project(&self) -> Option<i64> {
            self.stored
        }
        fn store_project(&self, id: i64) -> Result<(), String> {
            if self.store_err {
                return Err("disk".into());
            }
            *self.stored_now.borrow_mut() = Some(id);
            Ok(())
        }
        fn last_selected(&self) -> Option<i64> {
            self.last
        }
        fn chat_for(&self, group: i64, fresh: bool) -> Result<i64, String> {
            self.calls.borrow_mut().push(format!("chat_for({group},{fresh})"));
            match &self.chat_err {
                Some(e) => Err(e.clone()),
                None => Ok(group * 10),
            }
        }
        fn ask(&self, chat_id: i64, text: &str, prefix: Option<String>) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("ask({chat_id},{text},{prefix:?})"));
            match &self.ask_err {
                Some(e) => Err(e.clone()),
                None => Ok(()),
            }
        }
        fn say(&self, m: OutText) {
            self.said.borrow_mut().push(m.text);
        }
        fn answer(&self, _row: &AlertRow, _kind: AnswerKind, _note: Option<String>) -> Outcome {
            unreachable!("a message never answers a ticket")
        }
        fn again(&self, _row: &AlertRow) -> Again {
            unreachable!("a message never starts a run")
        }
        fn retry_start(&self, _row: &AlertRow) -> Retry {
            unreachable!("a message never starts a run")
        }
        fn answer_waits(&self, _row: &AlertRow) -> bool {
            false
        }
        fn alert_row(&self, _r: &str) -> Option<AlertRow> {
            None
        }
        fn alert_row_by_message(&self, _id: i64) -> Option<AlertRow> {
            None
        }
        fn alert_row_by_notice(&self, _group_id: i64, _notice_id: &str) -> Option<AlertRow> {
            None
        }
        fn notice(&self, _row: &AlertRow) -> Option<Notification> {
            None
        }
        fn is_latest(&self, _row: &AlertRow) -> bool {
            false
        }
    }

    fn one() -> Fake {
        Fake { statuses: vec![st(1, "Tidepool", "stopped")], ..Fake::default() }
    }

    fn two() -> Fake {
        Fake { statuses: vec![st(1, "Tidepool", "stopped"), st(2, "Lumen", "stopped")], ..Fake::default() }
    }

    #[test]
    fn status_goes_through_say_with_the_phones_project_first() {
        let d = Fake { stored: Some(2), ..two() };
        handle(Ask::Status, &d);
        let said = d.said.borrow();
        assert_eq!(said.len(), 1);
        assert!(said[0].starts_with("Lumen"), "{}", said[0]);
        assert!(said[0].contains("Tidepool"));
    }

    #[test]
    fn project_switches_on_one_match_and_lists_otherwise() {
        let d = two();
        handle(Ask::Project("tid".into()), &d);
        assert_eq!(d.said.borrow().as_slice(), ["Now on Tidepool."]);
        assert_eq!(*d.stored_now.borrow(), Some(1));

        let d = two();
        handle(Ask::Project("zzz".into()), &d);
        assert_eq!(d.said.borrow()[0], telegram::projects_text(&[(1, "Tidepool".into()), (2, "Lumen".into())], Some(1)).text);
        assert_eq!(*d.stored_now.borrow(), None);

        let d = Fake { statuses: vec![st(1, "Tidepool", "stopped"), st(2, "Tide two", "stopped")], ..Fake::default() };
        handle(Ask::Project("tid".into()), &d);
        assert!(d.said.borrow()[0].contains("Send: project <name>"));
        assert_eq!(*d.stored_now.borrow(), None);

        handle(Ask::Projects, &d);
        assert_eq!(d.said.borrow().len(), 2);
    }

    #[test]
    fn a_question_with_no_project_is_refused() {
        let d = Fake::default();
        handle(Ask::Question("hi".into()), &d);
        assert_eq!(d.said.borrow().as_slice(), ["There is no project in Mezkaa yet."]);
        assert!(d.calls.borrow().is_empty());
        handle(Ask::New, &d);
        assert_eq!(d.said.borrow()[1], "There is no project in Mezkaa yet.");
        assert!(d.calls.borrow().is_empty());
    }

    #[test]
    fn a_question_goes_to_the_phones_projects_chat() {
        let d = one();
        handle(Ask::Question("why?".into()), &d);
        assert_eq!(d.calls.borrow().as_slice(), ["chat_for(1,false)", "ask(10,why?,None)"]);
        assert!(d.said.borrow().is_empty());

        let d = Fake { stored: Some(2), ..two() };
        handle(Ask::Question("why?".into()), &d);
        assert_eq!(d.calls.borrow().as_slice(), ["chat_for(2,false)", "ask(20,why?,Some(\"Lumen\"))"]);
    }

    #[test]
    fn busy_is_reworded_and_other_errors_are_kept() {
        let d = Fake { ask_err: Some(BUSY.into()), ..one() };
        handle(Ask::Question("a".into()), &d);
        assert_eq!(d.said.borrow().as_slice(), ["Still answering your last question."]);

        let d = Fake { ask_err: Some("Sign in first.".into()), ..one() };
        handle(Ask::Question("a".into()), &d);
        assert_eq!(d.said.borrow().as_slice(), ["Sign in first."]);

        let d = Fake { chat_err: Some("db broke".into()), ..one() };
        handle(Ask::Question("a".into()), &d);
        assert_eq!(d.said.borrow().as_slice(), ["db broke"]);
    }

    #[test]
    fn new_makes_a_fresh_chat() {
        let d = one();
        handle(Ask::New, &d);
        assert_eq!(d.calls.borrow().as_slice(), ["chat_for(1,true)"]);
        assert_eq!(d.said.borrow().as_slice(), ["New chat on Tidepool."]);
    }

    #[test]
    fn help_is_three_lines() {
        let d = Fake::default();
        handle(Ask::Help, &d);
        let said = d.said.borrow();
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].lines().count(), 3);
        assert_eq!(said[0], help_text().text);
    }

    #[test]
    fn a_failed_switch_says_so() {
        let d = Fake { store_err: true, ..two() };
        handle(Ask::Project("tid".into()), &d);
        assert_eq!(d.said.borrow().as_slice(), ["Could not switch to Tidepool."]);
    }

    #[test]
    fn a_chat_whose_setup_fails_is_removed() {
        let removed = RefCell::new(Vec::new());
        let r = setup_chat(|| Ok(7), |_| Err("rename".into()), |_| Ok(()), |id| removed.borrow_mut().push(id));
        assert_eq!(r, Err("rename".to_string()));
        assert_eq!(removed.borrow().as_slice(), [7]);
        let r = setup_chat(|| Ok(8), |_| Ok(()), |_| Err("key".into()), |id| removed.borrow_mut().push(id));
        assert_eq!(r, Err("key".to_string()));
        assert_eq!(removed.borrow().as_slice(), [7, 8]);
        let r = setup_chat(|| Ok(9), |_| Ok(()), |_| Ok(()), |id| removed.borrow_mut().push(id));
        assert_eq!(r, Ok(9));
        assert_eq!(removed.borrow().len(), 2);
        let r = setup_chat(|| Err("create".into()), |_| Ok(()), |_| Ok(()), |id| removed.borrow_mut().push(id));
        assert_eq!(r, Err("create".to_string()));
        assert_eq!(removed.borrow().len(), 2);
    }

    #[test]
    fn typing_does_not_start_for_a_refused_question() {
        let ended = AtomicBool::new(false);
        let started = RefCell::new(false);
        let r = after_send(Err(BUSY.into()), &ended, || *started.borrow_mut() = true);
        assert_eq!(r, Err(BUSY.to_string()));
        assert!(!*started.borrow());
        assert!(ended.load(Ordering::SeqCst));
        let ended = AtomicBool::new(false);
        assert_eq!(after_send(Ok(()), &ended, || *started.borrow_mut() = true), Ok(()));
        assert!(*started.borrow());
    }

    #[test]
    fn typing_does_not_send_when_the_turn_already_ended() {
        let ended = AtomicBool::new(true);
        let sends = RefCell::new(0);
        typing_loop(&|_| !ended.load(Ordering::SeqCst), &|| *sends.borrow_mut() += 1, Duration::from_secs(60));
        assert_eq!(*sends.borrow(), 0);
        // and a turn that ends after one send stops after it
        let ended = AtomicBool::new(false);
        typing_loop(
            &|d| d == Duration::ZERO || !ended.load(Ordering::SeqCst),
            &|| {
                *sends.borrow_mut() += 1;
                ended.store(true, Ordering::SeqCst);
            },
            Duration::from_secs(60),
        );
        assert_eq!(*sends.borrow(), 1);
    }

    #[test]
    fn a_deleted_or_archived_chat_is_replaced() {
        assert_eq!(chat_choice(None, false), None);
        assert_eq!(chat_choice(Some((4, true)), false), None);
        assert_eq!(chat_choice(Some((4, false)), false), Some(4));
        assert_eq!(chat_choice(Some((4, false)), true), None);
    }

    fn msg(state: &str, text: &str) -> Message {
        Message {
            id: 1,
            chat_id: 1,
            role: "mohawer".into(),
            text: text.into(),
            engine: String::new(),
            state: state.into(),
            error: None,
            actions: vec![],
            created_at: 0,
            idea_off: false,
        }
    }

    #[test]
    fn the_hook_says_nothing_on_quit_and_the_reply_otherwise() {
        let said = RefCell::new(Vec::new());
        hook_say(&msg("complete", "hello"), Ended::Quit, None, &|t| said.borrow_mut().push(t.text));
        assert!(said.borrow().is_empty());
        hook_say(&msg("complete", "hello"), Ended::Normal, Some("Tidepool"), &|t| said.borrow_mut().push(t.text));
        assert_eq!(said.borrow().len(), 1);
        assert!(said.borrow()[0].contains("Tidepool:") && said.borrow()[0].contains("hello"));
        hook_say(&msg("stopped", ""), Ended::Stopped, None, &|t| said.borrow_mut().push(t.text));
        assert_eq!(said.borrow()[1], "Stopped.");
    }
}
