/* Mesa's Intel Vulkan driver asks Linux's i915 for everything through a DRM file:
 * open, ioctl, mmap, close. This file gives it those calls on Zarus OS, where the
 * same requests go to the kernel's device \\.\ZarusGpu (src/gpu_drm*.rs) through
 * NtDeviceIoControlFile, with i915's own numbers and structs. The agreed form is in
 * README.md. libdrm's few helpers over ioctl are here too.
 *
 * LZ_GPU=stub uses the no-hardware stand-in (stub.c) in place of the kernel's device,
 * LZ_GPU=off reports no chip. LZ_GPU_TRACE=1 prints every request that fails, 2 prints them all. */
#include <errno.h>
#include <fcntl.h>
#include <io.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <windows.h>
#include <winternl.h>
#include <xf86drm.h>
#include "drm-uapi/i915_drm.h"
#include "sys/ioctl.h"
#include "sys/mman.h"
#include "lzdrm.h"

#define NODE "/dev/dri/renderD128"
#define FD_BASE 0x4C470000 /* our file numbers, far above the C library's */
#define MAX_FD 64
#define IOCTL_CODE(nr) (0x4C470000u | (((nr) & 0xFFF) << 2))
#define IOCTL_UNMAP 0x4C47FFF0u

typedef LONG LNTSTATUS;
typedef LNTSTATUS (NTAPI *ioctl_fn)(HANDLE, HANDLE, void *, void *, IO_STATUS_BLOCK *, ULONG, void *, ULONG, void *, ULONG);
static ioctl_fn nt_ioctl;

enum { FREE, DEVICE, SYNC };
static struct { int kind; HANDLE h; int drm_fd; uint32_t sync; } files[MAX_FD];
static SRWLOCK files_lock = SRWLOCK_INIT;
static int stub, trace;

static BOOL CALLBACK setup(INIT_ONCE *o, void *a, void **c) {
    (void)o; (void)a; (void)c;
    const char *m = getenv("LZ_GPU");
    stub = m && !strcmp(m, "stub") ? 1 : m && !strcmp(m, "off") ? -1 : 0;
    m = getenv("LZ_GPU_TRACE");
    trace = m ? atoi(m) : 0;
    nt_ioctl = (ioctl_fn)(void *)GetProcAddress(GetModuleHandleA("ntdll.dll"), "NtDeviceIoControlFile");
    return TRUE;
}
static void ready(void) {
    static INIT_ONCE once = INIT_ONCE_STATIC_INIT;
    InitOnceExecuteOnce(&once, setup, NULL, NULL);
}

static int slot(int fd) {
    unsigned i = (unsigned)fd - FD_BASE;
    return i < MAX_FD && files[i].kind != FREE ? (int)i : -1;
}

static int add(int kind, HANDLE h, int drm_fd, uint32_t sync) {
    int fd = -1;
    AcquireSRWLockExclusive(&files_lock);
    for (int i = 0; i < MAX_FD; i++)
        if (files[i].kind == FREE) {
            files[i].h = h; files[i].drm_fd = drm_fd; files[i].sync = sync; files[i].kind = kind;
            fd = FD_BASE + i;
            break;
        }
    ReleaseSRWLockExclusive(&files_lock);
    if (fd < 0) errno = EMFILE;
    return fd;
}

void *lz_pages(uint64_t size) { return VirtualAlloc(NULL, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE); }
void lz_pages_free(void *p, uint64_t size) { (void)size; VirtualFree(p, 0, MEM_RELEASE); }

/* These take the C library's place for the whole DLL (the linker finds ours first). */
int open(const char *path, int flags, ...) {
    if (strcmp(path, NODE)) {
        int mode = 0;
        if (flags & O_CREAT) { va_list a; va_start(a, flags); mode = va_arg(a, int); va_end(a); }
        return _open(path, flags, mode);
    }
    ready();
    HANDLE h = NULL;
    if (stub < 0 || (stub && lz_stub_open())) { errno = ENODEV; return -1; }
    if (!stub) {
        h = CreateFileW(L"\\\\.\\ZarusGpu", GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
                        NULL, OPEN_EXISTING, 0, NULL);
        if (h == INVALID_HANDLE_VALUE) {
            if (trace) fprintf(stderr, "[gpu] \\\\.\\ZarusGpu doesn't open (error %lu)\n", GetLastError());
            errno = ENODEV;
            return -1;
        }
    }
    int fd = add(DEVICE, h, -1, 0);
    if (fd < 0 && h) CloseHandle(h);
    return fd;
}

int close(int fd) {
    int i = slot(fd);
    if (i < 0) {
        if ((unsigned)fd - FD_BASE < MAX_FD) { errno = EBADF; return -1; }
        return _close(fd);
    }
    if (files[i].kind == SYNC) drmSyncobjDestroy(files[i].drm_fd, files[i].sync);
    else if (files[i].h) CloseHandle(files[i].h);
    AcquireSRWLockExclusive(&files_lock);
    files[i].kind = FREE;
    ReleaseSRWLockExclusive(&files_lock);
    return 0;
}

/* 0, or -errno. */
static int request(int i, ULONG code, void *arg, ULONG size) {
    IO_STATUS_BLOCK io;
    memset(&io, 0, sizeof io);
    LNTSTATUS s = nt_ioctl(files[i].h, NULL, NULL, NULL, &io, code, arg, size, arg, size);
    if (s == 0) return 0;
    int e = (int)io.Information; /* Linux's number, not the C library's */
    return e > 0 && e < 4096 ? -e : -EIO;
}

/* Linux's error numbers above 34 differ from Windows's: the driver compares by name. */
static int from_linux(int e) {
    switch (e) {
    case 62: return ETIME;
    case 110: return ETIMEDOUT;
    case 125: return ECANCELED;
    case 95: return EOPNOTSUPP;
    case 38: return ENOSYS;
    case 75: return EOVERFLOW;
    default: return e;
    }
}

int ioctl(int fd, unsigned long req, ...) {
    va_list a;
    va_start(a, req);
    void *arg = va_arg(a, void *);
    va_end(a);
    int i = slot(fd);
    if (i < 0 || files[i].kind != DEVICE || _IOC_TYPE(req) != 'd') { errno = i < 0 ? EBADF : ENOTTY; return -1; }
    int e = stub ? lz_stub_ioctl((unsigned)req, arg)
                 : -from_linux(-request(i, IOCTL_CODE(_IOC_NR(req)), arg, _IOC_SIZE(req)));
    if (trace > 1 || (trace && e))
        fprintf(stderr, "[gpu] request %02x (%lu bytes): %s %d\n", (unsigned)_IOC_NR(req), _IOC_SIZE(req), e ? "error" : "ok", -e);
    if (!e) return 0;
    errno = -e;
    return -1;
}

/* GEM_MMAP_OFFSET has already mapped the whole buffer into this process and gave its
 * address as the "offset", so mmap only notes how much of it is wanted. The driver
 * gives a mapping back in pieces, so the kernel is told at the last one. */
struct map { struct map *next; char *base; size_t size, live; int slot; };
static struct map *maps;
static SRWLOCK maps_lock = SRWLOCK_INIT;

static size_t pages(size_t n) { return (n + 4095) & ~(size_t)4095; }

void *mmap(void *addr, size_t length, int prot, int flags, int fd, long long offset) {
    (void)prot;
    int i = slot(fd);
    if (addr || (flags & MAP_FIXED) || i < 0 || files[i].kind != DEVICE || !offset) { errno = EINVAL; return MAP_FAILED; }
    struct map *m = malloc(sizeof *m);
    if (!m) { errno = ENOMEM; return MAP_FAILED; }
    m->base = (char *)(uintptr_t)offset;
    m->size = m->live = pages(length);
    m->slot = i;
    AcquireSRWLockExclusive(&maps_lock);
    m->next = maps;
    maps = m;
    ReleaseSRWLockExclusive(&maps_lock);
    return m->base;
}

int munmap(void *addr, size_t length) {
    struct map *gone = NULL;
    int found = 0;
    AcquireSRWLockExclusive(&maps_lock);
    for (struct map **p = &maps; *p; p = &(*p)->next) {
        struct map *m = *p;
        if ((char *)addr < m->base || (char *)addr >= m->base + m->size) continue;
        found = 1;
        size_t n = pages(length);
        m->live -= n < m->live ? n : m->live;
        if (!m->live) { gone = m; *p = m->next; }
        break;
    }
    ReleaseSRWLockExclusive(&maps_lock);
    if (gone) {
        struct { uint64_t addr, size; } u = { (uintptr_t)gone->base, gone->size };
        if (!stub && files[gone->slot].kind == DEVICE) request(gone->slot, IOCTL_UNMAP, &u, sizeof u);
        free(gone);
    }
    if (!found) { errno = EINVAL; return -1; }
    return 0;
}

int madvise(void *addr, size_t length, int advice) { (void)addr; (void)length; (void)advice; return 0; }

/* libdrm: one device, always PCI 00:02.0, what the chip itself says it is. */
int drmIoctl(int fd, unsigned long req, void *arg) {
    int r;
    do r = ioctl(fd, req, arg); while (r == -1 && (errno == EINTR || errno == EAGAIN));
    return r;
}

static int call(int fd, unsigned long req, void *arg) { return drmIoctl(fd, req, arg) ? -errno : 0; }

struct dev { drmDevice d; char *nodes[DRM_NODE_MAX]; char path[32]; drmPciBusInfo bus; drmPciDeviceInfo info; };

int drmGetDevice2(int fd, uint32_t flags, drmDevicePtr *out) {
    (void)flags;
    int id = 0, rev = 0;
    struct drm_i915_getparam p = { .param = I915_PARAM_CHIPSET_ID, .value = &id };
    struct drm_i915_getparam r = { .param = I915_PARAM_REVISION, .value = &rev };
    int e = call(fd, DRM_IOCTL_I915_GETPARAM, &p);
    if (e) return e;
    call(fd, DRM_IOCTL_I915_GETPARAM, &r);
    struct dev *v = calloc(1, sizeof *v);
    if (!v) return -ENOMEM;
    strcpy(v->path, NODE);
    for (int i = 0; i < DRM_NODE_MAX; i++) v->nodes[i] = v->path; /* only RENDER is available */
    v->bus.dev = 2;
    v->info.vendor_id = 0x8086;
    v->info.device_id = (uint16_t)id;
    v->info.revision_id = (uint8_t)rev;
    v->d.nodes = v->nodes;
    v->d.available_nodes = 1 << DRM_NODE_RENDER;
    v->d.bustype = DRM_BUS_PCI;
    v->d.businfo.pci = &v->bus;
    v->d.deviceinfo.pci = &v->info;
    *out = &v->d;
    return 0;
}

int drmGetDevices2(uint32_t flags, drmDevicePtr devices[], int max) {
    int fd = open(NODE, O_RDWR);
    if (fd < 0) return -errno;
    drmDevicePtr d;
    int e = drmGetDevice2(fd, flags, &d);
    close(fd);
    if (e) return e;
    if (devices && max > 0) devices[0] = d;
    else drmFreeDevice(&d);
    return 1;
}
void drmFreeDevice(drmDevicePtr *d) { if (d && *d) { free(*d); *d = NULL; } }
void drmFreeDevices(drmDevicePtr d[], int n) { for (int i = 0; i < n; i++) drmFreeDevice(&d[i]); }

drmVersionPtr drmGetVersion(int fd) {
    if (slot(fd) < 0) return NULL;
    drmVersionPtr v = calloc(1, sizeof *v);
    if (v) { v->version_major = 1; v->version_minor = 6; v->name = strdup("i915"); v->name_len = 4; }
    return v;
}
void drmFreeVersion(drmVersionPtr v) { if (v) { free(v->name); free(v); } }

int drmGetCap(int fd, uint64_t capability, uint64_t *value) {
    /* Syncobjs with timelines are part of the agreed set; nothing else of DRM is. */
    (void)fd;
    *value = capability == DRM_CAP_SYNCOBJ || capability == DRM_CAP_SYNCOBJ_TIMELINE;
    return 0;
}

int drmSyncobjCreate(int fd, uint32_t flags, uint32_t *handle) {
    struct drm_syncobj_create a = { .flags = flags };
    int e = call(fd, DRM_IOCTL_SYNCOBJ_CREATE, &a);
    if (!e) *handle = a.handle;
    return e;
}
int drmSyncobjDestroy(int fd, uint32_t handle) {
    struct drm_syncobj_destroy a = { .handle = handle };
    return call(fd, DRM_IOCTL_SYNCOBJ_DESTROY, &a);
}
int drmSyncobjWait(int fd, uint32_t *handles, unsigned n, int64_t timeout, unsigned flags, uint32_t *first) {
    struct drm_syncobj_wait a = { .handles = (uintptr_t)handles, .timeout_nsec = timeout, .count_handles = n, .flags = flags };
    int e = call(fd, DRM_IOCTL_SYNCOBJ_WAIT, &a);
    if (!e && first) *first = a.first_signaled;
    return e;
}
int drmSyncobjTimelineWait(int fd, uint32_t *handles, uint64_t *points, unsigned n, int64_t timeout, unsigned flags, uint32_t *first) {
    struct drm_syncobj_timeline_wait a = { .handles = (uintptr_t)handles, .points = (uintptr_t)points,
        .timeout_nsec = timeout, .count_handles = n, .flags = flags };
    int e = call(fd, DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT, &a);
    if (!e && first) *first = a.first_signaled;
    return e;
}
int drmSyncobjReset(int fd, const uint32_t *handles, uint32_t n) {
    struct drm_syncobj_array a = { .handles = (uintptr_t)handles, .count_handles = n };
    return call(fd, DRM_IOCTL_SYNCOBJ_RESET, &a);
}
int drmSyncobjSignal(int fd, const uint32_t *handles, uint32_t n) {
    struct drm_syncobj_array a = { .handles = (uintptr_t)handles, .count_handles = n };
    return call(fd, DRM_IOCTL_SYNCOBJ_SIGNAL, &a);
}
int drmSyncobjTimelineSignal(int fd, const uint32_t *handles, uint64_t *points, uint32_t n) {
    struct drm_syncobj_timeline_array a = { .handles = (uintptr_t)handles, .points = (uintptr_t)points, .count_handles = n };
    return call(fd, DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL, &a);
}
int drmSyncobjQuery2(int fd, uint32_t *handles, uint64_t *points, uint32_t n, uint32_t flags) {
    struct drm_syncobj_timeline_array a = { .handles = (uintptr_t)handles, .points = (uintptr_t)points, .count_handles = n, .flags = flags };
    return call(fd, DRM_IOCTL_SYNCOBJ_QUERY, &a);
}
int drmSyncobjQuery(int fd, uint32_t *handles, uint64_t *points, uint32_t n) { return drmSyncobjQuery2(fd, handles, points, n, 0); }
int drmSyncobjTransfer(int fd, uint32_t dst, uint64_t dst_point, uint32_t src, uint64_t src_point, uint32_t flags) {
    struct drm_syncobj_transfer a = { .src_handle = src, .dst_handle = dst, .src_point = src_point, .dst_point = dst_point, .flags = flags };
    return call(fd, DRM_IOCTL_SYNCOBJ_TRANSFER, &a);
}

/* A Linux "sync file" is one fence on its own. Inside one program a second syncobj
 * holding that fence does the same, so nothing more is asked of the kernel. */
int drmSyncobjExportSyncFile(int fd, uint32_t handle, int *out) {
    uint32_t copy;
    int e = drmSyncobjCreate(fd, 0, &copy);
    if (e) return e;
    e = drmSyncobjTransfer(fd, copy, 0, handle, 0, 0); /* fails while there is no fence yet, as on Linux */
    if (!e && (*out = add(SYNC, NULL, fd, copy)) < 0) e = -EMFILE;
    if (e) drmSyncobjDestroy(fd, copy);
    return e;
}
int drmSyncobjImportSyncFile(int fd, uint32_t handle, int sync_fd) {
    int i = slot(sync_fd);
    if (i < 0 || files[i].kind != SYNC || files[i].drm_fd != fd) return -EINVAL;
    return drmSyncobjTransfer(fd, handle, 0, files[i].sync, 0, 0);
}
/* Sharing with other programs isn't offered. */
int drmSyncobjHandleToFD(int fd, uint32_t handle, int *out) { (void)fd; (void)handle; (void)out; return -EOPNOTSUPP; }
int drmSyncobjFDToHandle(int fd, int obj_fd, uint32_t *handle) { (void)fd; (void)obj_fd; (void)handle; return -EOPNOTSUPP; }
