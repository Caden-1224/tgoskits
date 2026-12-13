/*
 * C support for the FreeRTOS compatibility shim on ESP32-P4.
 *
 * The platform owns UART0 and the boot path; this file only forwards console
 * lines to the Rust app and reports the executing hart. It deliberately does
 * not reuse the QEMU NS16550 address.
 */
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>

#include "FreeRTOS.h"

extern void freertos_p4_console_line(const char *line);

static int output_quiet;

void freertos_p4_set_quiet(int quiet)
{
    __atomic_store_n(&output_quiet, quiet, __ATOMIC_RELAXED);
}

int xGetCoreID(void)
{
    unsigned long hart = 0;

    __asm__ volatile ("csrr %0, mhartid" : "=r" (hart));
    return (int) hart;
}

void vSendString(const char *s)
{
    if (s == NULL || __atomic_load_n(&output_quiet, __ATOMIC_RELAXED)) {
        return;
    }
    freertos_p4_console_line(s);
}

static char *append_unsigned(char *out, unsigned long value, unsigned base, int uppercase)
{
    char digits[32];
    const char *alphabet = uppercase ? "0123456789ABCDEF" : "0123456789abcdef";
    unsigned count = 0;

    if (value == 0) {
        *out++ = '0';
        return out;
    }
    while (value != 0) {
        digits[count++] = alphabet[value % base];
        value /= base;
    }
    while (count != 0) {
        *out++ = digits[--count];
    }
    return out;
}

static char *append_signed(char *out, long value)
{
    if (value < 0) {
        *out++ = '-';
        return append_unsigned(out, (unsigned long) (-value), 10, 0);
    }
    return append_unsigned(out, (unsigned long) value, 10, 0);
}

int sprintf(char *buffer, const char *format, ...)
{
    char *out = buffer;
    va_list args;

    va_start(args, format);
    while (*format != '\0') {
        if (*format != '%') {
            *out++ = *format++;
            continue;
        }
        format++;
        switch (*format) {
        case 'd':
        case 'i':
            out = append_signed(out, va_arg(args, int));
            break;
        case 'u':
            out = append_unsigned(out, va_arg(args, unsigned int), 10, 0);
            break;
        case 'x':
            out = append_unsigned(out, va_arg(args, unsigned int), 16, 0);
            break;
        case 'X':
            out = append_unsigned(out, va_arg(args, unsigned int), 16, 1);
            break;
        case 'l':
            format++;
            if (*format == 'u') {
                out = append_unsigned(out, va_arg(args, unsigned long), 10, 0);
            } else if (*format == 'd') {
                out = append_signed(out, va_arg(args, long));
            } else if (*format == 'x') {
                out = append_unsigned(out, va_arg(args, unsigned long), 16, 0);
            } else {
                *out++ = '?';
            }
            break;
        case 'c':
            *out++ = (char) va_arg(args, int);
            break;
        case 's': {
            const char *s = va_arg(args, const char *);
            if (s == NULL) {
                s = "(null)";
            }
            while (*s != '\0') {
                *out++ = *s++;
            }
            break;
        }
        case '%':
            *out++ = '%';
            break;
        default:
            *out++ = '%';
            *out++ = *format;
            break;
        }
        if (*format != '\0') {
            format++;
        }
    }
    va_end(args);
    *out = '\0';
    return (int) (out - buffer);
}
