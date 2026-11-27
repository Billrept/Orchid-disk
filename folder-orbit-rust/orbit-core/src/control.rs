//! Cooperative cancellation, throttled progress, and scan IDs.
//!
//! * [`CancelToken`] is a shared flag. The scanner polls it before every
//!   directory listing and for every entry, and readers poll it while listing
//!   (see [`crate::DirectoryReader::entries`]). It cannot interrupt a single
//!   blocking OS call, so there is no hard cancellation deadline.
//! * [`ScanControl`] bundles a token with an optional progress callback and a
//!   [`ProgressThrottle`].
//! * [`ScanCoordinator`] runs scans on worker threads under monotonically
//!   increasing [`ScanId`]s. At most one scan is current. Starting a new scan
//!   or calling [`ScanCoordinator::cancel`] cancels the old one and, under the
//!   same lock, makes the old ID unpublishable: nothing from a cancelled or
//!   superseded run can be observed afterwards, even if that run keeps going
//!   or finishes later.
//!
//! The coordinator's mailbox is bounded by construction: one coalesced latest
//! progress value and at most one finished result, both for the current ID.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    model::{ScanError, ScanResult, SizeMetric},
    reader::DirectoryReader,
    scanner::scan_with,
};

/// Shared cancellation flag. Clones observe the same flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<ScanSignals>);

#[derive(Debug, Default)]
struct ScanSignals {
    cancelled: AtomicBool,
    fallback_listings: AtomicUsize,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn record_fallback(&self) {
        self.0.fallback_listings.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn fallback_listings(&self) -> usize {
        self.0.fallback_listings.load(Ordering::Relaxed)
    }
}

/// Identifies one scan run. Strictly increasing per coordinator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScanId(pub u64);

/// Running totals, for display only. Not the final accounting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanProgress {
    /// Directory entries examined so far, of any kind.
    pub entries_visited: u64,
    /// Bytes of regular files counted before the entry being visited, in the
    /// scan's presented metric (see [`ScanControl::metric`]).
    pub bytes_counted: u64,
}

/// Limits how often progress is reported: at most one report per
/// `every_entries` visited entries, and at most one per `min_interval`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgressThrottle {
    pub every_entries: u64,
    pub min_interval: Duration,
}

impl Default for ProgressThrottle {
    fn default() -> Self {
        Self {
            every_entries: 512,
            min_interval: Duration::from_millis(100),
        }
    }
}

/// Cancellation and progress hooks for one scan call.
pub struct ScanControl<'a> {
    pub(crate) cancel: CancelToken,
    pub(crate) progress: Option<Box<dyn FnMut(ScanProgress) + 'a>>,
    pub(crate) throttle: ProgressThrottle,
    pub(crate) metric: SizeMetric,
}

impl<'a> ScanControl<'a> {
    /// Presents logical size unless [`ScanControl::metric`] says otherwise, so
    /// the library's plain scans stay `logical-compat`. Apps choose explicitly.
    pub fn new(cancel: CancelToken) -> Self {
        Self {
            cancel,
            progress: None,
            throttle: ProgressThrottle::default(),
            metric: SizeMetric::LogicalSize,
        }
    }

    /// The size the result presents (sizes, sort order, progress bytes). Both
    /// sizes are always measured, so the result can be re-presented later.
    pub fn metric(mut self, metric: SizeMetric) -> Self {
        self.metric = metric;
        self
    }

    /// Reports throttled progress from the scanning thread.
    pub fn on_progress(mut self, callback: impl FnMut(ScanProgress) + 'a) -> Self {
        self.progress = Some(Box::new(callback));
        self
    }

    pub fn throttle(mut self, throttle: ProgressThrottle) -> Self {
        self.throttle = ProgressThrottle {
            // A zero entry interval would report on every entry; treat as one.
            every_entries: throttle.every_entries.max(1),
            ..throttle
        };
        self
    }
}

impl Default for ScanControl<'_> {
    fn default() -> Self {
        Self::new(CancelToken::new())
    }
}

/// What the coordinator publishes. Always for the current scan ID.
#[derive(Debug)]
pub enum ScanEvent {
    /// Latest progress; older unread values are coalesced away.
    Progress { id: ScanId, progress: ScanProgress },
    /// The scan ended. A cancelled or superseded run never produces this.
    Finished {
        id: ScanId,
        outcome: Result<ScanResult, ScanError>,
    },
}

struct Active {
    id: ScanId,
    cancel: CancelToken,
    done: bool,
}

#[derive(Default)]
struct State {
    next_id: u64,
    current: Option<Active>,
    progress: Option<ScanProgress>,
    finished: Option<Result<ScanResult, ScanError>>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Handed to a running job: its ID, its cancel token, and gated publishing.
pub struct ScanContext {
    id: ScanId,
    cancel: CancelToken,
    shared: Arc<Shared>,
}

impl ScanContext {
    pub fn id(&self) -> ScanId {
        self.id
    }

    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    /// Publishes progress if this run is still current; otherwise a no-op.
    pub fn report(&self, progress: ScanProgress) {
        let mut state = self.shared.lock();
        if state
            .current
            .as_ref()
            .is_some_and(|a| a.id == self.id && !a.done)
        {
            state.progress = Some(progress);
            self.shared.wake.notify_all();
        }
    }

    /// Runs the scanner under this context's token with gated progress,
    /// presenting logical size.
    pub fn scan<R: DirectoryReader + ?Sized>(
        &self,
        root: &Path,
        reader: &R,
    ) -> Result<ScanResult, ScanError> {
        self.scan_as(root, reader, SizeMetric::LogicalSize)
    }

    /// Like [`ScanContext::scan`], presenting `metric`.
    pub fn scan_as<R: DirectoryReader + ?Sized>(
        &self,
        root: &Path,
        reader: &R,
        metric: SizeMetric,
    ) -> Result<ScanResult, ScanError> {
        let control = ScanControl::new(self.cancel.clone())
            .metric(metric)
            .on_progress(|p| self.report(p));
        scan_with(root, reader, control)
    }

    fn finish(&self, outcome: Result<ScanResult, ScanError>) {
        let mut state = self.shared.lock();
        if let Some(active) = state.current.as_mut()
            && active.id == self.id
            && !active.done
        {
            active.done = true;
            state.finished = Some(outcome);
            self.shared.wake.notify_all();
        }
    }
}

/// Runs scans on worker threads and publishes only the current one.
pub struct ScanCoordinator {
    shared: Arc<Shared>,
    /// Workers that have not yet been observed finished; pruned on each start.
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl Default for ScanCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanCoordinator {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                wake: Condvar::new(),
            }),
            workers: Mutex::new(Vec::new()),
        }
    }

    /// Starts scanning `root`, superseding any running scan. The result
    /// presents logical size.
    pub fn start<R>(&self, root: PathBuf, reader: Arc<R>) -> ScanId
    where
        R: DirectoryReader + Send + Sync + ?Sized + 'static,
    {
        self.start_as(root, reader, SizeMetric::LogicalSize)
    }

    /// Like [`ScanCoordinator::start`], presenting `metric`.
    pub fn start_as<R>(&self, root: PathBuf, reader: Arc<R>, metric: SizeMetric) -> ScanId
    where
        R: DirectoryReader + Send + Sync + ?Sized + 'static,
    {
        self.start_with(move |ctx| ctx.scan_as(&root, &*reader, metric))
    }

    /// Starts an arbitrary job under a fresh ID, superseding any running
    /// scan. The job may ignore cancellation; its output is still discarded
    /// if it is no longer current when it finishes.
    pub fn start_with<F>(&self, job: F) -> ScanId
    where
        F: FnOnce(&ScanContext) -> Result<ScanResult, ScanError> + Send + 'static,
    {
        let ctx = {
            let mut state = self.shared.lock();
            if let Some(old) = state.current.take() {
                old.cancel.cancel();
            }
            state.progress = None;
            state.finished = None;
            state.next_id += 1;
            let id = ScanId(state.next_id);
            let cancel = CancelToken::new();
            state.current = Some(Active {
                id,
                cancel: cancel.clone(),
                done: false,
            });
            ScanContext {
                id,
                cancel,
                shared: Arc::clone(&self.shared),
            }
        };
        let id = ctx.id;
        let handle = thread::spawn(move || {
            let outcome = job(&ctx);
            ctx.finish(outcome);
        });
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        workers.retain(|w| !w.is_finished());
        workers.push(handle);
        id
    }

    /// Cancels the current scan, if any. Nothing from it is published after
    /// this returns, and unread events for it are dropped.
    pub fn cancel(&self) -> bool {
        let mut state = self.shared.lock();
        state.progress = None;
        state.finished = None;
        match state.current.take() {
            Some(old) => {
                old.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// Blocks until every started worker has returned, including cancelled
    /// or superseded ones. For shutdown and deterministic tests; a job that
    /// ignores cancellation delays this until it finishes.
    pub fn join_workers(&self) {
        let handles =
            std::mem::take(&mut *self.workers.lock().unwrap_or_else(PoisonError::into_inner));
        for handle in handles {
            let _ = handle.join();
        }
    }

    pub fn current_id(&self) -> Option<ScanId> {
        self.shared.lock().current.as_ref().map(|a| a.id)
    }

    /// Takes the next pending event without blocking. Progress is delivered
    /// before the finished result.
    pub fn try_next_event(&self) -> Option<ScanEvent> {
        take_event(&mut self.shared.lock())
    }

    /// Waits up to `timeout` for an event.
    pub fn next_event(&self, timeout: Duration) -> Option<ScanEvent> {
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.lock();
        loop {
            if let Some(event) = take_event(&mut state) {
                return Some(event);
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            state = self
                .shared
                .wake
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for ScanCoordinator {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn take_event(state: &mut State) -> Option<ScanEvent> {
    let id = state.current.as_ref()?.id;
    if let Some(progress) = state.progress.take() {
        return Some(ScanEvent::Progress { id, progress });
    }
    state
        .finished
        .take()
        .map(|outcome| ScanEvent::Finished { id, outcome })
}
