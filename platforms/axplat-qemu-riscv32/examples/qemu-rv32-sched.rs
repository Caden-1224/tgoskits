//! QEMU RV32 M-mode two-task context-switch smoke test.
//!
//! Two tasks run on independent 8 KiB stacks and hand the CPU to each other
//! with the RV32 `TaskContext`. Every resume verifies its own stack range,
//! stack-local pattern, task anchor in `tp`, and the saved `mepc`/`mstatus`
//! marker before printing its round. The first task to observe both rounds
//! complete switches back to the bootstrap context and exits through the
//! SiFive test finisher.

#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(target_arch = "riscv32")]
use axplat_qemu_riscv32::{console, power};

/// Bytes reserved for each task stack.
#[cfg(target_arch = "riscv32")]
const STACK_SIZE: usize = 8 * 1024;
/// Rounds each task prints before the demo exits.
#[cfg(target_arch = "riscv32")]
const ROUNDS: u32 = 5;
/// Machine previous-interrupt-enable bit checked across each handoff.
#[cfg(target_arch = "riscv32")]
const MSTATUS_MPIE: usize = 1 << 7;
/// Distinct `mepc` markers prove the handoff restores the saved machine PC.
#[cfg(target_arch = "riscv32")]
const MARKER_A_MEPC: usize = 0xA000_0000;
#[cfg(target_arch = "riscv32")]
const MARKER_B_MEPC: usize = 0xB000_0000;
/// Distinct `mstatus.MPIE` markers prove the handoff restores machine status.
#[cfg(target_arch = "riscv32")]
const MARKER_A_MSTATUS: usize = 0;
#[cfg(target_arch = "riscv32")]
const MARKER_B_MSTATUS: usize = 1 << 7;

#[cfg(target_arch = "riscv32")]
#[repr(align(16))]
struct AlignedStack([u8; STACK_SIZE]);

#[cfg(target_arch = "riscv32")]
static mut STACK_A: AlignedStack = AlignedStack([0; STACK_SIZE]);
#[cfg(target_arch = "riscv32")]
static mut STACK_B: AlignedStack = AlignedStack([0; STACK_SIZE]);
#[cfg(target_arch = "riscv32")]
static ANCHOR_A: u8 = 0;
#[cfg(target_arch = "riscv32")]
static ANCHOR_B: u8 = 0;
#[cfg(target_arch = "riscv32")]
static CONTEXTS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
#[cfg(target_arch = "riscv32")]
static ROUNDS_DONE: [core::sync::atomic::AtomicU32; 2] = [
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
];

#[cfg(target_arch = "riscv32")]
#[repr(align(64))]
struct CpuAreaStorage(core::mem::MaybeUninit<cpu_local::CpuAreaPrefix>);

#[cfg(target_arch = "riscv32")]
static mut CPU_AREA: CpuAreaStorage = CpuAreaStorage(core::mem::MaybeUninit::uninit());

#[cfg(target_arch = "riscv32")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    console::write_line("QEMU_RV32_SCHED_PANIC");
    power::system_off()
}

#[cfg(target_arch = "riscv32")]
#[unsafe(no_mangle)]
pub extern "Rust" fn __axplat_main(_cpu_id: usize, _arg: usize) -> ! {
    use core::{ptr::NonNull, sync::atomic::Ordering};

    use ax_cpu::{
        VirtAddr,
        context::{KernelTlsBase, TaskAnchor, TaskContext},
    };

    console::init();
    console::write_line("QEMU_RV32_SCHED_START");

    // Install a real cpu-local area so the RV32 register backend is exercised:
    // this publishes the boot context through tp and the area base through the
    // CPU scratch register.
    let area_base = unsafe { core::ptr::addr_of_mut!(CPU_AREA.0) as usize };
    let prefix =
        cpu_local::CpuAreaPrefix::initialize(cpu_local::CpuIndex::try_from(0).unwrap(), area_base)
            .unwrap();
    unsafe { core::ptr::addr_of_mut!(CPU_AREA.0).write(core::mem::MaybeUninit::new(prefix)) };
    let area = unsafe { cpu_local::CpuAreaRef::from_initialized_base(area_base) }.unwrap();
    unsafe { cpu_local::install_cpu_area(area) }.unwrap();
    let cpu_index = unsafe { cpu_local::current_cpu_index() }.unwrap();
    let pinned_base = unsafe { cpu_local::with_cpu_pin(|pin| pin.area().base()) }.unwrap();
    let current = unsafe { cpu_local::with_cpu_pin(|pin| cpu_local::current_context(pin)) }
        .unwrap()
        .unwrap();
    let boot_header: *mut cpu_local::ExecutionContextHeader =
        area.prefix().boot_context().header() as *const _ as *mut _;
    if cpu_index.as_u32() != 0 || pinned_base != area_base || current.as_ptr() != boot_header {
        console::write_line("QEMU_RV32_SCHED_FAIL cpu-area");
        power::system_off();
    }
    console::write_line("QEMU_RV32_CPU_AREA_OK");

    let mut contexts: [TaskContext; 3] = core::array::from_fn(|_| TaskContext::new());
    let stack_a = unsafe { stack_top(core::ptr::addr_of_mut!(STACK_A.0) as usize) };
    let stack_b = unsafe { stack_top(core::ptr::addr_of_mut!(STACK_B.0) as usize) };
    let anchor_a = NonNull::new(core::ptr::addr_of!(ANCHOR_A) as *mut u8).unwrap();
    let anchor_b = NonNull::new(core::ptr::addr_of!(ANCHOR_B) as *mut u8).unwrap();
    let tls = KernelTlsBase::new(0);

    contexts[0].init(
        task_a as *const () as usize,
        VirtAddr::from_usize(stack_a),
        tls,
    );
    contexts[0].set_task_anchor(TaskAnchor::new(anchor_a));
    contexts[0].mepc = MARKER_A_MEPC;
    contexts[0].mstatus = MARKER_A_MSTATUS;

    contexts[1].init(
        task_b as *const () as usize,
        VirtAddr::from_usize(stack_b),
        tls,
    );
    contexts[1].set_task_anchor(TaskAnchor::new(anchor_b));
    contexts[1].mepc = MARKER_B_MEPC;
    contexts[1].mstatus = MARKER_B_MSTATUS;

    // The bootstrap slot restores the boot context as the current task when a
    // task hands the CPU back.
    contexts[2].set_task_anchor(TaskAnchor::new(
        NonNull::new(boot_header).expect("boot context header is non-null"),
    ));
    CONTEXTS.store(contexts.as_mut_ptr() as usize, Ordering::Release);

    // Save the bootstrap context in slot 2 and enter task A. A task that
    // switches back to slot 2 resumes here.
    let contexts_ptr = contexts.as_mut_ptr();
    unsafe {
        (*contexts_ptr.add(2)).switch_to(&*contexts_ptr.add(0));
    }

    let resumed = unsafe { cpu_local::with_cpu_pin(|pin| cpu_local::current_context(pin)) }
        .unwrap()
        .unwrap();
    if resumed.as_ptr() != boot_header {
        console::write_line("QEMU_RV32_SCHED_FAIL resume");
        power::system_off();
    }
    console::write_line("QEMU_RV32_SCHED_RESUME_OK");
    console::write_line("QEMU_RV32_SCHED_OK");
    power::system_off()
}

#[cfg(target_arch = "riscv32")]
fn stack_top(base: usize) -> usize {
    (base + STACK_SIZE) & !15
}

#[cfg(target_arch = "riscv32")]
extern "C" fn task_a() -> ! {
    task_body(0)
}

#[cfg(target_arch = "riscv32")]
extern "C" fn task_b() -> ! {
    task_body(1)
}

/// One byte of a task's stack-resident integrity pattern.
#[cfg(target_arch = "riscv32")]
fn pattern_byte(index: usize, offset: usize) -> u8 {
    (index as u8 + 1)
        .wrapping_mul(37)
        .wrapping_add(offset as u8)
}

#[cfg(target_arch = "riscv32")]
fn task_body(index: usize) -> ! {
    use core::{
        ptr::{addr_of, addr_of_mut},
        sync::atomic::Ordering,
    };

    use ax_cpu::{context::TaskContext, registers};

    let name = if index == 0 { "TASK_A" } else { "TASK_B" };
    let next = 1 - index;
    let (stack_base, anchor) = unsafe {
        if index == 0 {
            (
                addr_of_mut!(STACK_A.0) as usize,
                addr_of!(ANCHOR_A) as usize,
            )
        } else {
            (
                addr_of_mut!(STACK_B.0) as usize,
                addr_of!(ANCHOR_B) as usize,
            )
        }
    };
    let expected_mepc = if index == 0 {
        MARKER_A_MEPC
    } else {
        MARKER_B_MEPC
    };
    let expected_mpie = if index == 0 {
        MARKER_A_MSTATUS & MSTATUS_MPIE
    } else {
        MARKER_B_MSTATUS & MSTATUS_MPIE
    };

    // The pattern lives in this task's stack frame and must survive every
    // round in which the other task runs on its own stack.
    let mut pattern = [0u8; 128];
    for (offset, byte) in pattern.iter_mut().enumerate() {
        // SAFETY: `byte` points into this task's live stack frame.
        unsafe { core::ptr::write_volatile(byte, pattern_byte(index, offset)) };
    }

    loop {
        let local = 0u8;
        let local_address = addr_of!(local) as usize;
        if local_address < stack_base || local_address >= stack_base + STACK_SIZE {
            console::write_line("QEMU_RV32_SCHED_FAIL stack");
            power::system_off();
        }
        if registers::read_tp() != anchor {
            console::write_line("QEMU_RV32_SCHED_FAIL tp");
            power::system_off();
        }
        if registers::read_mepc() != expected_mepc {
            console::write_line("QEMU_RV32_SCHED_FAIL mepc");
            power::system_off();
        }
        if registers::read_mstatus() & MSTATUS_MPIE != expected_mpie {
            console::write_line("QEMU_RV32_SCHED_FAIL mstatus");
            power::system_off();
        }
        let mut corrupt = false;
        for (offset, byte) in pattern.iter().enumerate() {
            // SAFETY: the array is a live local in this task's stack frame.
            let value = unsafe { core::ptr::read_volatile(byte) };
            if value != pattern_byte(index, offset) {
                corrupt = true;
            }
        }
        if corrupt {
            console::write_line("QEMU_RV32_SCHED_FAIL stack-data");
            power::system_off();
        }

        let round = ROUNDS_DONE[index].fetch_add(1, Ordering::AcqRel) + 1;
        console::print(format_args!("{name} {round}\r\n"));

        let contexts = CONTEXTS.load(Ordering::Acquire) as *mut TaskContext;
        if ROUNDS_DONE
            .iter()
            .all(|done| done.load(Ordering::Acquire) >= ROUNDS)
        {
            // SAFETY: the bootstrap context array outlives both tasks.
            unsafe {
                (*contexts.add(index)).switch_to(&*contexts.add(2));
            }
        }

        // SAFETY: both slots belong to the bootstrap context array and the
        // current task owns the switch boundary.
        unsafe {
            (*contexts.add(index)).switch_to(&*contexts.add(next));
        }
    }
}

#[cfg(not(target_arch = "riscv32"))]
fn main() {
    println!("qemu-rv32-sched example only runs on riscv32");
}
