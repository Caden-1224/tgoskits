# Rust EventGroup（任务上下文）

EventGroup 用于把多项就绪条件汇聚成一个 32 位状态，让多个任务按不同条件阻塞。单独用信号量不能表达任意位/全部位；只用位图和广播也不够，因为先恢复的等待者会清除其他等待者应看到的位。

`ax-task` 持有状态，`axstd::sync` 重导出同一接口。不添加依赖、后台任务或配置，不影响现有调用方；不包含 FreeRTOS ABI、FromISR、异步等待或静态分配保证。

## 语义与同步

- 零掩码等待报错；零时长仅尝试一次，不睡眠，但仍要求可阻塞的任务上下文。成功返回清位前完整位图。自动清除的是等待掩码，未命中位不受影响；超时不清位。
- 置位把掩码并入位图。一次置位在同一个状态锁内，以同一完整快照判定所有已登记、未超时的等待者，保存各自结果，再统一清除请求清除的掩码。已经提交的结果不受后续清位/置位影响。非零超时和成功以该锁内的单调时钟采样为界：到期时不再接受新的成功，但此前保存的结果不会因任务晚恢复而改变。
- 等待的首次判定与登记共用状态锁；慢路径在锁外分配节点，然后重新检查状态再登记。置位只摘出符合条件的节点、提交其结果并更新位图，释放状态锁后逐一唤醒。每个登记复用一个 `WaitQueue`，由其谓词与通知代次关闭实际 park 前的窗口；不广播给未满足者，不新增调度器队列。置位需要扫描登记者，不保证任务恢复顺序或硬实时开销。
- 等待登记由调用栈拥有，成功、超时、调度器拒绝或展开时撤销。状态锁内不调用等待者或调度器通知。没有单独的关闭动作；借用或 `Arc` 保证对象在等待期间存活。回滚可移除这项新接口，不需要迁移数据。

## Rust 示例

```rust
use ax_std::sync::{EventGroup, EventWaitMode};

static READY: EventGroup = EventGroup::new(0);

// 在生产者任务内汇报 bit 0 或 bit 1（两个调用可来自不同任务）。
fn ready(bit: u32) {
    READY.set(bit);
}

// 在消费者任务等待两个条件都满足，取得完整快照并清掉 bit 0/1。
fn wait_for_both() -> Result<u32, ax_std::sync::EventGroupError> {
    READY.wait(0b11, EventWaitMode::All, true, None)
}
```

## 验证

```sh
cargo test -p ax-task --features host-test --test host_sync_blocking
./scripts/test/ax-task-host-suite.sh
```

`host_sync_blocking` 19 项通过，其中 3 项覆盖 EventGroup：同一快照的三名等待者、零时长轮询，以及在判定后入队前和已 park 两个阶段让置位或截止时间获胜。宿主验证复用真实线程 park/unpark 夹具和可控单调时钟，不作为板卡调度或中断延迟的证据。
