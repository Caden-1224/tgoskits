//! Single CPU only: a shorter Deadline controller keeps both peers ready until release.
use ax_std::{
    os::arceos::api::time::ax_monotonic_time,
    println,
    sync::atomic::{AtomicUsize, Ordering},
    thread::{self, SchedPolicy},
};

pub(super) fn run() {
    static ORDER: AtomicUsize = AtomicUsize::new(0);
    let saved = thread::get_current_policy().unwrap();
    let policy = |runtime_ms, deadline_ms| SchedPolicy::Deadline {
        runtime_ns: runtime_ms * 1_000_000u64,
        deadline_ns: deadline_ms * 1_000_000u64,
        period_ns: 5_000_000_000,
        flags: 0,
    };
    let now = || ax_monotonic_time().as_nanos() as u64;
    let start = now();
    thread::set_current_policy(policy(800, 1000)).expect("admit Deadline controller");
    // Create in reverse deadline order so FIFO would fail this check.
    let [late, early] = [4000, 2000].map(|ms| {
        let reservation = policy(100, ms);
        thread::Builder::new()
            .stack_size(8 * 1024)
            .policy(reservation)
            .spawn(move || {
                let rank = ORDER.fetch_add(1, Ordering::Relaxed);
                let at = now();
                assert_eq!(thread::get_current_policy().unwrap(), reservation);
                (rank, at)
            })
            .expect("admit Deadline peer")
    });
    let release = now();
    let setup_ns = release - start;
    assert!(setup_ns < 800_000_000, "Deadline setup took {setup_ns} ns");
    assert_eq!(
        ORDER.load(Ordering::Relaxed),
        0,
        "peer ran before release after {setup_ns} ns"
    );
    thread::set_current_policy(saved).expect("release Deadline peers");
    let (first, early_ns) = early.join().unwrap();
    let (second, late_ns) = late.join().unwrap();
    assert_eq!((first, second), (0, 1));
    assert!(release <= early_ns && early_ns <= late_ns);
    println!(
        "P4_DEADLINE_OK start_ns={start} release_ns={release} early_ns={early_ns} \
         late_ns={late_ns}"
    );
}
