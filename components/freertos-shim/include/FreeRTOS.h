/*
 * Minimal FreeRTOS compatibility surface for the ArceOS Rust RT primitives.
 *
 * This is not a FreeRTOS kernel. It exposes only the small C ABI exercised by
 * the vendored QEMU RV32 demo and integration probes.
 */
#ifndef FREERTOS_H
#define FREERTOS_H

#include <stddef.h>
#include <stdint.h>

#include "FreeRTOSConfig.h"
#include "projdefs.h"

typedef uint32_t TickType_t;
typedef int32_t BaseType_t;
typedef uint32_t UBaseType_t;

typedef void *TaskHandle_t;
typedef void *QueueHandle_t;
typedef void *SemaphoreHandle_t;

#define pdMS_TO_TICKS( xTimeInMs ) ( ( TickType_t ) ( xTimeInMs ) )
#define portMAX_DELAY ( ( TickType_t ) 0xffffffffU )

#endif /* FREERTOS_H */
