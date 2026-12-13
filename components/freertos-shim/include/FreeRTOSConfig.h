#ifndef FREERTOS_CONFIG_H
#define FREERTOS_CONFIG_H

/* One tick is one millisecond. */
#define configTICK_RATE_HZ 1000
#define portTICK_PERIOD_MS 1

#define configMAX_PRIORITIES 8
#ifndef configMINIMAL_STACK_SIZE
#define configMINIMAL_STACK_SIZE 1024
#endif
#define configTOTAL_HEAP_SIZE ( 64 * 1024 )

#define configUSE_PREEMPTION 1
#define configUSE_TIME_SLICING 1
#define configUSE_IDLE_HOOK 0
#define configUSE_TICK_HOOK 0
#define configUSE_MUTEXES 1
#define configUSE_RECURSIVE_MUTEXES 0
#define configUSE_COUNTING_SEMAPHORES 0

#endif /* FREERTOS_CONFIG_H */
