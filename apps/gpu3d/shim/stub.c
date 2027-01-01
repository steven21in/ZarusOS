/* A stand-in for the graphics chip: answers Mesa's Intel driver as i915 does on a
 * Surface Go (Intel HD 615), runs nothing, and calls every submission finished. It
 * lets the whole driver be tried where there is no such chip: LZ_GPU=stub.
 *
 * With LZ_GPU_DUMP=FILE every submission is written down: the buffers with their GPU
 * addresses and a checksum each, and the command batch word for word (LZ_GPU_DUMP_ALL=1:
 * every word of every buffer that isn't 0). The Linux build
 * of the driver with the same stand-in must write the same (test/compare.sh), so the
 * Windows build's shaders and commands are known to be right without the chip.
 *
 * LZ_GPU_PAINT=BYTES fills buffers of about that size with orange at every submission:
 * vktest's window test sets it to its window's size, to see the pictures on screen.
 *
 * The answers follow Mesa's src/intel/tools/intel_noop_drm_shim.c (MIT, see NOTICE). */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "drm-uapi/drm.h"
#include "drm-uapi/i915_drm.h"
#include "lzdrm.h"

#define DEVICE 0x591E
#define REVISION 2
#define MAX_BO 65536
#define PAGE 4096ull

struct bo { uint8_t *mem; uint64_t size; uint32_t tiling, stride; int used, user; };
static struct bo *bos;
static uint32_t next_id = 1; /* contexts, address spaces, syncobjs */
static FILE *dump;
static int submits;

/* One lock for all: this is a test device. */
static volatile int busy;
static void lock(void) { while (__atomic_exchange_n(&busy, 1, __ATOMIC_ACQUIRE)) ; }
static void unlock(void) { __atomic_store_n(&busy, 0, __ATOMIC_RELEASE); }

int lz_stub_open(void) {
    if (!bos && !(bos = lz_pages(MAX_BO * sizeof *bos))) return -1;
    const char *f = getenv("LZ_GPU_DUMP");
    if (f && *f && !dump) dump = fopen(f, "wb");
    return 0;
}

static struct bo *find(uint32_t h) { return h && h < MAX_BO && bos[h].used ? &bos[h] : NULL; }

static int make(uint64_t *size, uint32_t *handle, void *user) {
    if (!*size) return -EINVAL;
    *size = (*size + PAGE - 1) & ~(PAGE - 1);
    for (uint32_t h = 1; h < MAX_BO; h++) {
        if (bos[h].used) continue;
        void *m = user ? user : lz_pages(*size);
        if (!m) return -ENOMEM;
        bos[h] = (struct bo){ .mem = m, .size = *size, .used = 1, .user = user != NULL };
        *handle = h;
        return 0;
    }
    return -ENOMEM;
}

static int getparam(struct drm_i915_getparam *p) {
    int v;
    switch (p->param) {
    case I915_PARAM_CHIPSET_ID: v = DEVICE; break;
    case I915_PARAM_REVISION: v = REVISION; break;
    case I915_PARAM_CS_TIMESTAMP_FREQUENCY: v = 12000000; break;
    case I915_PARAM_HAS_ALIASING_PPGTT: v = I915_GEM_PPGTT_FULL; break;
    case I915_PARAM_NUM_FENCES_AVAIL: v = 32; break;
    case I915_PARAM_HAS_LLC: case I915_PARAM_HAS_BLT: case I915_PARAM_HAS_GEM:
    case I915_PARAM_HAS_RELAXED_DELTA: case I915_PARAM_HAS_RELAXED_FENCING:
    case I915_PARAM_HAS_WAIT_TIMEOUT: case I915_PARAM_HAS_EXECBUF2:
    case I915_PARAM_HAS_EXEC_SOFTPIN: case I915_PARAM_HAS_EXEC_CAPTURE:
    case I915_PARAM_HAS_EXEC_FENCE: case I915_PARAM_HAS_EXEC_FENCE_ARRAY:
    case I915_PARAM_HAS_EXEC_TIMELINE_FENCES: case I915_PARAM_HAS_CONTEXT_ISOLATION:
    case I915_PARAM_HAS_EXEC_ASYNC: case I915_PARAM_HAS_EXEC_NO_RELOC:
    case I915_PARAM_HAS_EXEC_BATCH_FIRST: v = 1; break;
    case I915_PARAM_CMD_PARSER_VERSION: v = 10; break;
    case I915_PARAM_MMAP_VERSION: v = 1; break;
    case I915_PARAM_MMAP_GTT_VERSION: v = 4; break;
    case I915_PARAM_SUBSLICE_TOTAL: v = 3; break;
    case I915_PARAM_EU_TOTAL: v = 24; break;
    case I915_PARAM_HAS_BSD: case I915_PARAM_HAS_VEBOX: case I915_PARAM_HAS_USERPTR_PROBE: v = 0; break;
    default: return -EINVAL;
    }
    *p->value = v;
    return 0;
}

/* HD 615 (GT2): 1 slice of 3 subslices of 8 execution units. */
static const uint8_t TOPOLOGY[] = { 1, 7, 0xFF, 0xFF, 0xFF };

static int query(struct drm_i915_query *q) {
    struct drm_i915_query_item *it = (void *)(uintptr_t)q->items_ptr;
    for (uint32_t i = 0; i < q->num_items; i++, it++) {
        void *out = (void *)(uintptr_t)it->data_ptr;
        union {
            struct drm_i915_query_topology_info t;
            struct drm_i915_query_engine_info e;
            struct drm_i915_query_memory_regions m;
            uint8_t raw[512];
        } u;
        int len;
        memset(&u, 0, sizeof u);
        switch (it->query_id) {
        case DRM_I915_QUERY_TOPOLOGY_INFO:
            u.t.max_slices = 1; u.t.max_subslices = 3; u.t.max_eus_per_subslice = 8;
            u.t.subslice_offset = 1; u.t.subslice_stride = 1; u.t.eu_offset = 2; u.t.eu_stride = 1;
            memcpy(u.t.data, TOPOLOGY, sizeof TOPOLOGY);
            len = sizeof u.t + sizeof TOPOLOGY;
            break;
        case DRM_I915_QUERY_ENGINE_INFO:
            u.e.num_engines = 1; /* the render engine */
            u.e.engines[0].engine.engine_class = I915_ENGINE_CLASS_RENDER;
            len = sizeof u.e + sizeof u.e.engines[0];
            break;
        case DRM_I915_QUERY_MEMORY_REGIONS:
            u.m.num_regions = 1;
            u.m.regions[0].region.memory_class = I915_MEMORY_CLASS_SYSTEM;
            u.m.regions[0].probed_size = 8ull << 30;
            u.m.regions[0].unallocated_size = ~0ull;
            len = sizeof u.m + sizeof u.m.regions[0];
            break;
        default: it->length = -EINVAL; continue;
        }
        if (it->length == 0) it->length = len;
        else if (it->length < len) it->length = -EINVAL;
        else { memcpy(out, &u, len); it->length = len; }
    }
    return 0;
}

static uint64_t checksum(const uint8_t *p, uint64_t n) {
    uint64_t h = 0xcbf29ce484222325ull, w;
    for (; n >= 8; p += 8, n -= 8) { memcpy(&w, p, 8); h = (h ^ w) * 0x100000001b3ull; h ^= h >> 29; }
    return h;
}

static int exec(struct drm_i915_gem_execbuffer2 *e) {
    struct drm_i915_gem_exec_object2 *o = (void *)(uintptr_t)e->buffers_ptr;
    if (!e->buffer_count) return -EINVAL;
    submits++;
    if (dump) fprintf(dump, "submit %d: %u buffers, flags %llx, batch +%x len %x\n", submits, e->buffer_count,
                      (unsigned long long)e->flags, e->batch_start_offset, e->batch_len);
    const char *paint = getenv("LZ_GPU_PAINT");
    uint64_t least = paint ? strtoull(paint, NULL, 10) : 0;
    uint32_t first = e->flags & I915_EXEC_BATCH_FIRST ? 0 : e->buffer_count - 1;
    for (uint32_t i = 0; i < e->buffer_count; i++) {
        struct bo *b = find(o[i].handle);
        if (!b) return -ENOENT;
        if (!(o[i].flags & EXEC_OBJECT_PINNED) || (o[i].offset & (PAGE - 1))) return -EINVAL;
        if (least && b->size >= least && b->size < least + least / 8)
            for (uint64_t k = 0; k < b->size / 4; k++) ((uint32_t *)b->mem)[k] = 0xFFFF8000;
        if (!dump) continue;
        fprintf(dump, " %012llx size %llx flags %llx sum %016llx\n",
                (unsigned long long)(o[i].offset & 0xFFFFFFFFFFFFull), (unsigned long long)b->size,
                (unsigned long long)o[i].flags, (unsigned long long)checksum(b->mem, b->size));
        if (i == first) {
            const uint32_t *w = (const uint32_t *)(b->mem + e->batch_start_offset);
            uint64_t n = (b->size - e->batch_start_offset) / 4;
            while (n && !w[n - 1]) n--;
            for (uint64_t k = 0; k < n; k++) fprintf(dump, "%s%08x", k % 8 ? " " : k ? "\n  " : "  ", w[k]);
            fprintf(dump, "\n");
        } else if (getenv("LZ_GPU_DUMP_ALL")) {
            const uint32_t *w = (const uint32_t *)b->mem;
            for (uint64_t k = 0; k < b->size / 4; k++) if (w[k]) fprintf(dump, "    +%llx %08x\n", (unsigned long long)k * 4, w[k]);
        }
    }
    if (dump) fflush(dump);
    return 0;
}

static int answer(unsigned request, void *arg) {
    switch (request) {
    case DRM_IOCTL_I915_GETPARAM: return getparam(arg);
    case DRM_IOCTL_I915_QUERY: return query(arg);
    case DRM_IOCTL_GET_CAP: ((struct drm_get_cap *)arg)->value = 1; return 0;
    case DRM_IOCTL_I915_GEM_CREATE: {
        struct drm_i915_gem_create *c = arg;
        uint64_t size = c->size; uint32_t h;
        int e = make(&size, &h, NULL);
        if (!e) { c->size = size; c->handle = h; }
        return e;
    }
    case DRM_IOCTL_I915_GEM_CREATE_EXT: {
        struct drm_i915_gem_create_ext *c = arg;
        uint64_t size = c->size; uint32_t h;
        int e = make(&size, &h, NULL);
        if (!e) { c->size = size; c->handle = h; }
        return e;
    }
    case DRM_IOCTL_I915_GEM_USERPTR: {
        struct drm_i915_gem_userptr *u = arg;
        uint64_t size = u->user_size; uint32_t h;
        if ((u->user_ptr | size) & (PAGE - 1)) return -EINVAL;
        int e = make(&size, &h, (void *)(uintptr_t)u->user_ptr);
        if (!e) u->handle = h;
        return e;
    }
    case DRM_IOCTL_GEM_CLOSE: {
        struct bo *b = find(((struct drm_gem_close *)arg)->handle);
        if (!b) return -EINVAL;
        if (!b->user) lz_pages_free(b->mem, b->size);
        b->used = 0;
        return 0;
    }
    case DRM_IOCTL_I915_GEM_MMAP_OFFSET: {
        struct drm_i915_gem_mmap_offset *m = arg;
        struct bo *b = find(m->handle);
        if (!b) return -ENOENT;
        m->offset = (uintptr_t)b->mem;
        return 0;
    }
    case DRM_IOCTL_I915_GEM_SET_TILING: {
        struct drm_i915_gem_set_tiling *t = arg;
        struct bo *b = find(t->handle);
        if (!b) return -ENOENT;
        b->tiling = t->tiling_mode; b->stride = t->stride;
        t->swizzle_mode = I915_BIT_6_SWIZZLE_NONE;
        return 0;
    }
    case DRM_IOCTL_I915_GEM_GET_TILING: {
        struct drm_i915_gem_get_tiling *t = arg;
        struct bo *b = find(t->handle);
        if (!b) return -ENOENT;
        t->tiling_mode = b->tiling;
        t->swizzle_mode = t->phys_swizzle_mode = I915_BIT_6_SWIZZLE_NONE;
        return 0;
    }
    case DRM_IOCTL_I915_GEM_CONTEXT_CREATE:
    case DRM_IOCTL_I915_GEM_CONTEXT_CREATE_EXT:
        ((struct drm_i915_gem_context_create *)arg)->ctx_id = next_id++;
        return 0;
    case DRM_IOCTL_I915_GEM_VM_CREATE: ((struct drm_i915_gem_vm_control *)arg)->vm_id = next_id++; return 0;
    case DRM_IOCTL_I915_GEM_CONTEXT_GETPARAM: {
        struct drm_i915_gem_context_param *p = arg;
        switch (p->param) {
        case I915_CONTEXT_PARAM_GTT_SIZE: p->value = 1ull << 48; return 0;
        case I915_CONTEXT_PARAM_VM: p->value = 1; return 0;
        default: return -EINVAL;
        }
    }
    case DRM_IOCTL_I915_GEM_GET_APERTURE: {
        struct drm_i915_gem_get_aperture *a = arg;
        a->aper_size = a->aper_available_size = 256ull << 20;
        return 0;
    }
    case DRM_IOCTL_I915_GEM_EXECBUFFER2:
    case DRM_IOCTL_I915_GEM_EXECBUFFER2_WR: return exec(arg);
    case DRM_IOCTL_I915_REG_READ: ((struct drm_i915_reg_read *)arg)->val = 1; return 0;
    case DRM_IOCTL_I915_GET_RESET_STATS: {
        struct drm_i915_reset_stats *s = arg;
        s->reset_count = s->batch_active = s->batch_pending = 0;
        return 0;
    }
    case DRM_IOCTL_SYNCOBJ_CREATE: ((struct drm_syncobj_create *)arg)->handle = next_id++; return 0;
    case DRM_IOCTL_SYNCOBJ_QUERY: {
        /* Every point has been reached. */
        struct drm_syncobj_timeline_array *a = arg;
        for (uint32_t i = 0; i < a->count_handles; i++) ((uint64_t *)(uintptr_t)a->points)[i] = 1ull << 40;
        return 0;
    }
    case DRM_IOCTL_SYNCOBJ_WAIT: ((struct drm_syncobj_wait *)arg)->first_signaled = 0; return 0;
    case DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT: ((struct drm_syncobj_timeline_wait *)arg)->first_signaled = 0; return 0;
    case DRM_IOCTL_I915_GEM_WAIT: ((struct drm_i915_gem_wait *)arg)->timeout_ns = 0; return 0;
    case DRM_IOCTL_I915_GEM_CONTEXT_DESTROY: case DRM_IOCTL_I915_GEM_CONTEXT_SETPARAM:
    case DRM_IOCTL_I915_GEM_VM_DESTROY: case DRM_IOCTL_I915_GEM_SET_CACHING:
    case DRM_IOCTL_I915_GEM_SET_DOMAIN: case DRM_IOCTL_SYNCOBJ_DESTROY:
    case DRM_IOCTL_SYNCOBJ_RESET: case DRM_IOCTL_SYNCOBJ_SIGNAL:
    case DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL: case DRM_IOCTL_SYNCOBJ_TRANSFER:
        return 0;
    }
    return -ENOTTY;
}

int lz_stub_ioctl(unsigned request, void *arg) {
    lock();
    int e = answer(request, arg);
    if (e == -ENOTTY && getenv("LZ_GPU_TRACE")) fprintf(stderr, "[gpu] no answer for %08x\n", request);
    unlock();
    return e;
}
