# Rust TaskNotification（单任务、单槽）

调用方需要让服务任务收到一个 32 位通知值，不需要为每次发送分配消息，也不能让硬中断阻塞。普通 `wake` 会干扰目标正在等待的其他同步对象且不携带数据；SPSC `Queue` 有 FIFO 和 Full 语义，不符合「只保留最新通知」。IRQ 等待单元的 pending 不携带值，也不能独立决定超时是否消费值。这里每个 `ThreadCore` 持有一个单槽，复用调度器已有的 park 代次与唤醒凭据，不新增调度器状态。

## 接口与所有权

- `ThreadHandle::notification_sender()` 在任务上下文创建固定目标的 `TaskNotificationSender`。发送端持有目标核心的 `Arc`，可在注册 IRQ 前建立并保留，ISR 只借用它；不在 ISR 获取或释放句柄。
- `TaskNotification::wait(timeout)` 只等待当前任务的槽。成功取走值并清 pending，`0` 和 `u32::MAX` 都有效。`None` 可阻塞，零时长在合法任务上下文检查一次，不休眠。重复写入只保留最后一次，按槽状态锁中的顺序定义。
- 任务发送和硬 IRQ 发送共用一次短的 IRQ-save 槽更新。超时检查先于取值；到期不改 pending，后续等待可取走尚未消费的值。非零等待的成功或超时由取值时、槽锁内的单调时钟检查决定，不保证截止时间前写入但任务晚恢复时仍成功。
- 目标退出通过调度器的任务生命周期关闭槽并丢弃未消费值。关闭与发布使用同一状态锁：先关闭则发送返回 `Exited`，先发布则发送可成功，即使目标随后退出而未消费。持有发送端不延迟逻辑退出或栈回收，也不会访问已释放的槽。

## 唤醒与验证

- 等待先准备 scheduler park，再在槽锁下重查值和截止时间；若仍需等待，记录该次 park 的代次。发送者在锁内写值并获取代次，在锁外按代次唤醒。新 park 的代次和状态发布与代次检查共用任务调度锁；恢复 `Running` 的原子转换丢弃当前 park 的残留通知。旧唤醒不能进入下一次无关的 park。
- 退出路径的锁序是任务调度锁 → 运行队列锁 → 槽锁。发送不持槽锁进入调度器，退出关闭不调用调度器。槽锁内只读取非阻塞、不得逆序取锁的单调时钟。ISR 不分配、不打印、不 park；短锁在 SMP 竞争时可能自旋，不承诺硬实时上界。不涉及 FreeRTOS 动作、索引数组、ABI 或现有调用方迁移，可作为独立 API 回滚。

## Rust 示例

```rust
use ax_std::sync::{TaskNotification, TaskNotificationError, TaskNotificationSender};

fn receiver() -> Result<u32, TaskNotificationError> {
    TaskNotification::wait(None)
}

// 在创建接收任务后，可用其 ThreadHandle::notification_sender() 取得发送端。
fn producer(target: &TaskNotificationSender) -> Result<(), TaskNotificationError> {
    target.send(0) // 0 是有效值，不表示空槽。
}
```

## 验证

```sh
cargo test -p ax-task --features host-test --test host_sync_blocking task_notification
./scripts/riscv32/check-qemu-rv32-queue-irq.sh
```

同时运行默认 RV32 用例和 IRQ 探针的 CI 入口为 `./scripts/test/project-rtos-matrix.sh qemu`。

宿主测试覆盖先发后等、零值/覆盖、阻塞唤醒、目标退出和超时后的迟到唤醒。QEMU 宿主等接收者进入 `Blocked` 后发送 `N\n`，真实 UART RX IRQ 在 trap 内送出值 `0xc100004e`；任务用 `wait(None)`，不靠超时或轮询脱困。结果在任务上下文输出为 `RV32_NOTIFICATION_IRQ_OK bytes=2 value=c100004e`。两层证据不外推为板卡 IRQ 时延。
