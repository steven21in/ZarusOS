/* gputest.exe: checks the 3D driver's kernel device (\\.\ZarusGpu) the way Mesa's
   Intel Vulkan driver will use it: parameters, buffers, mapping, a context, one batch
   that writes a number through the GPU, a sync object, and the result read back.
   Run it with `wine GPUTEST.EXE` on the Surface. Built by build.sh (clang, MSVC ABI). */
typedef unsigned short u16; typedef unsigned int u32; typedef unsigned long long u64; typedef long long i64;
typedef long NTSTATUS; typedef void *HANDLE;
typedef struct { u16 Length, MaximumLength; u16 *Buffer; } UNICODE_STRING;
typedef struct { u32 Length; HANDLE RootDirectory; UNICODE_STRING *ObjectName; u32 Attributes; void *SecurityDescriptor, *SecurityQualityOfService; } OBJECT_ATTRIBUTES;
typedef struct { union { NTSTATUS Status; void *Pointer; }; u64 Information; } IO_STATUS_BLOCK;
__declspec(dllimport) NTSTATUS __stdcall NtCreateFile(HANDLE*, u32, OBJECT_ATTRIBUTES*, IO_STATUS_BLOCK*, i64*, u32, u32, u32, u32, void*, u32);
__declspec(dllimport) NTSTATUS __stdcall NtDeviceIoControlFile(HANDLE, HANDLE, void*, void*, IO_STATUS_BLOCK*, u32, void*, u32, void*, u32);
__declspec(dllimport) NTSTATUS __stdcall NtClose(HANDLE);
__declspec(dllimport) int __stdcall QueryPerformanceCounter(i64*);
__declspec(dllimport) int __stdcall QueryPerformanceFrequency(i64*);
__declspec(dllimport) void __stdcall ExitProcess(u32);
__declspec(dllimport) int printf(const char*, ...);

static HANDLE dev;
static int fails;
/* One DRM request: 0 or the Linux errno. */
static int drm(u32 nr, void *arg, u32 len) {
    IO_STATUS_BLOCK io = {0};
    NTSTATUS s = NtDeviceIoControlFile(dev, 0, 0, 0, &io, 0x4C470000u | (nr & 0xFFF) << 2, arg, len, arg, len);
    return s == 0 ? 0 : (int)(io.Information ? io.Information : 5);
}
static void check(const char *what, int ok) { printf("  %-34s %s\n", what, ok ? "ok" : "FAILED"); if (!ok) fails++; }
static u64 now_ns(void) { i64 c, f; QueryPerformanceCounter(&c); QueryPerformanceFrequency(&f); return (u64)(c / f) * 1000000000ull + (u64)(c % f) * 1000000000ull / (u64)f; }

int main(void) {
    static u16 name[] = L"\\??\\ZarusGpu";
    UNICODE_STRING us = { sizeof name - 2, sizeof name, name };
    OBJECT_ATTRIBUTES oa = { sizeof oa, 0, &us, 0x40, 0, 0 };
    IO_STATUS_BLOCK io;
    NTSTATUS s = NtCreateFile(&dev, 0xC0000000u, &oa, &io, 0, 0, 3, 1, 0, 0, 0);
    printf("gputest: open \\\\.\\ZarusGpu: %s (%#lx)\n", s == 0 ? "ok" : "no device", (unsigned long)s);
    if (s) { printf("gputest: no Intel GPU here (the emulator has none)\n"); return 2; }

    int v = 0; struct { int param, pad; int *value; } gp = { 4, 0, &v };
    check("chip id", drm(0x46, &gp, sizeof gp) == 0 && v != 0); printf("    device %#x\n", v);
    gp.param = 37; v = 0; check("softpin", drm(0x46, &gp, sizeof gp) == 0 && v == 1);
    gp.param = 9999; check("unknown parameter refused", drm(0x46, &gp, sizeof gp) == 22);

    struct { u64 size; u32 handle, pad; } cr = { 4096, 0, 0 }, ct = { 4096, 0, 0 };
    check("buffer for the batch", drm(0x5b, &cr, sizeof cr) == 0 && cr.handle);
    check("buffer for the result", drm(0x5b, &ct, sizeof ct) == 0 && ct.handle);
    struct { u32 handle, pad; u64 offset, flags, ext; } mo = { cr.handle, 0, 0, 2, 0 }, mt = { ct.handle, 0, 0, 2, 0 };
    check("map the batch", drm(0x64, &mo, sizeof mo) == 0 && mo.offset);
    check("map the result", drm(0x64, &mt, sizeof mt) == 0 && mt.offset);
    if (fails) goto end;
    u32 *batch = (u32 *)mo.offset; volatile u32 *res = (volatile u32 *)mt.offset;
    res[0] = 0;
    const u64 BATCH_VA = 0x200000, RES_VA = 0x100000;
    batch[0] = (0x20u << 23) | 2;            /* MI_STORE_DATA_IMM, 64-bit address */
    batch[1] = (u32)RES_VA; batch[2] = (u32)(RES_VA >> 32);
    batch[3] = 0x1A2B3C4D;
    batch[4] = 0x0Au << 23;                  /* MI_BATCH_BUFFER_END (opcode 0x0A, bits 28:23) */
    batch[5] = 0;

    struct { u32 ctx_id, flags; u64 ext; } cc = { 0, 0, 0 };
    check("context", drm(0x6d, &cc, sizeof cc) == 0 && cc.ctx_id);
    struct { u32 handle, flags; } so = { 0, 0 };
    check("sync object", drm(0xBF, &so, sizeof so) == 0 && so.handle);

    struct { u32 handle, nrel; u64 relocs, align, offset, flags, rsvd1, rsvd2; } obj[2] = {
        { ct.handle, 0, 0, 0, RES_VA, (1 << 4) | (1 << 3) | (1 << 2), 0, 0 },
        { cr.handle, 0, 0, 0, BATCH_VA, (1 << 4) | (1 << 3), 0, 0 } };
    struct { u32 handle, flags; } fence = { so.handle, 2 };
    struct { u64 buffers; u32 count, start, len, dr1, dr4, ncl; u64 cl, flags, rsvd1, rsvd2; } eb = {
        (u64)obj, 2, 0, 0, 0, 0, 1, (u64)&fence, 1 | (1 << 11) | (1 << 12) | (1 << 19), cc.ctx_id, 0 };
    u64 t0 = now_ns();
    int r = drm(0x69, &eb, sizeof eb);
    check("run the batch", r == 0); if (r) printf("    error %d\n", r);

    u32 hs[1] = { so.handle };
    struct { u64 handles; i64 timeout; u32 count, flags, first, pad; u64 deadline; } sw = { (u64)hs, (i64)(now_ns() + 2000000000ull), 1, 1, 0, 0, 0 };
    r = drm(0xC3, &sw, sizeof sw);
    check("wait for it", r == 0); if (r) printf("    error %d\n", r);
    printf("    took %llu us\n", (now_ns() - t0) / 1000);
    struct { u32 h, flags; i64 t; } gw = { ct.handle, 0, 1000000000 };
    check("result buffer idle", drm(0x6c, &gw, sizeof gw) == 0);
    check("the GPU wrote 0x1a2b3c4d", res[0] == 0x1A2B3C4D); printf("    read %#x\n", res[0]);

    struct { u64 addr, size; } un = { mo.offset, 4096 };
    IO_STATUS_BLOCK io2 = {0};
    check("unmap", NtDeviceIoControlFile(dev, 0, 0, 0, &io2, 0x4C47FFF0u, &un, sizeof un, &un, sizeof un) == 0);
    struct { u32 h, pad; } gc = { cr.handle, 0 };
    check("free a buffer", drm(0x09, &gc, sizeof gc) == 0);
end:
    NtClose(dev);
    printf("gputest: %s (%d failed)\n", fails ? "FAILED" : "PASSED", fails);
    return fails ? 1 : 0;
}
int mainCRTStartup(void) { ExitProcess((u32)main()); return 0; }
