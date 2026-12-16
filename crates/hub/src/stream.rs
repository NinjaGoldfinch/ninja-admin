//! `GET /api/stream` (P1-02): one SSE stream of the stored snapshots.
//!
//! A client first gets one `snapshot` event with every item, then one event per
//! real change, named after its topic. Event ids come from a counter in the
//! `meta` table, so they only grow, across restarts too. The clock, the ticks,
//! the intervals and the limits are inputs, so a test never waits.
//!
//! Nothing here reads a secret, and no payload holds an error text, a header or
//! a token. A std lock is never held across an `.await`, and the feed's lock is
//! never held during a database call.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_core::Stream;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, watch};

use crate::collectors::{cloudflare, cloudflare_zones, contract, github, hosts};
use crate::db::{Db, Snapshot};

/// A comment line goes out at least this often.
pub const HEARTBEAT_MS: u64 = 15_000;
/// How often the production ticker wakes the pump.
pub const TICK: Duration = Duration::from_secs(1);
/// Events kept for a client that reconnects with `Last-Event-ID`.
pub const REPLAY_LIMIT: usize = 1024;
/// Frames a client may fall behind before it gets a fresh snapshot.
pub const CHANNEL_CAPACITY: usize = 1024;
/// Streams open at once. One more is refused with 503.
pub const MAX_CLIENTS: usize = 64;
/// A snapshot is stale when it is older than its interval times this.
pub const STALE_FACTOR: u64 = 3;

/// The longest `Last-Event-ID` read: the digits of `u64::MAX`.
const MAX_ID_DIGITS: usize = 20;

/// Milliseconds since the epoch, given by the caller.
pub trait Clock: Send + Sync + 'static {
    fn now_ms(&self) -> u64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .unwrap_or(0)
    }
}

/// The collection interval of each source, in milliseconds.
#[derive(Debug, Clone)]
pub struct Intervals(HashMap<String, u64>);

impl Default for Intervals {
    fn default() -> Self {
        Intervals(HashMap::new())
            .with(crate::board::SOURCE, github::INTERVAL)
            .with(github::SOURCE, github::INTERVAL)
            .with(contract::SOURCE, contract::INTERVAL)
            .with(hosts::SOURCE, hosts::INTERVAL)
            .with(cloudflare::SOURCE, cloudflare::INTERVAL)
            .with(crate::dispatch::SOURCE, github::INTERVAL)
    }
}

impl Intervals {
    pub fn with(mut self, source: &str, interval: Duration) -> Self {
        let ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
        self.0.insert(source.to_string(), ms);
        self
    }

    pub fn get(&self, source: &str) -> Option<u64> {
        self.0.get(source).copied()
    }
}

/// Sizes that a test may make small.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub replay: usize,
    pub channel: usize,
    pub clients: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            replay: REPLAY_LIMIT,
            channel: CHANNEL_CAPACITY,
            clients: MAX_CLIENTS,
        }
    }
}

/// The topic of a row, or `None` when the row is not streamed. The names are
/// fixed text, never taken from a key.
pub fn topic(source: &str, key: &str) -> Option<&'static str> {
    if source == crate::board::SOURCE {
        return key
            .starts_with(crate::board::KEY_PREFIX)
            .then_some("deploys");
    }
    if source == crate::dispatch::SOURCE {
        return key
            .starts_with(crate::dispatch::KEY_PREFIX)
            .then_some("deploys");
    }
    if source == contract::SOURCE {
        return key.starts_with("service/").then_some("services");
    }
    if source == hosts::SOURCE {
        return key.starts_with("host/").then_some("hosts");
    }
    if source == cloudflare::SOURCE {
        return match key {
            k if k == cloudflare::KEY => Some("storage"),
            k if k == cloudflare_zones::KEY => Some("traffic"),
            _ => None,
        };
    }
    if source != github::SOURCE {
        return None;
    }
    if key == "repos"
        || key.starts_with("ci/")
        || key.starts_with("pulls/")
        || key.starts_with("release/")
    {
        Some("repos")
    } else if key.starts_with("deployments/") || key.starts_with("statuses/") {
        Some("deploys")
    } else {
        None
    }
}

/// True when the snapshot is older than three intervals. A negative fetch time
/// counts as 0, and a fetch time in the future is not stale.
pub fn is_stale(fetched_at_ms: i64, now_ms: u64, interval_ms: u64) -> bool {
    let fetched = u64::try_from(fetched_at_ms).unwrap_or(0);
    now_ms.saturating_sub(fetched) > interval_ms.saturating_mul(STALE_FACTOR)
}

/// One streamed value. These seven fields are the whole payload.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Item {
    pub topic: &'static str,
    pub source: String,
    pub key: String,
    pub body: Value,
    pub fetched_at_ms: i64,
    pub stale: bool,
    pub removed: bool,
}

type ItemKey = (String, String);

fn items_of(rows: Vec<Snapshot>, intervals: &Intervals, now_ms: u64) -> BTreeMap<ItemKey, Item> {
    let mut items = BTreeMap::new();
    for row in rows {
        let (Some(text), Some(fetched)) = (row.body, row.fetched_at_ms) else {
            continue;
        };
        let (Some(topic), Some(interval)) =
            (topic(&row.source, &row.key), intervals.get(&row.source))
        else {
            continue;
        };
        let Ok(body) = serde_json::from_str::<Value>(&text) else {
            tracing::warn!(source = %row.source, key = %row.key, "stored body is not JSON: skipped");
            continue;
        };
        items.insert(
            (row.source.clone(), row.key.clone()),
            Item {
                topic,
                source: row.source,
                key: row.key,
                body,
                fetched_at_ms: fetched,
                stale: is_stale(fetched, now_ms, interval),
                removed: false,
            },
        );
    }
    items
}

/// One SSE event, rendered once for every client.
#[derive(Debug)]
pub struct StreamEvent {
    pub id: u64,
    /// A topic name or `snapshot`: always fixed text.
    pub name: &'static str,
    pub data: Arc<str>,
}

#[derive(Debug, Clone)]
enum Frame {
    Event(Arc<StreamEvent>),
    Comment,
}

fn render(frame: &Frame) -> Event {
    match frame {
        Frame::Event(e) => Event::default()
            .id(e.id.to_string())
            .event(e.name)
            .data(&*e.data),
        Frame::Comment => Event::default().comment("keep-alive"),
    }
}

#[derive(Serialize)]
struct SnapshotPayload<'a> {
    items: Vec<&'a Item>,
}

struct FeedState {
    items: BTreeMap<ItemKey, Item>,
    last_id: u64,
    buffer: VecDeque<Arc<StreamEvent>>,
    /// `None` once closed.
    tx: Option<broadcast::Sender<Frame>>,
    limits: Limits,
}

impl FeedState {
    fn snapshot_event(&self) -> Arc<StreamEvent> {
        let payload = SnapshotPayload {
            items: self.items.values().collect(),
        };
        let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{\"items\":[]}".into());
        Arc::new(StreamEvent {
            id: self.last_id,
            name: "snapshot",
            data: data.into(),
        })
    }
}

/// Why a stream was not opened. Both answer 503.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Closed,
    Full,
}

/// The shared state of the stream. Cheap to clone.
#[derive(Clone)]
pub struct Feed {
    state: Arc<Mutex<FeedState>>,
}

/// `Last-Event-ID` as ASCII digits only, at most 20 of them.
fn parse_last_id(text: &str) -> Option<u64> {
    if text.is_empty() || text.len() > MAX_ID_DIGITS || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

impl Feed {
    fn new(last_id: u64, items: BTreeMap<ItemKey, Item>, limits: Limits) -> Feed {
        let (tx, _) = broadcast::channel(limits.channel.max(1));
        Feed {
            state: Arc::new(Mutex::new(FeedState {
                items,
                last_id,
                buffer: VecDeque::new(),
                tx: Some(tx),
                limits,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, FeedState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Opens a client stream. With a valid `Last-Event-ID` inside the replay
    /// buffer it starts with the missed events; otherwise with a snapshot.
    pub fn connect(&self, last_event_id: Option<&str>) -> Result<ClientStream, Refused> {
        let st = self.lock();
        let Some(tx) = st.tx.as_ref() else {
            return Err(Refused::Closed);
        };
        if tx.receiver_count() >= st.limits.clients {
            return Err(Refused::Full);
        }
        // Subscribe first, under the lock: nothing published later is missed.
        let rx = tx.subscribe();
        let replay_from = st
            .buffer
            .front()
            .map_or(st.last_id, |e| e.id.saturating_sub(1));
        let mut queue = VecDeque::new();
        match last_event_id.and_then(parse_last_id) {
            Some(l) if replay_from <= l && l <= st.last_id => {
                queue.extend(
                    st.buffer
                        .iter()
                        .filter(|e| e.id > l)
                        .map(|e| Frame::Event(e.clone())),
                );
            }
            _ => queue.push_back(Frame::Event(st.snapshot_event())),
        }
        let seen_id = st.last_id;
        drop(st);
        Ok(ClientStream {
            queue,
            seen_id,
            feed: self.clone(),
            next: Some(Box::pin(recv(rx))),
        })
    }

    /// Applies events and quiet updates, then sends each event.
    fn publish(&self, events: Vec<(Arc<StreamEvent>, Item)>, quiet: Vec<Item>) {
        let mut st = self.lock();
        for item in quiet {
            let k = (item.source.clone(), item.key.clone());
            if let Some(slot) = st.items.get_mut(&k) {
                *slot = item;
            }
        }
        for (event, item) in events {
            let k = (item.source.clone(), item.key.clone());
            if item.removed {
                st.items.remove(&k);
            } else {
                st.items.insert(k, item);
            }
            st.last_id = st.last_id.max(event.id);
            st.buffer.push_back(event.clone());
            while st.buffer.len() > st.limits.replay {
                st.buffer.pop_front();
            }
            if let Some(tx) = &st.tx {
                // An error only means nobody is listening.
                let _ = tx.send(Frame::Event(event));
            }
        }
    }

    pub fn heartbeat(&self) {
        if let Some(tx) = &self.lock().tx {
            let _ = tx.send(Frame::Comment);
        }
    }

    /// Ends every client stream and refuses new ones. Safe to call twice.
    pub fn close(&self) {
        let tx = self.lock().tx.take();
        drop(tx);
    }

    /// Open streams now.
    pub fn clients(&self) -> usize {
        self.lock().tx.as_ref().map_or(0, |t| t.receiver_count())
    }

    fn snapshot_event(&self) -> Arc<StreamEvent> {
        self.lock().snapshot_event()
    }
}

type Received = (
    Result<Frame, broadcast::error::RecvError>,
    broadcast::Receiver<Frame>,
);

async fn recv(mut rx: broadcast::Receiver<Frame>) -> Received {
    let r = rx.recv().await;
    (r, rx)
}

/// One client's stream. Dropping it frees its slot.
pub struct ClientStream {
    queue: VecDeque<Frame>,
    seen_id: u64,
    feed: Feed,
    next: Option<Pin<Box<dyn Future<Output = Received> + Send>>>,
}

impl Stream for ClientStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = Pin::into_inner(self);
        loop {
            if let Some(frame) = this.queue.pop_front() {
                return Poll::Ready(Some(Ok(render(&frame))));
            }
            let Some(fut) = this.next.as_mut() else {
                return Poll::Ready(None);
            };
            let (result, rx) = match fut.as_mut().poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(r) => r,
            };
            match result {
                Ok(Frame::Event(e)) => {
                    this.next = Some(Box::pin(recv(rx)));
                    if e.id > this.seen_id {
                        this.seen_id = e.id;
                        this.queue.push_back(Frame::Event(e));
                    }
                }
                Ok(Frame::Comment) => {
                    this.next = Some(Box::pin(recv(rx)));
                    this.queue.push_back(Frame::Comment);
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    this.next = Some(Box::pin(recv(rx)));
                    let snapshot = this.feed.snapshot_event();
                    this.seen_id = snapshot.id;
                    this.queue.clear();
                    this.queue.push_back(Frame::Event(snapshot));
                }
                Err(broadcast::error::RecvError::Closed) => {
                    this.next = None;
                }
            }
        }
    }
}

/// Reads the database and turns changes into events. Owned by one task.
pub struct Pump {
    db: Db,
    feed: Feed,
    intervals: Intervals,
    known: BTreeMap<ItemKey, Item>,
    last_heartbeat_ms: u64,
    changes: watch::Receiver<u64>,
}

/// Builds the feed and its pump with the default limits.
pub fn open(db: Db, intervals: Intervals, now_ms: u64) -> Result<(Feed, Pump), String> {
    open_with(db, intervals, now_ms, Limits::default())
}

/// Takes the change receiver first, then one id, then loads the items. Every
/// boot takes a new, larger id and starts with an empty replay buffer, so a
/// client holding an id from before a restart gets a snapshot.
pub fn open_with(
    db: Db,
    intervals: Intervals,
    now_ms: u64,
    limits: Limits,
) -> Result<(Feed, Pump), String> {
    let changes = db.subscribe_changes();
    let boot_id = db.take_event_ids(1)?;
    let items = items_of(db.all_snapshots()?, &intervals, now_ms);
    let feed = Feed::new(boot_id, items.clone(), limits);
    let pump = Pump {
        db,
        feed: feed.clone(),
        intervals,
        known: items,
        last_heartbeat_ms: now_ms,
        changes,
    };
    Ok((feed, pump))
}

fn removed_of(old: &Item) -> Item {
    Item {
        body: Value::Null,
        stale: false,
        removed: true,
        ..old.clone()
    }
}

impl Pump {
    /// Compares the table with what was last sent and publishes the difference.
    pub async fn refresh(&mut self, now_ms: u64) {
        let db = self.db.clone();
        let rows = match tokio::task::spawn_blocking(move || db.all_snapshots()).await {
            Ok(Ok(rows)) => rows,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "stream: cannot read snapshots");
                return;
            }
            Err(_) => {
                tracing::warn!("stream: the read task failed");
                return;
            }
        };
        let current = items_of(rows, &self.intervals, now_ms);
        let mut events: Vec<Item> = Vec::new();
        let mut quiet: Vec<Item> = Vec::new();
        for (k, item) in &current {
            match self.known.get(k) {
                None => events.push(item.clone()),
                Some(old) if old.body != item.body || old.stale != item.stale => {
                    events.push(item.clone());
                }
                Some(old) if old.fetched_at_ms != item.fetched_at_ms => quiet.push(item.clone()),
                Some(_) => {}
            }
        }
        for (k, old) in &self.known {
            if !current.contains_key(k) {
                events.push(removed_of(old));
            }
        }
        let mut published = Vec::with_capacity(events.len());
        if !events.is_empty() {
            let n = events.len() as u64;
            let db = self.db.clone();
            let first = match tokio::task::spawn_blocking(move || db.take_event_ids(n)).await {
                Ok(Ok(first)) => first,
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "stream: cannot take event ids");
                    return;
                }
                Err(_) => {
                    tracing::warn!("stream: the id task failed");
                    return;
                }
            };
            for (i, item) in events.into_iter().enumerate() {
                let data = serde_json::to_string(&item).unwrap_or_else(|_| "null".into());
                let event = Arc::new(StreamEvent {
                    id: first.saturating_add(i as u64),
                    name: item.topic,
                    data: data.into(),
                });
                published.push((event, item));
            }
        }
        self.feed.publish(published, quiet);
        self.known = current;
    }

    /// One tick of the clock. When 15 seconds have passed (or the clock went
    /// back) it sends a comment line and then checks staleness.
    pub async fn tick(&mut self, now_ms: u64) {
        let due =
            now_ms < self.last_heartbeat_ms || now_ms - self.last_heartbeat_ms >= HEARTBEAT_MS;
        if due {
            self.last_heartbeat_ms = now_ms;
            self.feed.heartbeat();
            self.refresh(now_ms).await;
        }
    }

    /// Runs until the change watch or the ticks close.
    pub async fn run<C: Clock>(mut self, clock: C, mut ticks: mpsc::Receiver<()>) {
        loop {
            tokio::select! {
                changed = self.changes.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    self.refresh(clock.now_ms()).await;
                }
                tick = ticks.recv() => {
                    if tick.is_none() {
                        break;
                    }
                    self.tick(clock.now_ms()).await;
                }
            }
        }
        tracing::warn!("the stream pump stopped");
    }
}

/// Sends a tick every second until the pump is gone. Production only.
pub async fn ticker(tx: mpsc::Sender<()>) {
    let mut every = tokio::time::interval(TICK);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        if tx.send(()).await.is_err() {
            break;
        }
    }
}

/// Starts the ticker and the pump on the current runtime.
pub fn spawn(pump: Pump) {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(ticker(tx));
    tokio::spawn(pump.run(SystemClock, rx));
}

/// A stream that ends when its session is gone. It polls the wait first, so an
/// ended session stops the stream before another event is sent.
struct SessionBound {
    inner: ClientStream,
    gone: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl Stream for SessionBound {
    type Item = Result<Event, Infallible>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = Pin::into_inner(self);
        let Some(gone) = this.gone.as_mut() else {
            return Poll::Ready(None);
        };
        if gone.as_mut().poll(cx).is_ready() {
            this.gone = None;
            return Poll::Ready(None);
        }
        Pin::new(&mut this.inner).poll_next(cx)
    }
}

async fn handler(State(feed): State<Feed>, req: axum::extract::Request) -> Response {
    let last = req
        .headers()
        .get("last-event-id")
        .and_then(|v| v.to_str().ok());
    let guard = req.extensions().get::<crate::auth::SessionGuard>().cloned();
    match feed.connect(last) {
        Ok(stream) => match guard {
            Some(g) => Sse::new(SessionBound {
                inner: stream,
                gone: Some(g.until_gone()),
            })
            .into_response(),
            None => Sse::new(stream).into_response(),
        },
        Err(Refused::Closed) => {
            (StatusCode::SERVICE_UNAVAILABLE, "the hub is stopping").into_response()
        }
        Err(Refused::Full) => (StatusCode::SERVICE_UNAVAILABLE, "too many streams").into_response(),
    }
}

/// `GET /api/stream`, for the main listener.
pub fn router(feed: Feed) -> Router {
    Router::new()
        .route("/api/stream", get(handler))
        .with_state(feed)
}
