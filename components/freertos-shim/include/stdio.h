#ifndef FREERTOS_SHIM_STDIO_H
#define FREERTOS_SHIM_STDIO_H

/* The demo uses only sprintf; libc is not linked into the bare-metal app. */
int sprintf( char * buffer, const char * format, ... );

#endif /* FREERTOS_SHIM_STDIO_H */
