/*
 * C support for the FreeRTOS compatibility shim on QEMU RISC-V virt.
 *
 * This file supplies the few platform/libc helpers the upstream demo expects.
 * It is compiled only into the QEMU RV32 freertos-demo app.
 */
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>

#include "FreeRTOS.h"
#include "riscv-virt.h"

#define UART0_BASE 0x10000000UL
#define UART_LSR 5U
#define UART_LSR_THRE 0x20U

static void uart_putc(char c)
{
    volatile uint8_t *uart = (volatile uint8_t *) UART0_BASE;

    while ((uart[UART_LSR] & UART_LSR_THRE) == 0) {
    }
    uart[0] = (uint8_t) c;
}

int xGetCoreID(void)
{
    return 0;
}

void vSendString(const char *s)
{
    if (s == NULL) {
        return;
    }
    while (*s != '\0') {
        if (*s == '\n') {
            uart_putc('\r');
        }
        uart_putc(*s++);
    }
    uart_putc('\r');
    uart_putc('\n');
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
