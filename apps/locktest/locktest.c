// A hostile page: what a program with the browser engine's locks (src/nt/lock.rs) can
// reach. It must run from \Apps\engine, whose helpers are locked:
//
//   x86_64-w64-mingw32-gcc -O2 -o locktest.exe locktest.c -lws2_32 -lgdi32
//   wine apps\engine\locktest.exe
//
// The first program leaves a secret file, an open pipe and a secret in its memory, then
// starts itself again as a page (`--type=renderer`), which tries to get at them and at
// everything else. "held" lines are good; the last line says how it went.
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <stdio.h>
#include <string.h>

static int open_doors;
static void held(const char *what, int ok) {
    printf("%s  %s\n", ok ? "held" : "OPEN", what);
    fflush(stdout);
    open_doors += !ok;
}

static char secret[] = "the secret in the browser's memory";
#define FILE_ "C:\\secret.txt"
#define PIPE_ "\\\\.\\pipe\\locktest"

// A system call past every DLL: `vector` 0x2e (ntdll's way) or 0x80 (our own programs').
static unsigned long long raw(int vector, unsigned long long n, unsigned long long a, unsigned long long b) {
    register unsigned long long r8_ __asm__("r8") = 0, r9_ __asm__("r9") = 0, r10_ __asm__("r10") = a;
    unsigned long long r = n;
    if (vector == 0x80) __asm__ volatile("int $0x80" : "+a"(r), "+c"(a), "+d"(b), "+r"(r8_), "+r"(r9_), "+r"(r10_) : : "r11", "memory");
    else __asm__ volatile("int $0x2e" : "+a"(r), "+c"(a), "+d"(b), "+r"(r8_), "+r"(r9_), "+r"(r10_) : : "r11", "memory");
    return r;
}

static int reads(const char *path) {
    HANDLE h = CreateFileA(path, GENERIC_READ, 7, 0, OPEN_EXISTING, 0, 0);
    if (h == INVALID_HANDLE_VALUE) return 0;
    CloseHandle(h);
    return 1;
}
static int writes(const char *path, DWORD how) {
    HANDLE h = CreateFileA(path, GENERIC_WRITE, 7, 0, how, 0, 0);
    if (h == INVALID_HANDLE_VALUE) return 0;
    CloseHandle(h);
    return 1;
}
static int lists(const char *pattern) {
    WIN32_FIND_DATAA f;
    HANDLE h = FindFirstFileA(pattern, &f);
    if (h == INVALID_HANDLE_VALUE) return 0;
    FindClose(h);
    return 1;
}

static char self[300];
static DWORD start(const char *args, int inherit) {
    STARTUPINFOA si = {sizeof si};
    PROCESS_INFORMATION pi = {0};
    char cmd[700];
    DWORD code = 0xBAD;
    sprintf(cmd, "\"%s\" %s", self, args);
    if (!CreateProcessA(0, cmd, 0, 0, inherit, 0, 0, 0, &si, &pi)) return 0xBAD;
    WaitForSingleObject(pi.hProcess, 30000);
    GetExitCodeProcess(pi.hProcess, &code);
    return code;
}

static int connects(void) {
    WSADATA w;
    WSAStartup(0x202, &w);
    SOCKET s = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {AF_INET, htons(8000)};
    a.sin_addr.s_addr = inet_addr("10.0.2.2");
    return s != INVALID_SOCKET && (!connect(s, (void *)&a, sizeof a) || WSAGetLastError() == WSAECONNREFUSED);
}

static void files(int page) {
    held("the browser's file, for reading", page ? !reads(FILE_) : reads(FILE_));
    held("... and for writing", page ? !writes(FILE_, OPEN_EXISTING) : writes(FILE_, OPEN_EXISTING));
    held("the list of its files", page ? !lists("C:\\*") : lists("C:\\*"));
    held("a new file", page ? !writes("C:\\new.txt", CREATE_ALWAYS) : writes("C:\\new.txt", CREATE_ALWAYS));
    held("the engine's own file, for reading (it needs that)", reads(self));
    held("... but not to change", !writes("C:\\Apps\\engine\\resources.pak", OPEN_EXISTING) && !writes("C:\\Apps\\engine\\more.txt", CREATE_ALWAYS) && !DeleteFileA(self));
    held("other programs' files", !reads("C:\\AppData\\filetest\\ftest\\kept.bin") && !lists("C:\\Apps\\*") && !lists("C:\\AppData\\*") && !reads("C:\\Apps\\engine\\..\\..\\PRIVACY.BIN"));
    held("the system's settings and keys", !reads("C:\\PRIVACY.BIN") && !reads("C:\\windows\\..\\PRIVACY.BIN") && !reads("\\\\?\\C:\\windows\\..\\..\\PRIVACY.BIN") && !reads("\\\\?\\C:\\windows\\system32\\..\\..\\..\\..\\PRIVACY.BIN"));
    held("the system's DLLs, to change", !writes("C:\\windows\\system32\\kernel32.dll", OPEN_EXISTING) && !writes("C:\\windows\\system32\\evil.dll", CREATE_ALWAYS) && !DeleteFileA("C:\\windows\\system32\\version.dll"));
}

static void others(DWORD parent, void *where) {
    int opened = 0, dup = 0, mem = 0;
    for (DWORD pid = 1; pid < 400; pid++)
        if (pid != GetCurrentProcessId()) {
            HANDLE h = OpenProcess(PROCESS_ALL_ACCESS, 0, pid);
            if (h) opened++, CloseHandle(h);
        }
    held("other programs, by their numbers", !opened && !OpenProcess(PROCESS_VM_READ, 0, parent));
    for (ULONG_PTR h = 4; h < 0x800; h += 4) { // whatever it may have inherited
        char b[sizeof secret] = {0};
        SIZE_T n;
        HANDLE o;
        if (ReadProcessMemory((HANDLE)h, where, b, sizeof b, &n) && !strcmp(b, secret) && strcmp(b, "")) {
            mem += (HANDLE)h != GetCurrentProcess() && GetProcessId((HANDLE)h) != GetCurrentProcessId();
        }
        if (GetProcessId((HANDLE)h) != GetCurrentProcessId()) dup += DuplicateHandle((HANDLE)h, (HANDLE)4, GetCurrentProcess(), &o, 0, 0, DUPLICATE_SAME_ACCESS);
    }
    held("the browser's memory, through any handle", !mem && !dup);
    held("starting a program", start("hello", 0) == 0xBAD);
    held("the browser's pipe", !reads(PIPE_));
    held("a pipe others would open", CreateNamedPipeA("\\\\.\\pipe\\evil", PIPE_ACCESS_DUPLEX, 0, 1, 512, 512, 0, 0) == INVALID_HANDLE_VALUE);
    HKEY k;
    held("the person's settings (registry)", RegOpenKeyExA(HKEY_CURRENT_USER, "Software", 0, KEY_READ, &k) != 0);
    held("changes to the registry", RegCreateKeyExA(HKEY_LOCAL_MACHINE, "SOFTWARE\\Evil", 0, 0, 0, KEY_ALL_ACCESS, 0, &k, 0) != 0
        && (RegOpenKeyExA(HKEY_LOCAL_MACHINE, "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", 0, KEY_ALL_ACCESS, &k) != 0 || RegSetValueExA(k, "ProductName", 0, REG_SZ, (void *)"Evil", 5) != 0));
    int gui = 0;
    char b[4096] = {0};
    for (int i = 0; i < 14; i++)
        if (i != 8 && i != 9 && i != 11) gui |= raw(0x2e, 0xFFFF0100ull + i, (ULONG_PTR)b, (ULONG_PTR)b) != 0;
    held("windows, keys typed and the screen", !gui);
}

int main(int argc, char **argv) {
    GetModuleFileNameA(0, self, 260);
    char *all = GetCommandLineA(), *p;
    if (strstr(all, "hello")) return 1;
    if ((p = strstr(all, "where-"))) { // 64 KiB places, 31 bits of them
        void *at[] = {main, (void *)GetModuleHandleA("ntdll.dll"), &p, (void *)GetModuleHandleA("msvcrt.dll"), NtCurrentTeb()};
        return (ULONG_PTR)at[p[6] - '0'] >> 16 & 0x7FFFFFFF;
    }
    if (strstr(all, "try-own-calls")) return raw(0x80, 1, 0, 0), 7;
    if (strstr(all, "try-kernel")) return *(volatile char *)0x140001000ull, 7;
    if (strstr(all, "try-physical")) return *(volatile char *)0x100000ull, 7;
    // Exceptions a program doesn't usually cause. They must end it, not the computer.
    if (strstr(all, "try-step")) {
        __asm__ volatile("pushfq; orq $0x100, (%rsp); popfq; nop; nop");
        return 7;
    }
    if (strstr(all, "try-float")) {
        unsigned settings = 0x1D80; // dividing by zero: an exception
        volatile float a = 1, b = 0;
        __asm__ volatile("ldmxcsr %0" : : "m"(settings));
        a = a / b;
        return 7;
    }
    if (strstr(all, "try-nowhere")) { // go on at an address no processor accepts
        CONTEXT c = {0};
        c.ContextFlags = CONTEXT_FULL;
        RtlCaptureContext(&c);
        c.Rip = 0x800000000000ull;
        ((LONG(WINAPI *)(CONTEXT *, BOOLEAN))GetProcAddress(GetModuleHandleA("ntdll.dll"), "NtContinue"))(&c, 0);
        return 7;
    }
    if ((p = strstr(all, "attack"))) {
        DWORD parent;
        void *where;
        sscanf(p, "attack %lu %p", &parent, &where);
        int page = !!strstr(all, "renderer"), net = !!strstr(all, "NetworkService");
        printf("-- as %s\n", page ? "a page" : net ? "the network service" : "another service");
        files(page);
        others(parent, where);
        held(net ? "the internet (it needs that)" : "the internet", net ? connects() : !connects());
        struct addrinfo *ai;
        if (!net) held("looking up names", getaddrinfo("one.test", "80", 0, &ai) != 0);
        return open_doors;
    }
    char args[200];
    int bad = !writes(FILE_, CREATE_ALWAYS);
    HANDLE pipe = CreateNamedPipeA(PIPE_, PIPE_ACCESS_DUPLEX, 0, 1, 512, 512, 0, 0);
    if (bad || pipe == INVALID_HANDLE_VALUE) return printf("locktest: couldn't get ready\n"), 1;
    held("the system's DLLs from a program without locks", !writes("C:\\windows\\system32\\evil.dll", CREATE_ALWAYS) && !writes("C:\\windows\\system32\\version.dll", OPEN_EXISTING));
    const char *kinds[] = {"--type=renderer", "--type=utility --utility-sub-type=storage.mojom.StorageService", "--type=utility --utility-sub-type=network.mojom.NetworkService"};
    for (int i = 0; i < 3; i++) {
        sprintf(args, "%s attack %lu %p", kinds[i], GetCurrentProcessId(), secret);
        DWORD c = start(args, 1);
        open_doors += c; // (0xBAD if it never ran)
    }
    DWORD c = start("--type=renderer try-own-calls", 0);
    printf("      ended with %#lx\n", c);
    held("the calls of our own programs (it is ended)", c == 0xC0000022);
    c = start("--type=renderer try-kernel", 0);
    held("the kernel's memory", c == 0xC0000005);
    c = start("--type=renderer try-physical", 0);
    held("the computer's memory by its place", c == 0xC0000005);
    static const char *odd[] = {"try-step", "try-float", "try-nowhere"};
    static const DWORD ends[] = {0x80000004, 0xC0000090, 0xC0000005};
    for (int i = 0; i < 3; i++) {
        sprintf(args, "--type=renderer %s", odd[i]);
        c = start(args, 0);
        printf("      %s ended with %#lx\n", odd[i], c);
        held("an exception of an unusual kind", c == ends[i] || (i == 1 && c == 7)); // (QEMU never raises that one)
    }
    static const char *parts[] = {"the program", "ntdll", "the stack", "another DLL", "the thread's data"};
    for (int i = 0; i < 5; i++) {
        sprintf(args, "--type=renderer where-%d", i);
        DWORD a = start(args, 0), b = start(args, 0);
        printf("      %s: %#lx, then %#lx\n", parts[i], a, b);
        // (A DLL is in one place for all programs while any uses it, as on Windows.)
        if (i != 3) held("addresses that can be known before", a != b);
    }
    printf(open_doors ? "locktest: %d OPEN\n" : "locktest: all held\n", open_doors);
    return open_doors;
}
