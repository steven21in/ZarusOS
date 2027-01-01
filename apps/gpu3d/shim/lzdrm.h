/* The drm shim's inside: what lzdrm.c (Windows) and the no-hardware stand-in share. */
#pragma once
#include <stdint.h>

/* Open the stand-in "chip": 0 on success. */
int lz_stub_open(void);
/* One Linux DRM request, answered with no hardware: 0 or -errno. GEM_MMAP_OFFSET
 * returns the memory's own address in `offset`, as the kernel's device does. */
int lz_stub_ioctl(unsigned request, void *arg);
/* Page-aligned zeroed memory, from lzdrm.c or the Linux test preload. */
void *lz_pages(uint64_t size);
void lz_pages_free(void *p, uint64_t size);
