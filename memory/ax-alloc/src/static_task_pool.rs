//! Bounded backing storage for one opt-in task construction transaction.

use core::{
    alloc::Layout,
    cell::{Cell, UnsafeCell},
    mem::MaybeUninit,
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[cfg(feature = "static-task-pool")]
pub use routing::{
    CAPACITY_BYTES, PoolError, construct, contains_address, heap_activity, is_constructing,
    slot_available,
};
#[cfg(feature = "static-task-pool")]
pub(crate) use routing::{allocate, contains, record_heap_allocation, record_heap_free, release};

struct Arena<const N: usize> {
    occupied: AtomicBool,
    owners: AtomicUsize,
    bytes: UnsafeCell<Aligned<N>>,
}

#[repr(align(16))]
struct Aligned<const N: usize>(MaybeUninit<[u8; N]>);

// SAFETY: a single construction lease allocates disjoint ranges. Each range
// has a separate owner count until the allocator receives it back, and the
// last owner publishes vacancy. An arena lends out only static storage.
unsafe impl<const N: usize> Sync for Arena<N> {}

impl<const N: usize> Arena<N> {
    const fn new() -> Self {
        Self {
            occupied: AtomicBool::new(false),
            owners: AtomicUsize::new(0),
            bytes: UnsafeCell::new(Aligned(MaybeUninit::uninit())),
        }
    }

    fn base(&self) -> *mut u8 {
        // SAFETY: compute the array address without referencing its contents.
        unsafe { (&raw mut (*self.bytes.get()).0).cast() }
    }

    fn reserve(&'static self) -> Result<Construction<N>, ()> {
        self.occupied
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| ())?;
        self.owners.store(1, Ordering::Relaxed);
        Ok(Construction {
            arena: self,
            end: Cell::new(0),
        })
    }

    fn contains(&self, address: usize) -> bool {
        address.wrapping_sub(self.base().addr()) < N
    }

    /// # Safety
    /// `ptr` must identify a live allocation from this arena, relinquished
    /// exactly once. The caller must not access the allocation afterwards.
    unsafe fn release(&self, ptr: NonNull<u8>) {
        debug_assert!(self.contains(ptr.addr().get()));
        self.release_owner();
    }

    fn release_owner(&self) {
        // Acquire previous owners' releases before publishing reuse.
        if self.owners.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.occupied.store(false, Ordering::Release);
        }
    }
}

struct Construction<const N: usize> {
    arena: &'static Arena<N>,
    end: Cell<usize>,
}

impl<const N: usize> Construction<N> {
    fn allocate(&self, layout: Layout) -> Result<NonNull<u8>, ()> {
        let base = self.arena.base();
        let old_end = self.end.get();
        let padding = base.wrapping_add(old_end).align_offset(layout.align());
        let start = old_end.checked_add(padding).ok_or(())?;
        let end = start.checked_add(layout.size().max(1)).ok_or(())?;
        if end > N {
            return Err(());
        }
        self.end.set(end);
        // At most one owner per byte plus this construction lease.
        self.arena.owners.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the nonempty aligned range lies entirely within the static
        // bytes, and advancing `end` excludes it from subsequent allocations.
        Ok(unsafe { NonNull::new_unchecked(base.add(start)) })
    }
}

impl<const N: usize> Drop for Construction<N> {
    fn drop(&mut self) {
        self.arena.release_owner();
    }
}

#[cfg(feature = "static-task-pool")]
mod routing {
    use core::{
        alloc::Layout,
        ptr::{self, NonNull},
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use ax_sync::PreemptIrqSaveGuard;

    use super::{Arena, Construction};
    use crate::AllocError;

    /// Backing bytes for one task's stack, context, and scheduler objects.
    pub const CAPACITY_BYTES: usize = 8 * 1024;
    static POOL: Arena<CAPACITY_BYTES> = Arena::new();
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static HEAP_ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
    static HEAP_FREES: AtomicUsize = AtomicUsize::new(0);

    /// Observes whether every allocation from the previous task was released.
    /// This is a snapshot, not a reservation.
    pub fn slot_available() -> bool {
        !POOL.occupied.load(Ordering::Acquire)
    }

    /// Reports whether an address lies in the static storage, not whether it
    /// identifies a live allocation or can be dereferenced.
    pub fn contains_address(address: usize) -> bool {
        POOL.contains(address)
    }

    /// System-wide wrapping counters (heap allocation attempts, frees).
    /// Take snapshots with unrelated heap traffic quiescent to audit a path.
    pub fn heap_activity() -> (usize, usize) {
        (
            HEAP_ALLOCATIONS.load(Ordering::SeqCst),
            HEAP_FREES.load(Ordering::SeqCst),
        )
    }

    pub(crate) fn record_heap_allocation() {
        HEAP_ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn record_heap_free() {
        HEAP_FREES.fetch_add(1, Ordering::SeqCst);
    }

    #[ax_percpu::def_percpu]
    static CONSTRUCTING: usize = 0;

    /// Reasons the construction lane could not be entered.
    #[derive(Debug, Eq, PartialEq)]
    pub enum PoolError {
        /// The previous task or its construction still owns pool storage.
        Occupied,
        /// No installed CPU area supplies the construction lane.
        NoCpuArea,
        /// This image does not register the compatible TLSF global allocator.
        UnsupportedAllocator,
    }

    struct Lane;

    impl Drop for Lane {
        fn drop(&mut self) {
            // SAFETY: the enclosing construction still holds the CPU guard.
            unsafe { ax_percpu::with_cpu_pin(|pin| CONSTRUCTING.write_current(pin, 0)) }
                .expect("construction lane must remain installed");
            ACTIVE.store(false, Ordering::Relaxed);
        }
    }

    /// Reserves the pool and directs Rust global allocations for this CPU
    /// into it until `initialize` returns. Neither a full pool nor a direct
    /// TLSF byte/page request during construction falls back to the heap.
    ///
    /// # Safety
    /// `initialize` must only construct an unpublished task: no unrelated
    /// callbacks, IRQ enablement, scheduling, or publication. The calling
    /// CPU-local area must stay installed throughout the call.
    pub unsafe fn construct<T>(initialize: impl FnOnce() -> T) -> Result<T, PoolError> {
        if cfg!(any(
            not(target_os = "none"),
            feature = "alloc-audit",
            feature = "tracking",
            test
        )) {
            return Err(PoolError::UnsupportedAllocator);
        }
        let _guard = PreemptIrqSaveGuard::new();
        let construction = POOL.reserve().map_err(|_| PoolError::Occupied)?;
        // SAFETY: the guard pins this CPU and masks interrupts. `Lane`
        // clears the slot before `construction` can be moved or dropped.
        let address = (&raw const construction).expose_provenance();
        unsafe { ax_percpu::with_cpu_pin(|pin| CONSTRUCTING.write_current(pin, address)) }
            .map_err(|_| PoolError::NoCpuArea)?;
        let _lane = Lane;
        ACTIVE.store(true, Ordering::Relaxed);
        Ok(initialize())
    }

    fn with_construction<T>(f: impl FnOnce(&Construction<CAPACITY_BYTES>) -> T) -> Option<T> {
        if !ACTIVE.load(Ordering::Relaxed) {
            return None;
        }
        // IRQ exclusion is enough to pin this synchronous lookup; dropping
        // this guard cannot call into the scheduler from the allocator.
        let _guard = ax_sync::IrqSaveGuard::new();
        // SAFETY: neither an IRQ nor a synchronous switch can change CPUs here.
        let address =
            unsafe { ax_percpu::with_cpu_pin(|pin| CONSTRUCTING.read_current(pin)) }.ok()?;
        let ptr = ptr::with_exposed_provenance::<Construction<CAPACITY_BYTES>>(address);
        // SAFETY: a nonnull pointer belongs to this CPU's IRQ-off `construct`
        // activation. The lease stays live until this synchronous call returns.
        unsafe { ptr.as_ref() }.map(f)
    }

    /// Returns whether Rust global allocations on this CPU target the pool.
    pub fn is_constructing() -> bool {
        with_construction(|_| ()).is_some()
    }

    pub(crate) fn allocate(layout: Layout) -> Option<Result<NonNull<u8>, AllocError>> {
        with_construction(|slot| slot.allocate(layout).map_err(|_| AllocError::NoMemory))
    }

    pub(crate) fn contains(ptr: NonNull<u8>) -> bool {
        contains_address(ptr.addr().get())
    }

    /// # Safety
    /// `ptr` must be a live pool allocation, uniquely relinquished once.
    pub(crate) unsafe fn release(ptr: NonNull<u8>) {
        // SAFETY: the caller relinquishes it under the GlobalAlloc contract.
        unsafe { POOL.release(ptr) };
    }
}

#[cfg(test)]
mod tests {
    use core::alloc::Layout;

    use super::Arena;

    #[test]
    fn slot_stays_reserved_until_construction_and_every_allocation_end() {
        static ARENA: Arena<64> = Arena::new();
        let large = Layout::from_size_align(48, 16).unwrap();
        let small = Layout::from_size_align(16, 16).unwrap();

        let construction = ARENA.reserve().unwrap();
        let first = construction.allocate(large).unwrap();
        let second = construction.allocate(small).unwrap();
        assert!(first.addr().get().is_multiple_of(16));
        assert!(ARENA.contains(second.addr().get()));
        assert_eq!(second.addr().get() - first.addr().get(), 48);
        assert!(construction.allocate(small).is_err());
        assert!(ARENA.reserve().is_err());
        drop(construction);

        // SAFETY: both pointers were allocated above and are relinquished once.
        unsafe { ARENA.release(first) };
        assert!(ARENA.reserve().is_err());
        // SAFETY: `second` is the remaining live allocation.
        unsafe { ARENA.release(second) };
        let next = ARENA.reserve().unwrap();
        let reused = next.allocate(large).unwrap();
        assert_eq!(reused, first);
        // SAFETY: the test owns `reused` and will no longer access it.
        unsafe { ARENA.release(reused) };
        assert!(ARENA.reserve().is_err());
        drop(next);
        assert!(ARENA.reserve().is_ok());
    }
}
