/*
 * FreeRTOS C ABI integration probes for the QEMU RV32 app.
 *
 * The upstream main_blinky demo covers task creation, delay and queue
 * send/receive. These probes cover the mutex and the invalid-input/timeout
 * boundaries required by the shim ticket.
 */
#include <stdint.h>

#include "FreeRTOS.h"
#include "queue.h"
#include "semaphore.h"
#include "stdio.h"
#include "task.h"

extern void vSendString(const char *s);
extern int xGetCoreID(void);

static int probe_failed;

#define PROBE_FAIL(message) do { \
    __atomic_store_n(&probe_failed, 1, __ATOMIC_RELAXED); \
    vSendString(message); \
    return; \
} while (0)

static SemaphoreHandle_t probe_mutex;
static unsigned probe_counter;
static unsigned probe_tasks_done;
static SemaphoreHandle_t probe_holder_mutex;
static unsigned probe_holder_ready;
static unsigned probe_holder_done;

static unsigned probe_done(void)
{
    return __atomic_load_n(&probe_tasks_done, __ATOMIC_ACQUIRE);
}

static void mutex_worker(void *parameter)
{
    unsigned iterations = (unsigned) (uintptr_t) parameter;
    unsigned i;

    for (i = 0; i < iterations; i++) {
        if (xSemaphoreTake(probe_mutex, portMAX_DELAY) != pdTRUE) {
            PROBE_FAIL("FREERTOS_MUTEX_FAIL take");
        }
        probe_counter++;
        xSemaphoreGive(probe_mutex);
        vTaskDelay(2);
    }
    __atomic_add_fetch(&probe_tasks_done, 1, __ATOMIC_ACQ_REL);
}

static void mutex_holder(void *parameter)
{
    QueueHandle_t release_queue = parameter;
    uint32_t token = 0;
    if (xSemaphoreTake(probe_holder_mutex, portMAX_DELAY) != pdTRUE) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL holder take");
    }
    __atomic_store_n(&probe_holder_ready, 1, __ATOMIC_RELEASE);
    /* Block so the creator can progress even when this worker has priority. */
    BaseType_t received = xQueueReceive(release_queue, &token, portMAX_DELAY);
    xSemaphoreGive(probe_holder_mutex);
    if (received != pdPASS || token != 1) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL holder release receive");
    }
    __atomic_store_n(&probe_holder_done, 1, __ATOMIC_RELEASE);
}

void freertos_probe_mutex(void)
{
    probe_mutex = xSemaphoreCreateMutex();
    probe_counter = 0;
    probe_tasks_done = 0;

    if (probe_mutex == NULL) {
        PROBE_FAIL("FREERTOS_MUTEX_FAIL create");
    }
    if (xTaskCreate(mutex_worker, "Mx1", 1536, (void *) (uintptr_t) 50, 2, NULL) != pdPASS
        || xTaskCreate(mutex_worker, "Mx2", 1536, (void *) (uintptr_t) 50, 1, NULL) != pdPASS) {
        PROBE_FAIL("FREERTOS_MUTEX_FAIL task");
    }

    for (unsigned wait = 0; wait < 200 && probe_done() != 2; wait++) {
        vTaskDelay(10);
    }
    unsigned done = probe_done();
    /* Read the protected counter only after both workers have finished. */
    unsigned count = done == 2 ? probe_counter : 0;
    if (done != 2 || count != 100) {
        char line[96];
        sprintf(line, "FREERTOS_MUTEX_FAIL result done=%u count=%u", done, count);
        PROBE_FAIL(line);
    }
    vSendString("FREERTOS_MUTEX_OK count=100");
}

void freertos_probe_boundaries(void)
{
    QueueHandle_t queue;
    SemaphoreHandle_t mutex;
    uint32_t value = 7;
    uint32_t received = 0;

    if (xQueueCreate(0, sizeof(value)) != NULL
        || xQueueCreate(1, 0) != NULL
        || xQueueCreate(1025, sizeof(value)) != NULL
        || xQueueCreate(1, 4097) != NULL
        || xQueueSend(NULL, &value, 0) != pdFALSE
        || xQueueReceive(NULL, &received, 0) != pdFALSE
        || xSemaphoreTake(NULL, 0) != pdFALSE
        || xSemaphoreGive(NULL) != pdFALSE) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL invalid input");
    }

    if (xTaskCreate(NULL, "Bad", 1024, NULL, 1, NULL) != pdFALSE
        || xTaskCreate(mutex_worker, "Bad", 0, NULL, 1, NULL) != pdFALSE
        || xTaskCreate(mutex_worker, "Bad", 1024, NULL, 8, NULL) != pdFALSE) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL task validation");
    }

    queue = xQueueCreate(1, sizeof(value));
    if (queue == NULL) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL queue create");
    }
    if (xQueueSend(queue, &value, 0) != pdPASS
        || xQueueSend(queue, &value, 0) != errQUEUE_FULL
        || xQueueSend(queue, &value, 5) != errQUEUE_FULL
        || xQueueSend(queue, NULL, 0) != pdFALSE
        || xQueueReceive(queue, NULL, 0) != pdFALSE) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL queue full timeout");
    }
    if (xQueueReceive(queue, &received, 0) != pdPASS || received != value) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL queue receive");
    }
    if (xQueueReceive(queue, &received, 5) != errQUEUE_EMPTY) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL queue empty timeout");
    }

    mutex = xSemaphoreCreateMutex();
    if (mutex == NULL || xSemaphoreTake(mutex, 0) != pdTRUE
        || xSemaphoreGive(mutex) != pdTRUE || xSemaphoreGive(mutex) != pdFALSE) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL mutex ownership");
    }

    probe_holder_mutex = xSemaphoreCreateMutex();
    probe_holder_ready = 0;
    probe_holder_done = 0;
    /* Reuse the now-empty queue instead of allocating a second one. */
    if (probe_holder_mutex == NULL
        || xTaskCreate(mutex_holder, "Hold", 1536, queue, 1, NULL) != pdPASS) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL holder create");
    }
    for (unsigned wait = 0; wait < 500; wait++) {
        if (__atomic_load_n(&probe_holder_ready, __ATOMIC_ACQUIRE)) {
            break;
        }
        vTaskDelay(10);
    }
    const uint32_t release = 1;
    if (!__atomic_load_n(&probe_holder_ready, __ATOMIC_ACQUIRE)) {
        (void) xQueueSend(queue, &release, 0);
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL holder timeout");
    }
    /* The holder cannot give the mutex until this timed take has returned. */
    BaseType_t timed_take = xSemaphoreTake(probe_holder_mutex, 5);
    BaseType_t sent = xQueueSend(queue, &release, 0);
    if (timed_take != pdFALSE) {
        xSemaphoreGive(probe_holder_mutex);
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL mutex timeout");
    }
    if (sent != pdPASS) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL holder release send");
    }
    for (unsigned wait = 0; wait < 500 && !__atomic_load_n(&probe_holder_done, __ATOMIC_ACQUIRE); wait++) {
        vTaskDelay(10);
    }
    if (!__atomic_load_n(&probe_holder_done, __ATOMIC_ACQUIRE)
        || xSemaphoreTake(probe_holder_mutex, 0) != pdTRUE
        || xSemaphoreGive(probe_holder_mutex) != pdTRUE) {
        PROBE_FAIL("FREERTOS_BOUNDARY_FAIL mutex after timeout");
    }
    vSendString("FREERTOS_BOUNDARY_OK");
}

/* Returns zero unless the runtime owns a heap stack of exactly this size. */
extern uintptr_t freertos_probe_stack_top(uintptr_t budget);

typedef struct {
    int core;
    unsigned budget;
    unsigned used;
    TaskHandle_t self;
    int done;
} context_probe_t;

#define READ_SP() ({ unsigned __sp; __asm__ volatile ("mv %0, sp" : "=r" (__sp)); __sp; })
#define STACK_FILL_PATTERN 0x5a5a5a5aU

static void context_worker(void *parameter)
{
    context_probe_t *probe = (context_probe_t *) parameter;
    unsigned mstatus;
    unsigned i;

    probe->self = xTaskGetCurrentTaskHandle();
    probe->core = xGetCoreID();
    unsigned top = freertos_probe_stack_top(probe->budget);
    unsigned base = top - probe->budget;
    unsigned sp = READ_SP();
    if (top < probe->budget || sp > top || sp <= base || (sp | base) % 4 != 0) {
        probe->used = probe->budget;
        __atomic_store_n(&probe->done, 1, __ATOMIC_RELEASE);
        return;
    }

    // RV32 has no red zone. Mask interrupts while touching unused words below SP.
    __asm__ volatile ("csrrci %0, mstatus, 8" : "=r" (mstatus) :: "memory");
    for (i = base; i < sp; i += 4) {
        *(volatile uint32_t *) i = STACK_FILL_PATTERN;
    }
    if (mstatus & 8) {
        __asm__ volatile ("csrsi mstatus, 8" ::: "memory");
    }

    for (i = 0; i < 20; i++) {
        vTaskDelay(2);
    }

    __asm__ volatile ("csrrci %0, mstatus, 8" : "=r" (mstatus) :: "memory");
    for (i = base; i < sp && *(volatile uint32_t *) i == STACK_FILL_PATTERN; i += 4) {
    }
    if (mstatus & 8) {
        __asm__ volatile ("csrsi mstatus, 8" ::: "memory");
    }
    probe->used = top - i;
    __atomic_store_n(&probe->done, 1, __ATOMIC_RELEASE);
}

void freertos_probe_context(unsigned stack_budget_bytes)
{
    static context_probe_t first;
    static context_probe_t second;
    TaskHandle_t first_handle = NULL;
    TaskHandle_t second_handle = NULL;
    char line[128];
    unsigned wait;

    unsigned depth = stack_budget_bytes / sizeof(uint32_t);

    if (depth < 1024) {
        PROBE_FAIL("FREERTOS_CONTEXT_FAIL budget");
    }
    first.budget = stack_budget_bytes;
    second.budget = stack_budget_bytes;
    first.done = 0;
    second.done = 0;
    if (xTaskCreate(context_worker, "CtxA", depth, &first, 2, &first_handle) != pdPASS
        || xTaskCreate(context_worker, "CtxB", depth, &second, 1, &second_handle) != pdPASS) {
        PROBE_FAIL("FREERTOS_CONTEXT_FAIL create");
    }
    for (wait = 0; wait < 500 && (!__atomic_load_n(&first.done, __ATOMIC_ACQUIRE)
                                || !__atomic_load_n(&second.done, __ATOMIC_ACQUIRE)); wait++) {
        vTaskDelay(10);
    }
    if (!__atomic_load_n(&first.done, __ATOMIC_ACQUIRE)
        || !__atomic_load_n(&second.done, __ATOMIC_ACQUIRE)) {
        PROBE_FAIL("FREERTOS_CONTEXT_FAIL timeout");
    }
    if (first.used >= stack_budget_bytes || second.used >= stack_budget_bytes) {
        PROBE_FAIL("FREERTOS_CONTEXT_FAIL stack bounds");
    }
    if (first.self == NULL || first.self != first_handle
        || second.self == NULL || second.self != second_handle || first_handle == second_handle) {
        PROBE_FAIL("FREERTOS_CONTEXT_FAIL task identity");
    }

    sprintf(line, "FREERTOS_TASK name=%s core=%d stack_budget=%u stack_used_lower_bound=%u",
            "CtxA", first.core, stack_budget_bytes, first.used);
    vSendString(line);
    sprintf(line, "FREERTOS_TASK name=%s core=%d stack_budget=%u stack_used_lower_bound=%u",
            "CtxB", second.core, stack_budget_bytes, second.used);
    vSendString(line);
    vSendString("FREERTOS_CONTEXT_OK");
}

int freertos_probe_ok(void)
{
    return !__atomic_load_n(&probe_failed, __ATOMIC_RELAXED);
}
