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
#include "task.h"

extern void vSendString(const char *s);

static SemaphoreHandle_t probe_mutex;
static volatile unsigned probe_counter;
static volatile unsigned probe_tasks_done;
static volatile int probe_holder_ready;

static void mutex_worker(void *parameter)
{
    unsigned iterations = (unsigned) (uintptr_t) parameter;
    unsigned i;

    for (i = 0; i < iterations; i++) {
        if (xSemaphoreTake(probe_mutex, portMAX_DELAY) != pdTRUE) {
            vSendString("FREERTOS_MUTEX_FAIL take");
            return;
        }
        probe_counter++;
        xSemaphoreGive(probe_mutex);
        vTaskDelay(2);
    }
    probe_tasks_done++;
}

static void mutex_holder(void *parameter)
{
    (void) parameter;
    if (xSemaphoreTake(probe_mutex, portMAX_DELAY) != pdTRUE) {
        vSendString("FREERTOS_BOUNDARY_FAIL holder take");
        return;
    }
    probe_holder_ready = 1;
    vTaskDelay(50);
    xSemaphoreGive(probe_mutex);
    probe_tasks_done++;
}

void freertos_probe_mutex(void)
{
    probe_mutex = xSemaphoreCreateMutex();
    probe_counter = 0;
    probe_tasks_done = 0;

    if (probe_mutex == NULL) {
        vSendString("FREERTOS_MUTEX_FAIL create");
        return;
    }
    if (xTaskCreate(mutex_worker, "Mx1", 1024, (void *) (uintptr_t) 50, 2, NULL) != pdPASS
        || xTaskCreate(mutex_worker, "Mx2", 1024, (void *) (uintptr_t) 50, 1, NULL) != pdPASS) {
        vSendString("FREERTOS_MUTEX_FAIL task");
        return;
    }

    vTaskDelay(400);
    if (probe_tasks_done != 2 || probe_counter != 100) {
        vSendString("FREERTOS_MUTEX_FAIL result");
        return;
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
        vSendString("FREERTOS_BOUNDARY_FAIL invalid input");
        return;
    }

    if (xTaskCreate(NULL, "Bad", 1024, NULL, 1, NULL) != pdFALSE
        || xTaskCreate(mutex_worker, "Bad", 0, NULL, 1, NULL) != pdFALSE
        || xTaskCreate(mutex_worker, "Bad", 1024, NULL, 8, NULL) != pdFALSE) {
        vSendString("FREERTOS_BOUNDARY_FAIL task validation");
        return;
    }

    queue = xQueueCreate(1, sizeof(value));
    if (queue == NULL) {
        vSendString("FREERTOS_BOUNDARY_FAIL queue create");
        return;
    }
    if (xQueueSend(queue, &value, 0) != pdPASS
        || xQueueSend(queue, &value, 0) != errQUEUE_FULL
        || xQueueSend(queue, &value, 5) != errQUEUE_FULL
        || xQueueSend(queue, NULL, 0) != pdFALSE
        || xQueueReceive(queue, NULL, 0) != pdFALSE) {
        vSendString("FREERTOS_BOUNDARY_FAIL queue full timeout");
        return;
    }
    if (xQueueReceive(queue, &received, 0) != pdPASS || received != value) {
        vSendString("FREERTOS_BOUNDARY_FAIL queue receive");
        return;
    }
    if (xQueueReceive(queue, &received, 5) != errQUEUE_EMPTY) {
        vSendString("FREERTOS_BOUNDARY_FAIL queue empty timeout");
        return;
    }

    mutex = xSemaphoreCreateMutex();
    if (mutex == NULL || xSemaphoreTake(mutex, 0) != pdTRUE
        || xSemaphoreGive(mutex) != pdTRUE || xSemaphoreGive(mutex) != pdFALSE) {
        vSendString("FREERTOS_BOUNDARY_FAIL mutex ownership");
        return;
    }

    probe_mutex = xSemaphoreCreateMutex();
    probe_holder_ready = 0;
    probe_tasks_done = 0;
    if (probe_mutex == NULL
        || xTaskCreate(mutex_holder, "Hold", 1024, NULL, 1, NULL) != pdPASS) {
        vSendString("FREERTOS_BOUNDARY_FAIL holder create");
        return;
    }
    while (!probe_holder_ready) {
        vTaskDelay(1);
    }
    if (xSemaphoreTake(probe_mutex, 5) != pdFALSE) {
        vSendString("FREERTOS_BOUNDARY_FAIL mutex timeout");
        return;
    }
    vTaskDelay(60);
    if (xSemaphoreTake(probe_mutex, portMAX_DELAY) != pdTRUE
        || xSemaphoreGive(probe_mutex) != pdTRUE) {
        vSendString("FREERTOS_BOUNDARY_FAIL mutex after timeout");
        return;
    }
    vSendString("FREERTOS_BOUNDARY_OK");
}
