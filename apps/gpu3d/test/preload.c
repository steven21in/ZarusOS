/* The same no-hardware stand-in for the Linux build of the driver (LD_PRELOAD), so
 * that compare.sh can hold the commands of both builds side by side. Uses the real
 * libdrm over ioctl. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <xf86drm.h>
#include "../shim/lzdrm.h"

#define NODE "/dev/dri/renderD128"
static int gpu_fd[256];

void *lz_pages(uint64_t n) { void *p = mmap(NULL, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); return p == MAP_FAILED ? NULL : p; }
void lz_pages_free(void *p, uint64_t n) { munmap(p, n); }

int open(const char *path, int flags, ...) {
    va_list a; va_start(a, flags); int mode = va_arg(a, int); va_end(a);
    static int (*real)(const char *, int, ...);
    if (!real) real = dlsym(RTLD_NEXT, "open");
    if (strcmp(path, NODE)) return real(path, flags, mode);
    int fd = real("/dev/null", O_RDWR);
    if (fd >= 0 && fd < 256) gpu_fd[fd] = 1;
    lz_stub_open();
    return fd;
}
int open64(const char *path, int flags, ...) { va_list a; va_start(a, flags); int m = va_arg(a, int); va_end(a); return open(path, flags, m); }

int ioctl(int fd, unsigned long req, ...) {
    va_list a; va_start(a, req); void *arg = va_arg(a, void *); va_end(a);
    if (fd < 0 || fd > 255 || !gpu_fd[fd] || ((req >> 8) & 0xFF) != 'd') { errno = ENOTTY; return -1; }
    int e = lz_stub_ioctl((unsigned)req, arg);
    if (e) { errno = -e; return -1; }
    return 0;
}
/* As on Windows: a buffer's "offset" is its address. */
static void *map(void *addr, size_t n, int prot, int flags, int fd, off64_t off) {
    static void *(*real)(void *, size_t, int, int, int, off64_t);
    if (fd >= 0 && fd < 256 && gpu_fd[fd]) return (void *)off;
    if (!real) real = dlsym(RTLD_NEXT, "mmap64");
    return real(addr, n, prot, flags, fd, off);
}
void *mmap(void *a, size_t n, int p, int f, int fd, off_t o) { return map(a, n, p, f, fd, o); }
void *mmap64(void *a, size_t n, int p, int f, int fd, off64_t o) { return map(a, n, p, f, fd, o); }
int munmap(void *p, size_t n) { (void)p; (void)n; return 0; } /* a buffer's memory outlives its mappings */

drmVersionPtr drmGetVersion(int fd) { (void)fd; drmVersionPtr v = calloc(1, sizeof *v); v->name = strdup("i915"); return v; }
void drmFreeVersion(drmVersionPtr v) { free(v->name); free(v); }
int drmGetDevice2(int fd, uint32_t f, drmDevicePtr *o) {
    (void)fd; (void)f;
    static char path[] = NODE; static char *nodes[3] = { path, path, path };
    static drmPciBusInfo bus = { 0, 0, 2, 0 };
    static drmPciDeviceInfo info = { 0x8086, 0x591E, 0, 0, 2 };
    drmDevicePtr d = calloc(1, sizeof *d);
    *d = (drmDevice){ .nodes = nodes, .available_nodes = 1 << DRM_NODE_RENDER, .bustype = DRM_BUS_PCI };
    d->businfo.pci = &bus; d->deviceinfo.pci = &info;
    *o = d;
    return 0;
}
int drmGetDevices2(uint32_t f, drmDevicePtr d[], int n) { (void)n; drmGetDevice2(0, f, &d[0]); return 1; }
void drmFreeDevice(drmDevicePtr *d) { free(*d); *d = NULL; }
void drmFreeDevices(drmDevicePtr d[], int n) { while (n--) drmFreeDevice(&d[n]); }
