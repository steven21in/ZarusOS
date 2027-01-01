// Test of DLLs shared between programs (src/nt/image.rs): several processes load the
// same big DLL. Run it as `imagetest.exe BIG.DLL`; the last line says how it went.
//
//   x86_64-w64-mingw32-gcc -O2 -o imagetest.exe imagetest.c
//
// Checked: a second process adds little memory; a process that makes a page writable
// and changes it doesn't change the others'; writing without that right crashes; the
// writable data starts out unchanged in each process; every page that is only read is
// what the file says, moved to where the DLL is; and a mapped file that is replaced and
// whose space on the disk is written over still reads as it was.
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static unsigned long long avail(void) {
    Sleep(1200); // Wine keeps its last answer for a second
    MEMORYSTATUSEX m = {sizeof m};
    GlobalMemoryStatusEx(&m);
    return m.ullAvailPhys;
}

static IMAGE_SECTION_HEADER *section(HMODULE h, DWORD wanted, DWORD unwanted) {
    IMAGE_NT_HEADERS *nt = (void *)((char *)h + ((IMAGE_DOS_HEADER *)h)->e_lfanew);
    IMAGE_SECTION_HEADER *s = IMAGE_FIRST_SECTION(nt);
    for (int i = 0; i < nt->FileHeader.NumberOfSections; i++)
        if ((s[i].Characteristics & wanted) == wanted && !(s[i].Characteristics & unwanted)) return s + i;
    return 0;
}

#define DATA 65536 // bytes of writable data compared

static unsigned sum(volatile unsigned char *p, unsigned n) {
    unsigned s = 0;
    for (unsigned i = 0; i < n; i++) s = s * 31 + p[i];
    return s;
}

// The start of the writable data, without the stack cookie: the loader picks a new one
// in every process.
static unsigned data_sum(HMODULE h, volatile unsigned char *var, unsigned n) {
    IMAGE_NT_HEADERS *nt = (void *)((char *)h + ((IMAGE_DOS_HEADER *)h)->e_lfanew);
    IMAGE_LOAD_CONFIG_DIRECTORY *lc = (void *)((char *)h + nt->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG].VirtualAddress);
    unsigned long long cookie = lc->SecurityCookie - (unsigned long long)(size_t)var;
    unsigned s = 0;
    for (unsigned i = 0; i < n; i++)
        if (i - cookie >= 8) s = s * 31 + var[i];
    return s;
}

// Only mapped, not started: the pages are then exactly the file's in every process.
static HMODULE load(const char *dll) { return LoadLibraryExA(dll, 0, DONT_RESOLVE_DLL_REFERENCES); }

static HANDLE ready, go; // events the children inherit
static char want[16];    // the data's sum in the first process

static int child(const char *how, const char *dll) {
    DWORD t = GetTickCount();
    HMODULE h = load(dll);
    if (!h) return 10;
    IMAGE_SECTION_HEADER *text = section(h, IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_WRITE), *data = section(h, IMAGE_SCN_MEM_WRITE, 0);
    volatile unsigned char *code = (unsigned char *)h + text->VirtualAddress + 0x5000, *var = (unsigned char *)h + data->VirtualAddress;
    unsigned d = data_sum(h, var, DATA);
    printf("  child '%s': at %p in %lu ms, code %08x, data %08x\n", how, (void *)h, GetTickCount() - t, sum(code, 4096), d);
    fflush(stdout);
    if (d != strtoul(want, 0, 16)) return 15; // somebody else's changes
    if (!strcmp(how, "crash")) {
        code[0] ^= 0xFF; // must not work
        return 11;
    }
    if (!strcmp(how, "change")) {
        DWORD old;
        if (!VirtualProtect((void *)code, 4096, PAGE_READWRITE, &old)) return 12;
        unsigned char was = code[0];
        code[0] = was ^ 0xFF;
        var[0] ^= 0xFF;
        if (code[0] != (unsigned char)(was ^ 0xFF)) return 13;
        VirtualProtect((void *)code, 4096, old, &old);
        if (code[0] != (unsigned char)(was ^ 0xFF)) return 14;
    }
    SetEvent(ready);
    WaitForSingleObject(go, 60000);
    return 0;
}

static HANDLE start(const char *how, const char *dll) {
    char exe[MAX_PATH], cmd[800];
    GetModuleFileNameA(0, exe, MAX_PATH);
    sprintf(cmd, "\"%s\" --%s %s %llu %llu %s", exe, how, dll, (unsigned long long)(size_t)ready, (unsigned long long)(size_t)go, want);
    STARTUPINFOA si = {sizeof si};
    PROCESS_INFORMATION pi;
    if (!CreateProcessA(exe, cmd, 0, 0, 1, 0, 0, 0, &si, &pi)) return 0;
    CloseHandle(pi.hThread);
    return pi.hProcess;
}

static int bad;
static void check(const char *what, int ok) {
    printf("%s %s\n", ok ? "ok  " : "FAIL", what);
    fflush(stdout);
    bad += !ok;
}

static DWORD ended(HANDLE p) {
    DWORD code = 99;
    WaitForSingleObject(p, 60000);
    GetExitCodeProcess(p, &code);
    return code;
}

// Every byte of the DLL's read-only parts against its file.
static int as_in_file(const char *path, HMODULE h) {
    HANDLE f = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ, 0, OPEN_EXISTING, 0, 0);
    IMAGE_NT_HEADERS *nt = (void *)((char *)h + ((IMAGE_DOS_HEADER *)h)->e_lfanew);
    IMAGE_SECTION_HEADER *s = IMAGE_FIRST_SECTION(nt);
    IMAGE_DATA_DIRECTORY rel = nt->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_BASERELOC];
    char head[4096];
    DWORD n;
    if (f == INVALID_HANDLE_VALUE || !ReadFile(f, head, sizeof head, &n, 0)) return 0;
    unsigned long long moved = (size_t)h - ((IMAGE_NT_HEADERS *)(head + ((IMAGE_DOS_HEADER *)head)->e_lfanew))->OptionalHeader.ImageBase;
    enum { STEP = 1 << 20 };
    unsigned char *buf = malloc(STEP);
    int good = 1;
    for (int i = 0; i < nt->FileHeader.NumberOfSections; i++) {
        if (s[i].Characteristics & IMAGE_SCN_MEM_WRITE) continue;
        DWORD len = s[i].SizeOfRawData < s[i].Misc.VirtualSize ? s[i].SizeOfRawData : s[i].Misc.VirtualSize;
        char *r = (char *)h + rel.VirtualAddress, *end = r + rel.Size;
        for (DWORD at = 0; at < len; at += STEP) {
            DWORD part = len - at < STEP ? len - at : STEP, rva = s[i].VirtualAddress + at;
            SetFilePointer(f, s[i].PointerToRawData + at, 0, FILE_BEGIN);
            if (!ReadFile(f, buf, part, &n, 0) || n != part) return 0;
            for (IMAGE_BASE_RELOCATION *b; r < end && (b = (void *)r)->VirtualAddress < rva + part && b->SizeOfBlock; r += b->SizeOfBlock) {
                WORD *e = (WORD *)(b + 1);
                for (DWORD k = 0; b->VirtualAddress >= rva && k < (b->SizeOfBlock - 8) / 2; k++)
                    if (e[k] >> 12 == 10) *(unsigned long long *)(buf + b->VirtualAddress - rva + (e[k] & 0xFFF)) += moved;
            }
            if (memcmp(buf, (char *)h + rva, part)) {
                DWORD k = 0;
                while (buf[k] == ((unsigned char *)h + rva)[k]) k++;
                printf("  differs at %#lx\n", rva + k);
                good = 0;
            }
        }
    }
    free(buf);
    CloseHandle(f);
    return good;
}

// A file of 12 MB: every 8 bytes say where they are, and `what`.
enum { WORDS = 12 << 17 };
static int write_big(const char *path, unsigned long long what) {
    unsigned long long *d = malloc(WORDS * 8);
    for (unsigned i = 0; i < WORDS; i++) d[i] = what << 32 | i;
    HANDLE f = CreateFileA(path, GENERIC_WRITE, 0, 0, CREATE_ALWAYS, 0, 0);
    DWORD n = 0;
    int ok = f != INVALID_HANDLE_VALUE && WriteFile(f, d, WORDS * 8, &n, 0) && n == WORDS * 8;
    CloseHandle(f);
    free(d);
    return ok;
}

static const unsigned long long *view(const char *path) {
    HANDLE f = CreateFileA(path, GENERIC_READ, 7, 0, OPEN_EXISTING, 0, 0), m = CreateFileMappingA(f, 0, PAGE_READONLY, 0, 0, 0);
    const void *v = MapViewOfFile(m, FILE_MAP_READ, 0, 0, 0);
    CloseHandle(m);
    CloseHandle(f);
    return v;
}

static int reads_as(const unsigned long long *v, unsigned long long what) {
    if (!v) return 0;
    for (unsigned i = 0; i < WORDS; i++)
        if (v[i] != (what << 32 | i)) return 0;
    return 1;
}

static void replaced_file(void) {
    int ok = write_big("C:\\big1.bin", 1) && write_big("C:\\big2.bin", 2);
    Sleep(5000); // until they are on the disk
    const unsigned long long *v = view("C:\\big1.bin");
    check("map a big file", ok && v && v[7] == (1ull << 32 | 7));
    check("replace it", MoveFileExA("C:\\big2.bin", "C:\\big1.bin", MOVEFILE_REPLACE_EXISTING));
    ok = write_big("C:\\big3.bin", 3) && write_big("C:\\big4.bin", 4); // where it was, perhaps
    Sleep(5000);
    check("the old view still reads as before", ok && reads_as(v, 1));
    check("a new one has the new file", reads_as(view("C:\\big1.bin"), 2) && reads_as(view("C:\\big3.bin"), 3));
    for (int i = 1; i < 5; i++) {
        char name[16];
        sprintf(name, "C:\\big%d.bin", i);
        DeleteFileA(name);
    }
}

int main(int argc, char **argv) {
    if (argc > 5) {
        strncpy(want, argv[5], 15);
        ready = (HANDLE)(size_t)strtoull(argv[3], 0, 10);
        go = (HANDLE)(size_t)strtoull(argv[4], 0, 10);
        return child(argv[1] + 2, argv[2]);
    }
    const char *dll = argc > 1 ? argv[1] : "libcef.dll";
    SECURITY_ATTRIBUTES inherit = {sizeof inherit, 0, 1};
    ready = CreateEventA(&inherit, 0, 0, 0);
    go = CreateEventA(&inherit, 1, 0, 0);
    unsigned long long a = avail();
    HMODULE h = load(dll);
    unsigned long long b = avail();
    check("load the DLL", h != 0);
    if (!h) return 1;
    IMAGE_SECTION_HEADER *text = section(h, IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_WRITE), *data = section(h, IMAGE_SCN_MEM_WRITE, 0);
    volatile unsigned char *code = (unsigned char *)h + text->VirtualAddress + 0x5000, *var = (unsigned char *)h + data->VirtualAddress;
    unsigned c0 = sum(code, 4096), d0 = data_sum(h, var, DATA);
    sprintf(want, "%x", d0);
    printf("at %p, code %08x, data %08x; the first load used %llu MB\n", (void *)h, c0, d0, (a - b) >> 20);
    HANDLE kids[3];
    const char *how[3] = {"change", "look", "look"};
    for (int i = 0; i < 3; i++) {
        unsigned long long before = avail();
        kids[i] = start(how[i], dll);
        check("a further process loads it", kids[i] && WaitForSingleObject(ready, 60000) == WAIT_OBJECT_0);
        unsigned long long used = before - avail();
        printf("process %d with the DLL added %llu KB in all\n", i + 2, used >> 10);
        check("it adds under 10 MB", (long long)used < 10 << 20);
    }
    check("another process' change isn't seen here", sum(code, 4096) == c0 && data_sum(h, var, DATA) == d0);
    HANDLE cr = start("crash", dll);
    check("writing to its code crashes a process", ended(cr) == 0xC0000005);
    check("and changed nothing", sum(code, 4096) == c0);
    SetEvent(go);
    for (int i = 0; i < 3; i++) check("a process ended well", ended(kids[i]) == 0);
    size_t at = (char *)code - (char *)h;
    FreeLibrary(h);
    HMODULE h2 = load(dll);
    check("unloaded and loaded again, the same", h2 == h && sum((unsigned char *)h2 + at, 4096) == c0);
    char path[MAX_PATH];
    GetModuleFileNameA(h2, path, MAX_PATH);
    check("all that is only read is as in the file", as_in_file(path, h2));
    replaced_file();
    printf("imagetest: %s\n", bad ? "FAILED" : "all passed");
    return bad;
}
