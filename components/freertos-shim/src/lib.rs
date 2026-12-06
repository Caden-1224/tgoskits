//! Minimal FreeRTOS C ABI over `ax-task` scheduling primitives.
//!
//! The shim is deliberately small. It is not a FreeRTOS kernel and does not
//! promise FreeRTOS's full API, heap model, or ISR behavior. The supported
//! subset is documented in `docs/design/freertos-c-abi.md` and exercised by
//! the `qemu-rv32-freertos` app.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

use alloc::{
    boxed::Box,
    collections::VecDeque,
    ffi::CString,
    string::{String, ToString},
    sync::Arc,
    vec,
    vec::Vec,
};
use core::{
    ffi::{c_char, c_void},
    ptr,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

use ax_task::{
    runtime::task_runtime,
    sched::{RtPriority, SchedulePolicy},
    sync::{Mutex, Semaphore, WaitQueue, sleep},
    thread::{ThreadBuilder, current::current_thread_id},
};

/// One FreeRTOS tick in milliseconds.
pub const TICK_MS: u64 = 1;
/// Highest accepted FreeRTOS task priority (0..=7).
pub const MAX_PRIORITIES: u32 = 8;
/// Largest queue accepted by the shim.
pub const MAX_QUEUE_LENGTH: usize = 1024;
/// Largest queue item accepted by the shim.
pub const MAX_QUEUE_ITEM_SIZE: usize = 4096;
/// Smallest task stack the shim allocates, in bytes.
///
/// FreeRTOS stack depths are in 4-byte words, but the Rust task entry needs
/// more than the upstream demo's 8 KiB request.
pub const MIN_TASK_STACK_BYTES: usize = 64 * 1024;
/// Largest task stack accepted by the shim, in bytes.
pub const MAX_TASK_STACK_BYTES: usize = 1024 * 1024;

const PD_TRUE: i32 = 1;
const PD_FALSE: i32 = 0;
const ERR_QUEUE_FULL: i32 = 0;
const ERR_QUEUE_EMPTY: i32 = 0;
const PORT_MAX_DELAY: u32 = u32::MAX;
const OWNER_NONE: u64 = 0;

type BaseType = i32;
type UBaseType = u32;
type TickType = u32;
type TaskFunction = Option<unsafe extern "C" fn(*mut c_void)>;

/// A task record kept alive for the lifetime of the program.
///
/// FreeRTOS task handles are opaque pointers. The shim never deletes a task,
/// so a non-null handle stays valid until the app exits.
pub struct TaskRecord {
    name: CString,
    id: u64,
}

static TASKS: Mutex<Vec<Arc<TaskRecord>>> = Mutex::new(Vec::new());

/// A bounded, dynamically sized queue with byte-copy semantics.
///
/// Unlike `ax_task::sync::Queue`, this is not a single-producer/single-consumer
/// type. Item slots are protected by a mutex, and the data/space counters are
/// counting semaphores, so task-context producers and consumers may share one
/// queue. ISR use is not supported.
pub struct ShimQueue {
    item_size: usize,
    state: Mutex<VecDeque<Box<[u8]>>>,
    data: Semaphore,
    space: Semaphore,
}

/// A minimal non-recursive mutex with an owner check on give.
pub struct ShimMutex {
    semaphore: Semaphore,
    owner: AtomicU64,
}

fn monotonic_now() -> ax_task::time::MonotonicInstant {
    task_runtime::monotonic_now()
}

fn tick_count() -> TickType {
    const NANOS_PER_TICK: u64 = TICK_MS * 1_000_000;
    (monotonic_now().as_nanos() / NANOS_PER_TICK) as TickType
}

fn ticks_to_duration(ticks: TickType) -> Duration {
    Duration::from_millis(u64::from(ticks) * TICK_MS)
}

fn wait_for_semaphore(semaphore: &Semaphore, ticks: TickType) -> bool {
    if ticks == 0 {
        return semaphore.try_down();
    }
    let result = if ticks == PORT_MAX_DELAY {
        semaphore.down()
    } else {
        semaphore.down_until(monotonic_now().deadline_after(ticks_to_duration(ticks)))
    };
    result.is_ok()
}

fn sleep_ticks(ticks: TickType) {
    if ticks == 0 {
        return;
    }
    sleep(ticks_to_duration(ticks));
}

fn current_task_id() -> u64 {
    current_thread_id()
        .map(|id| id.as_u64())
        .unwrap_or(OWNER_NONE)
}

fn task_record(handle: *mut TaskRecord) -> Option<&'static TaskRecord> {
    if handle.is_null() {
        None
    } else {
        // SAFETY: handles are only produced by `xTaskCreate`; the registry
        // keeps every record alive until the program exits.
        Some(unsafe { &*handle })
    }
}

fn current_task_record() -> Option<&'static TaskRecord> {
    let id = current_task_id();
    if id == OWNER_NONE {
        return None;
    }
    let tasks = TASKS.lock();
    tasks
        .iter()
        .find(|task| task.id == id)
        .map(|task| unsafe { &*Arc::as_ptr(task) })
}

/// Creates a FreeRTOS task backed by an `ax-task` kernel thread.
///
/// `usStackDepth` is interpreted in FreeRTOS words (4 bytes each). Priorities
/// `1..=7` map to FIFO real-time priorities; priority `0` uses the default fair
/// policy. The scheduler does not own a FreeRTOS idle task.
///
/// # Safety
///
/// The caller must pass a valid C function pointer and a `pvParameters` value
/// that remains valid for the task's lifetime.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xTaskCreate(
    px_task_code: TaskFunction,
    pc_name: *const c_char,
    us_stack_depth: u32,
    pv_parameters: *mut c_void,
    ux_priority: UBaseType,
    px_created_task: *mut *mut TaskRecord,
) -> BaseType {
    let Some(entry) = px_task_code else {
        return PD_FALSE;
    };
    if us_stack_depth == 0 || ux_priority >= MAX_PRIORITIES {
        return PD_FALSE;
    }
    let name = if pc_name.is_null() {
        "task".to_string()
    } else {
        // SAFETY: the caller supplies a NUL-terminated task name.
        match unsafe { core::ffi::CStr::from_ptr(pc_name) }.to_str() {
            Ok(name) if !name.is_empty() => name.to_string(),
            _ => return PD_FALSE,
        }
    };
    let stack_bytes = (us_stack_depth as usize)
        .saturating_mul(4)
        .clamp(MIN_TASK_STACK_BYTES, MAX_TASK_STACK_BYTES);
    let policy = if ux_priority == 0 {
        SchedulePolicy::default()
    } else {
        match RtPriority::new(ux_priority as u8) {
            Ok(priority) => SchedulePolicy::fifo(priority),
            Err(_) => return PD_FALSE,
        }
    };

    let ready = Arc::new(AtomicBool::new(false));
    let gate = Arc::new(WaitQueue::new());
    let task_ready = Arc::clone(&ready);
    let task_gate = Arc::clone(&gate);
    let parameters = pv_parameters as usize;
    let spawned = ThreadBuilder::new(String::from(name.as_str()))
        .stack_size(stack_bytes)
        .policy(policy)
        .spawn(move || {
            task_gate.wait_until(|| task_ready.load(Ordering::Acquire));
            // SAFETY: the C entry point and parameter pointer are supplied by
            // the caller and remain valid for the task's lifetime.
            unsafe { entry(parameters as *mut c_void) };
        });
    let handle = match spawned {
        Ok(handle) => handle,
        Err(_) => return PD_FALSE,
    };

    let record = Arc::new(TaskRecord {
        name: CString::new(name).unwrap_or_else(|_| CString::new("task").unwrap()),
        id: handle.id().as_u64(),
    });
    let raw = Arc::as_ptr(&record) as *mut TaskRecord;
    TASKS.lock().push(record);
    if !px_created_task.is_null() {
        // SAFETY: the caller supplied an output slot for the new handle.
        unsafe { ptr::write(px_created_task, raw) };
    }
    ready.store(true, Ordering::Release);
    gate.notify_all();
    drop(handle);
    PD_TRUE
}

/// Delays the calling task for at least `x_ticks_to_delay` ticks.
#[unsafe(no_mangle)]
pub extern "C" fn vTaskDelay(x_ticks_to_delay: TickType) {
    sleep_ticks(x_ticks_to_delay);
}

/// Delays until the next absolute wake time, advancing it by `x_time_increment`.
///
/// # Safety
///
/// `px_previous_wake_time` must point to a writable `TickType_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vTaskDelayUntil(
    px_previous_wake_time: *mut TickType,
    x_time_increment: TickType,
) {
    if px_previous_wake_time.is_null() {
        return;
    }
    // SAFETY: checked above; the FreeRTOS contract requires a valid pointer.
    let previous = unsafe { ptr::read(px_previous_wake_time) };
    let target = previous.wrapping_add(x_time_increment);
    let now = tick_count();
    let remaining = target.wrapping_sub(now);
    if (remaining as i32) > 0 {
        sleep_ticks(remaining);
    }
    // SAFETY: the caller supplied a writable tick location.
    unsafe { ptr::write(px_previous_wake_time, target) };
}

/// Returns the monotonic tick count (1 tick = 1 ms).
#[unsafe(no_mangle)]
pub extern "C" fn xTaskGetTickCount() -> TickType {
    tick_count()
}

/// Returns the current task handle, or null outside a created task.
#[unsafe(no_mangle)]
pub extern "C" fn xTaskGetCurrentTaskHandle() -> *mut TaskRecord {
    current_task_record()
        .map(|task| task as *const TaskRecord as *mut TaskRecord)
        .unwrap_or(ptr::null_mut())
}

/// Returns the task name. A null handle means the calling task.
///
/// # Safety
///
/// A non-null handle must come from `xTaskCreate`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pcTaskGetName(x_task_to_query: *mut TaskRecord) -> *mut c_char {
    let task = if x_task_to_query.is_null() {
        current_task_record()
    } else {
        task_record(x_task_to_query)
    };
    task.map(|task| task.name.as_ptr() as *mut c_char)
        .unwrap_or(ptr::null_mut())
}

/// The shim starts tasks immediately; there is no separate FreeRTOS scheduler
/// loop. This function returns after the tasks created by the caller exist.
#[unsafe(no_mangle)]
pub extern "C" fn vTaskStartScheduler() {}

/// Creates a bounded byte-copy queue.
#[unsafe(no_mangle)]
pub extern "C" fn xQueueCreate(
    ux_queue_length: UBaseType,
    ux_item_size: UBaseType,
) -> *mut ShimQueue {
    let length = ux_queue_length as usize;
    let item_size = ux_item_size as usize;
    if length == 0 || length > MAX_QUEUE_LENGTH || item_size == 0 || item_size > MAX_QUEUE_ITEM_SIZE
    {
        return ptr::null_mut();
    }
    Box::into_raw(Box::new(ShimQueue {
        item_size,
        state: Mutex::new(VecDeque::with_capacity(length)),
        data: Semaphore::new(0),
        space: Semaphore::new(length),
    }))
}

/// Copies one item into the queue, waiting up to `x_ticks_to_wait` for space.
///
/// # Safety
///
/// A non-null queue handle must come from `xQueueCreate`, and
/// `pv_item_to_queue` must point to at least the queue's item size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xQueueSend(
    x_queue: *mut ShimQueue,
    pv_item_to_queue: *const c_void,
    x_ticks_to_wait: TickType,
) -> BaseType {
    if x_queue.is_null() || pv_item_to_queue.is_null() {
        return PD_FALSE;
    }
    // SAFETY: handles are leaked by `xQueueCreate` and remain valid.
    let queue = unsafe { &*x_queue };
    if !wait_for_semaphore(&queue.space, x_ticks_to_wait) {
        return ERR_QUEUE_FULL;
    }
    let mut item = vec![0u8; queue.item_size].into_boxed_slice();
    // SAFETY: the caller guarantees `item_size` readable bytes.
    unsafe {
        ptr::copy_nonoverlapping(
            pv_item_to_queue as *const u8,
            item.as_mut_ptr(),
            queue.item_size,
        );
    }
    queue.state.lock().push_back(item);
    let _ = queue.data.up();
    PD_TRUE
}

/// Copies one item out of the queue, waiting up to `x_ticks_to_wait`.
///
/// # Safety
///
/// A non-null queue handle must come from `xQueueCreate`, and `pv_buffer` must
/// point to at least the queue's item size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xQueueReceive(
    x_queue: *mut ShimQueue,
    pv_buffer: *mut c_void,
    x_ticks_to_wait: TickType,
) -> BaseType {
    if x_queue.is_null() || pv_buffer.is_null() {
        return PD_FALSE;
    }
    // SAFETY: handles are leaked by `xQueueCreate` and remain valid.
    let queue = unsafe { &*x_queue };
    if !wait_for_semaphore(&queue.data, x_ticks_to_wait) {
        return ERR_QUEUE_EMPTY;
    }
    let item = queue.state.lock().pop_front();
    let Some(item) = item else {
        let _ = queue.data.up();
        return ERR_QUEUE_EMPTY;
    };
    // SAFETY: the caller guarantees `item_size` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(item.as_ptr(), pv_buffer as *mut u8, queue.item_size);
    }
    let _ = queue.space.up();
    PD_TRUE
}

/// Creates a minimal non-recursive mutex.
#[unsafe(no_mangle)]
pub extern "C" fn xSemaphoreCreateMutex() -> *mut ShimMutex {
    Box::into_raw(Box::new(ShimMutex {
        semaphore: Semaphore::new(1),
        owner: AtomicU64::new(OWNER_NONE),
    }))
}

/// Takes the mutex, waiting up to `x_ticks_to_wait`.
///
/// # Safety
///
/// A non-null handle must come from `xSemaphoreCreateMutex`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xSemaphoreTake(
    x_semaphore: *mut ShimMutex,
    x_ticks_to_wait: TickType,
) -> BaseType {
    if x_semaphore.is_null() {
        return PD_FALSE;
    }
    // SAFETY: handles are leaked by `xSemaphoreCreateMutex` and remain valid.
    let mutex = unsafe { &*x_semaphore };
    let current = current_task_id();
    if current == OWNER_NONE {
        return PD_FALSE;
    }
    if mutex.owner.load(Ordering::Acquire) == current {
        return PD_FALSE;
    }
    if !wait_for_semaphore(&mutex.semaphore, x_ticks_to_wait) {
        return PD_FALSE;
    }
    mutex.owner.store(current, Ordering::Release);
    PD_TRUE
}

/// Gives the mutex. Returns failure when the caller is not the owner.
///
/// # Safety
///
/// A non-null handle must come from `xSemaphoreCreateMutex`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xSemaphoreGive(x_semaphore: *mut ShimMutex) -> BaseType {
    if x_semaphore.is_null() {
        return PD_FALSE;
    }
    // SAFETY: handles are leaked by `xSemaphoreCreateMutex` and remain valid.
    let mutex = unsafe { &*x_semaphore };
    let current = current_task_id();
    if current == OWNER_NONE {
        return PD_FALSE;
    }
    if mutex
        .owner
        .compare_exchange(current, OWNER_NONE, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return PD_FALSE;
    }
    let _ = mutex.semaphore.up();
    PD_TRUE
}

#[cfg(all(test, feature = "host-test"))]
mod tests {
    use std::sync::{Mutex as StdMutex, MutexGuard};

    use super::*;

    static TEST_LOCK: StdMutex<()> = StdMutex::new(());

    fn test_lock() -> MutexGuard<'static, ()> {
        TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn init() {
        ax_task::testing::init_current_thread(SchedulePolicy::default())
            .expect("host-test scheduler context");
    }

    #[test]
    fn queue_rejects_invalid_sizes_and_handles_null_points() {
        let _serial = test_lock();
        init();
        assert!(xQueueCreate(0, 4).is_null());
        assert!(xQueueCreate(1, 0).is_null());
        assert!(xQueueCreate(MAX_QUEUE_LENGTH as u32 + 1, 4).is_null());
        assert!(xQueueCreate(1, MAX_QUEUE_ITEM_SIZE as u32 + 1).is_null());
        let mut value = 1u32;
        assert_eq!(
            unsafe { xQueueSend(ptr::null_mut(), &mut value as *mut u32 as *const c_void, 0) },
            PD_FALSE
        );
        assert_eq!(
            unsafe { xQueueReceive(ptr::null_mut(), &mut value as *mut u32 as *mut c_void, 0) },
            PD_FALSE
        );
    }

    #[test]
    fn queue_copies_items_and_reports_full_and_empty_timeouts() {
        let _serial = test_lock();
        init();
        let queue = xQueueCreate(1, core::mem::size_of::<u32>() as u32);
        assert!(!queue.is_null());
        let first = 0x1234_5678u32;
        let mut received = 0u32;
        assert_eq!(
            unsafe { xQueueSend(queue, &first as *const u32 as *const c_void, 0) },
            PD_TRUE
        );
        assert_eq!(
            unsafe { xQueueSend(queue, &first as *const u32 as *const c_void, 0) },
            ERR_QUEUE_FULL
        );
        assert_eq!(
            unsafe { xQueueReceive(queue, &mut received as *mut u32 as *mut c_void, 0) },
            PD_TRUE
        );
        assert_eq!(received, first);
        assert_eq!(
            unsafe { xQueueReceive(queue, &mut received as *mut u32 as *mut c_void, 5) },
            ERR_QUEUE_EMPTY
        );
    }

    #[test]
    fn mutex_enforces_a_single_owner() {
        let _serial = test_lock();
        init();
        let mutex = xSemaphoreCreateMutex();
        assert!(!mutex.is_null());
        assert_eq!(unsafe { xSemaphoreTake(mutex, 0) }, PD_TRUE);
        assert_eq!(unsafe { xSemaphoreTake(mutex, 0) }, PD_FALSE);
        assert_eq!(unsafe { xSemaphoreGive(mutex) }, PD_TRUE);
        assert_eq!(unsafe { xSemaphoreGive(mutex) }, PD_FALSE);
        assert_eq!(unsafe { xSemaphoreTake(ptr::null_mut(), 0) }, PD_FALSE);
        assert_eq!(unsafe { xSemaphoreGive(ptr::null_mut()) }, PD_FALSE);
    }

    #[test]
    fn task_api_rejects_invalid_arguments_and_handles_zero_delay() {
        let _serial = test_lock();
        init();
        let start = xTaskGetTickCount();
        assert!(xTaskGetCurrentTaskHandle().is_null());
        assert_eq!(
            unsafe {
                xTaskCreate(
                    None,
                    c"bad".as_ptr(),
                    1024,
                    ptr::null_mut(),
                    1,
                    ptr::null_mut(),
                )
            },
            PD_FALSE
        );
        assert_eq!(
            unsafe {
                xTaskCreate(
                    Some(dummy_task),
                    c"bad".as_ptr(),
                    0,
                    ptr::null_mut(),
                    1,
                    ptr::null_mut(),
                )
            },
            PD_FALSE
        );
        assert_eq!(
            unsafe {
                xTaskCreate(
                    Some(dummy_task),
                    c"bad".as_ptr(),
                    1024,
                    ptr::null_mut(),
                    MAX_PRIORITIES,
                    ptr::null_mut(),
                )
            },
            PD_FALSE
        );
        vTaskDelay(0);
        assert!(xTaskGetTickCount() >= start);
    }

    unsafe extern "C" fn dummy_task(_: *mut c_void) {}
}
