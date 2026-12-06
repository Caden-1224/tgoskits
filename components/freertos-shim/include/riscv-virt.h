#ifndef RISCV_VIRT_H
#define RISCV_VIRT_H

#include "FreeRTOS.h"

#define NS16550_ADDR 0x10000000UL

#ifdef __cplusplus
extern "C" {
#endif

int xGetCoreID( void );
void vSendString( const char * s );

#ifdef __cplusplus
}
#endif

#endif /* RISCV_VIRT_H */
