#ifndef PROJDEFS_H
#define PROJDEFS_H

#include <stdint.h>

typedef int32_t BaseType_t;
typedef uint32_t UBaseType_t;

#define pdFALSE ( ( BaseType_t ) 0 )
#define pdTRUE ( ( BaseType_t ) 1 )
#define pdPASS pdTRUE
#define pdFAIL pdFALSE

#define errQUEUE_FULL ( ( BaseType_t ) 0 )
#define errQUEUE_EMPTY ( ( BaseType_t ) 0 )
#define errQUEUE_BLOCKED ( ( BaseType_t ) -4 )
#define errQUEUE_YIELD ( ( BaseType_t ) -5 )

#define tskIDLE_PRIORITY ( ( UBaseType_t ) 0 )

#endif /* PROJDEFS_H */
