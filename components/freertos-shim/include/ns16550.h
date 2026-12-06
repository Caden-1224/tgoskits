#ifndef NS16550_H
#define NS16550_H

/* The demo only needs this header for its upstream include list. */
struct device {
    unsigned long addr;
};

void vOutNS16550( struct device * dev, unsigned char c );

#endif /* NS16550_H */
