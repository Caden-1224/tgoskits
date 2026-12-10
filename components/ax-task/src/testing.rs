//! Host-test task context and park primitives.
//!
//! The production scheduler requires an operating system `TaskRuntime`. Host
//! tests instead model one execution context per OS thread: a synthetic
//! `ThreadCore` carries the scheduling policy used for priority wake
//! selection, while blocking is implemented with the standard library's
//! thread park/unpark protocol. This keeps the synchronization algorithms
//! under test unchanged; only the runtime boundary is replaced.

use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    sync::{Mutex, OnceLock},
    thread_local,
    time::Duration,
};

use crate::{
    runtime::switch::{CurrentThreadPublication, ThreadIdentityV1},
    sched::SchedulePolicy,
    thread::{
        TaskError, ThreadCore, ThreadHandle, ThreadId, ThreadState, WaitWakeClaim,
        WaitWakeDelivery, WakeResult,
    },
    time::MonotonicDeadline,
};

thread_local! {
    static CURRENT_THREAD: RefCell<Option<HostCurrent>> = const { RefCell::new(None) };
    static BEFORE_EXACT_WAKE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    static BEFORE_PARK_COMMIT: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    static WAIT_CLAIM_DELIVERIES: Cell<usize> = const { Cell::new(0) };
    static BEFORE_WAIT_REGISTRATION: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    static TEST_CLOCK: RefCell<Option<Arc<AtomicU64>>> = const { RefCell::new(None) };
}

static NEXT_THREAD_SLOT: AtomicU32 = AtomicU32::new(1);
static BLOCKED_THREADS: AtomicUsize = AtomicUsize::new(0);
static PARK_EPOCH: AtomicUsize = AtomicUsize::new(0);
struct HostCurrent(ThreadHandle);

impl Drop for HostCurrent {
    fn drop(&mut self) {
        self.0
            .runtime_core_arc()
            .transition_state(ThreadState::Exited)
            .expect("host thread exits from Running");
        host_threads()
            .lock()
            .expect("host thread registry poisoned")
            .remove(&self.0.id());
    }
}

struct HostThread {
    thread: std::thread::Thread,
    active_park: Option<u64>,
}

static HOST_THREADS: OnceLock<Mutex<HashMap<ThreadId, HostThread>>> = OnceLock::new();

fn host_threads() -> &'static Mutex<HashMap<ThreadId, HostThread>> {
    HOST_THREADS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Captures one sample from the host monotonic clock used by the provider and
/// host park implementation.
pub(crate) fn now_ns() -> u64 {
    if let Some(now) = TEST_CLOCK.with(|clock| {
        clock
            .borrow()
            .as_ref()
            .map(|now| now.load(Ordering::Acquire))
    }) {
        return now;
    }
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    let elapsed = EPOCH.get_or_init(std::time::Instant::now).elapsed();
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX / 2)
}

/// Creates and installs the calling OS thread's synthetic scheduler context.
///
/// Idempotent: repeated calls leave the existing context and policy unchanged.
pub fn init_current_thread(policy: SchedulePolicy) -> Result<(), TaskError> {
    if CURRENT_THREAD.with(|current| current.borrow().is_some()) {
        return Ok(());
    }
    let id = ThreadId::from_parts(NEXT_THREAD_SLOT.fetch_add(1, Ordering::Relaxed), 1);
    let core = ThreadCore::new_host_test(id, policy)?;
    let handle = ThreadHandle::from_core(core);
    host_threads()
        .lock()
        .expect("host thread registry poisoned")
        .insert(
            id,
            HostThread {
                thread: std::thread::current(),
                active_park: None,
            },
        );
    CURRENT_THREAD.with(|current| *current.borrow_mut() = Some(HostCurrent(handle)));
    Ok(())
}

/// Returns the calling OS thread's synthetic scheduler handle.
pub(crate) fn current_handle() -> Result<ThreadHandle, TaskError> {
    CURRENT_THREAD
        .with(|current| current.borrow().as_ref().map(|current| current.0.clone()))
        .ok_or(TaskError::NoRunnableThread)
}

/// Returns the calling OS thread's synthetic scheduler core.
pub(crate) fn current_core() -> Result<Arc<ThreadCore>, TaskError> {
    Ok(current_handle()?.runtime_core_arc().clone())
}

/// Returns the calling OS thread's synthetic identity.
pub(crate) fn current_identity() -> ThreadIdentityV1 {
    match current_handle() {
        Ok(handle) => {
            let id = handle.id();
            ThreadIdentityV1::new(id.slot(), id.generation())
        }
        Err(_) => ThreadIdentityV1::NONE,
    }
}

/// Returns the calling OS thread's synthetic scheduler publication.
pub(crate) fn current_publication() -> CurrentThreadPublication {
    match current_core() {
        Ok(core) => CurrentThreadPublication::from_core(core.id(), &core),
        Err(_) => CurrentThreadPublication::NONE,
    }
}

/// Validates that the calling OS thread may block in a synchronization
/// primitive.
pub(crate) fn validate_blocking_context() -> Result<(), TaskError> {
    current_handle().map(|_| ())
}

/// Wakes the OS thread bound to a synthetic scheduler identity.
pub(crate) fn wake_thread(id: ThreadId) -> WakeResult {
    let threads = host_threads()
        .lock()
        .expect("host thread registry poisoned");
    match threads.get(&id) {
        Some(thread) => {
            thread.thread.unpark();
            WakeResult::Notified
        }
        None => WakeResult::Exited,
    }
}

/// Delivers a selected claim through the host park/unpark backend.
pub(crate) fn deliver_wait_claim(id: ThreadId, claim: &WaitWakeClaim) -> Option<WaitWakeDelivery> {
    let threads = host_threads()
        .lock()
        .expect("host thread registry poisoned");
    let thread = threads.get(&id)?;
    if thread.active_park != Some(claim.park_generation()) {
        claim.cancel_selected();
        return Some(WaitWakeDelivery::Cancelled);
    }
    if !claim.deliver_selected() {
        return Some(WaitWakeDelivery::Cancelled);
    }
    WAIT_CLAIM_DELIVERIES.with(|count| count.set(count.get() + 1));
    thread.thread.unpark();
    Some(WaitWakeDelivery::Delivered)
}

/// Number of exact park claims delivered by the calling synthetic task.
pub fn wait_claim_deliveries() -> usize {
    WAIT_CLAIM_DELIVERIES.with(Cell::get)
}

/// Pauses the next exact wake on this host thread, before scheduler delivery.
pub fn before_next_exact_wake(hook: impl FnOnce() + 'static) {
    BEFORE_EXACT_WAKE.with(|slot| assert!(slot.replace(Some(Box::new(hook))).is_none()));
}

pub(crate) fn run_before_exact_wake_hook() {
    if let Some(hook) = BEFORE_EXACT_WAKE.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

/// Pauses the next synthetic park before the host thread starts blocking.
pub fn before_next_park_commit(hook: impl FnOnce() + 'static) {
    BEFORE_PARK_COMMIT.with(|slot| assert!(slot.replace(Some(Box::new(hook))).is_none()));
}

/// Installs a controlled monotonic clock in nanoseconds for `f` on this host thread.
/// Install the same clock on all participants in a timed synchronization test.
pub fn with_monotonic_clock<T>(clock: Arc<AtomicU64>, f: impl FnOnce() -> T) -> T {
    struct RestoreClock(Option<Arc<AtomicU64>>);
    impl Drop for RestoreClock {
        fn drop(&mut self) {
            TEST_CLOCK.with(|clock| clock.replace(self.0.take()));
        }
    }
    let _restore = RestoreClock(TEST_CLOCK.with(|slot| slot.replace(Some(clock))));
    f()
}

/// Pauses the next conditional wait after a false predicate, before queue registration.
pub fn before_next_wait_registration(hook: impl FnOnce() + 'static) {
    BEFORE_WAIT_REGISTRATION.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(
            slot.is_none(),
            "a wait registration hook is already installed"
        );
        *slot = Some(Box::new(hook));
    });
}

pub(crate) fn run_wait_registration_hook() {
    if let Some(hook) = BEFORE_WAIT_REGISTRATION.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

/// Number of host threads currently blocked in a synthetic park.
pub fn blocked_thread_count() -> usize {
    BLOCKED_THREADS.load(Ordering::Acquire)
}

/// Cumulative number of synthetic park entries observed by this process.
pub fn park_epoch() -> usize {
    PARK_EPOCH.load(Ordering::Acquire)
}

/// Waits until at least `epoch` synthetic park entries have been observed.
///
/// Returns `false` if `timeout` elapses first. A cumulative epoch avoids the
/// race where a short timeout expires before the test thread polls the current
/// blocked count. This is a test helper rather than part of the scheduler
/// contract.
pub fn wait_until_blocked(epoch: usize, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while park_epoch() < epoch {
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::yield_now();
    }
    true
}

pub(crate) fn enter_blocked() {
    BLOCKED_THREADS.fetch_add(1, Ordering::AcqRel);
    PARK_EPOCH.fetch_add(1, Ordering::AcqRel);
}

pub(crate) fn leave_blocked() {
    BLOCKED_THREADS.fetch_sub(1, Ordering::AcqRel);
}

/// One synthetic park owned by a calling OS thread.
#[derive(Debug)]
pub(crate) struct HostPark {
    id: ThreadId,
    generation: u64,
    deadline: Option<MonotonicDeadline>,
}

impl HostPark {
    pub(crate) fn new(core: &ThreadCore) -> Result<Self, TaskError> {
        let id = core.id();
        let generation = core.next_park_generation()?;
        let mut threads = host_threads()
            .lock()
            .expect("host thread registry poisoned");
        let thread = threads
            .get_mut(&id)
            .expect("host current thread registered");
        assert!(thread.active_park.replace(generation).is_none());
        Ok(Self {
            id,
            generation,
            deadline: None,
        })
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn arm_deadline(&mut self, deadline: MonotonicDeadline) {
        self.deadline = Some(deadline);
    }

    /// Blocks until a wake is published or the optional deadline expires.
    ///
    /// Returns `true` when the deadline expired, matching
    /// `CurrentParkResume::deadline_expired`.
    pub(crate) fn commit(&mut self) -> bool {
        if let Some(hook) = BEFORE_PARK_COMMIT.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        enter_blocked();
        let deadline_expired = match self.deadline {
            None => {
                std::thread::park();
                false
            }
            Some(deadline) => {
                let now = now_ns();
                if now >= deadline.as_nanos() {
                    true
                } else {
                    let remaining = deadline.as_nanos() - now;
                    std::thread::park_timeout(Duration::from_nanos(remaining));
                    // An earlier return is either a notification or a spurious
                    // wake; the caller rechecks its predicate.
                    now_ns() >= deadline.as_nanos()
                }
            }
        };
        leave_blocked();
        deadline_expired
    }
}

impl Drop for HostPark {
    fn drop(&mut self) {
        let mut threads = host_threads()
            .lock()
            .expect("host thread registry poisoned");
        let thread = threads
            .get_mut(&self.id)
            .expect("host current thread registered");
        assert_eq!(thread.active_park.take(), Some(self.generation));
    }
}
