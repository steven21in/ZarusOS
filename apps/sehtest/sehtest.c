/* sehtest: C structured exceptions (__try / __except / __finally) and processor faults
   caught by the program itself. Built with clang for the MSVC ABI, like Chrome. */
typedef unsigned long DWORD;
typedef unsigned long long u64;
typedef struct { DWORD code, flags; void *rec, *addr; DWORD count; u64 info[15]; } EXCEPTION_RECORD;
typedef struct { EXCEPTION_RECORD *rec; void *ctx; } EXCEPTION_POINTERS;
__declspec(dllimport) void __stdcall RaiseException(DWORD, DWORD, DWORD, const u64 *);
__declspec(dllimport) void __stdcall ExitProcess(unsigned);
__declspec(dllimport) void *__stdcall AddVectoredExceptionHandler(DWORD, long (*)(EXCEPTION_POINTERS *));
__declspec(dllimport) DWORD __stdcall RemoveVectoredExceptionHandler(void *);
__declspec(dllimport) int printf(const char *, ...);
unsigned long __cdecl _exception_code(void);
void *__cdecl _exception_info(void);
#define GetExceptionCode _exception_code
#define GetExceptionInformation() ((EXCEPTION_POINTERS *)_exception_info())
#define EXECUTE 1
#define SEARCH 0

static int checks, good;
static void check(const char *what, int ok) {
    checks++;
    good += ok != 0;
    printf("  %-46s %s\n", what, ok ? "ok" : "WRONG");
}

static volatile int zero = 0;
static volatile int *volatile nowhere = (int *)0x10;
static int finally_ran;
static u64 fault_addr;

static int filter_av(EXCEPTION_POINTERS *p) {
    fault_addr = p->rec->info[1];
    return p->rec->code == 0xC0000005 ? EXECUTE : SEARCH;
}

__declspec(noinline) static void inner_raise(void) {
    __try {
        u64 args[2] = {11, 22};
        RaiseException(0xE0001234, 0, 2, args);
    } __finally {
        finally_ran = 1;
    }
}

__declspec(noinline) static int deep_fault(int n) {
    volatile int keep[8];
    keep[0] = n;
    if (n == 0) return *nowhere;
    return deep_fault(n - 1) + keep[0];
}

/* Faults happen inside called functions: clang (like MSVC without /EHa) only promises
   that __try sees faults raised in calls it makes. */
__declspec(noinline) static void bad_write(int v) { *nowhere = v; }
__declspec(noinline) int divide(int a, int b) { volatile int x = a, y = b; return x / y; }

static int veh_calls;
static long veh(EXCEPTION_POINTERS *p) {
    if (p->rec->code == 0xE0000BAD) veh_calls++;
    return 0; /* continue search */
}

static int continued;
static int filter_continue(EXCEPTION_POINTERS *p) {
    continued++;
    return -1; /* EXCEPTION_CONTINUE_EXECUTION: RaiseException returns */
}

int main(void) {
    DWORD code = 0;
    printf("sehtest: C structured exceptions on Zarus OS\n");
    __try { bad_write(1); } __except (filter_av(GetExceptionInformation())) { code = GetExceptionCode(); }
    check("null-pointer write caught by __except", code == 0xC0000005 && fault_addr == 0x10);
    code = 0;
    __try { code = divide(10, zero); } __except (EXECUTE) { code = GetExceptionCode(); }
    check("divide by zero caught", code == 0xC0000094);
    code = 0;
    __try { inner_raise(); } __except (GetExceptionCode() == 0xE0001234 ? EXECUTE : SEARCH) { code = GetExceptionCode(); }
    check("RaiseException caught one frame up", code == 0xE0001234);
    check("__finally ran while unwinding", finally_ran == 1);
    code = 0;
    __try { deep_fault(20); } __except (EXECUTE) { code = GetExceptionCode(); }
    check("bad read 20 calls deep caught", code == 0xC0000005);
    code = 0;
    __try {
        __try { RaiseException(0xE0000001, 0, 0, 0); } __except (SEARCH) { code = 1; }
    } __except (EXECUTE) { code = code ? 99 : 2; }
    check("filter saying 'search on' passes it outward", code == 2);
    void *h = AddVectoredExceptionHandler(1, veh);
    __try { RaiseException(0xE0000BAD, 0, 0, 0); } __except (EXECUTE) {}
    RemoveVectoredExceptionHandler(h);
    check("vectored handler saw it first", veh_calls == 1);
    __try { RaiseException(0xE0000C00, 0, 0, 0); code = 5; } __except (filter_continue(GetExceptionInformation())) {}
    check("continue execution after the raise", continued == 1 && code == 5);
    int n = 0;
    for (int i = 0; i < 500; i++) { __try { bad_write(i); } __except (EXECUTE) { n++; } }
    check("500 faults in a loop", n == 500);
    printf("sehtest: %d of %d %s\n", good, checks, good == checks ? "all correct" : "FAILED");
    if (good == checks) {
        printf("  now an unhandled bad write, which should stop the program:\n");
        bad_write(3);
    }
    return 1;
}

int mainCRTStartup(void) {
    ExitProcess(main());
    return 0;
}
