// Test of files in memory (src/nt/live.rs): one copy for every handle and mapped view.
// Run `wine filetest.exe`; each line says what was checked, the last one how it went.
//
//   x86_64-w64-mingw32-gcc -O2 -o filetest.exe filetest.c
//
// Works in its own folder (C:\ftest) and leaves kept.bin there (70,000 bytes, 'k', with
// "mapped" at byte 5,000), to look for on the disk afterwards.
#include <windows.h>
#include <winternl.h>
#include <stdio.h>
#include <string.h>

static int bad;
static void check(const char *what, int ok) {
    printf("%s  %s", ok ? "ok  " : "FAIL", what);
    if (!ok) printf(" (error %lu)", GetLastError()), bad++;
    printf("\n");
    fflush(stdout);
}

#define D "C:\\ftest\\"
#define SHARE (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)

static HANDLE open_(const char *n, DWORD access, DWORD how) { return CreateFileA(n, access, SHARE, 0, how, 0, 0); }

static int put(const char *n, const char *s) {
    HANDLE h = open_(n, GENERIC_WRITE, CREATE_ALWAYS);
    DWORD w = 0;
    int ok = h != INVALID_HANDLE_VALUE && WriteFile(h, s, strlen(s), &w, 0) && w == strlen(s);
    return CloseHandle(h) && ok;
}

static int has(const char *n, const char *s) {
    char b[64] = {0};
    DWORD r = 0;
    HANDLE h = open_(n, GENERIC_READ, OPEN_EXISTING);
    if (h == INVALID_HANDLE_VALUE) return 0;
    ReadFile(h, b, sizeof b - 1, &r, 0);
    CloseHandle(h);
    return r == strlen(s) && !strcmp(b, s);
}

static long long listed(const char *pattern) {
    WIN32_FIND_DATAA f;
    HANDLE h = FindFirstFileA(pattern, &f);
    if (h == INVALID_HANDLE_VALUE) return -1;
    FindClose(h);
    return f.nFileSizeLow;
}

// Open `name` with a raw system call: kernel32 tidies ".." away first, a hostile program wouldn't.
static HANDLE raw_open(const wchar_t *name, ACCESS_MASK access, ULONG options) {
    UNICODE_STRING u = {wcslen(name) * 2, wcslen(name) * 2, (wchar_t *)name};
    OBJECT_ATTRIBUTES a;
    InitializeObjectAttributes(&a, &u, OBJ_CASE_INSENSITIVE, 0, 0);
    IO_STATUS_BLOCK io;
    HANDLE h = 0;
    NTSTATUS (NTAPI *open)(PHANDLE, ACCESS_MASK, POBJECT_ATTRIBUTES, PIO_STATUS_BLOCK, PLARGE_INTEGER, ULONG, ULONG, ULONG, ULONG, PVOID, ULONG) = (void *)GetProcAddress(GetModuleHandleA("ntdll.dll"), "NtCreateFile");
    return open(&h, access | SYNCHRONIZE, &a, &io, 0, 0, SHARE, FILE_OPEN, options | FILE_SYNCHRONOUS_IO_NONALERT, 0, 0) >= 0 ? h : 0;
}

// Rename what `h` is to `to` through the handle itself, whatever it was opened for.
static int rename_handle(HANDLE h, const wchar_t *to) {
    static union { FILE_RENAME_INFO i; char room[600]; } r;
    memset(&r, 0, sizeof r);
    r.i.FileNameLength = wcslen(to) * 2;
    wcscpy(r.i.FileName, to);
    return SetFileInformationByHandle(h, FileRenameInfo, &r.i, sizeof r);
}

// Nothing may put, move or delete files in C:\windows (\ZARUS\WINE, every program's DLLs).
static void system_files(void) {
#define S L"\\??\\C:\\windows\\"
    HANDLE h = raw_open(S L"system32\\version.dll", GENERIC_READ, 0);
    check("a system DLL can be read", h != 0);
    CloseHandle(h);
    check("no new file among the system's", !put("C:\\windows\\system32\\planted.dll", "x"));
    check("... nor one moved there", put(D "p.dll", "x") && !MoveFileA(D "p.dll", "C:\\windows\\system32\\planted.dll") && listed("C:\\windows\\system32\\planted.dll") == -1);
    check("... nor over one of them", !MoveFileExA(D "p.dll", "C:\\windows\\system32\\version.dll", MOVEFILE_REPLACE_EXISTING) && listed("C:\\windows\\system32\\version.dll") > 1);
    h = raw_open(S L"system32\\version.dll", GENERIC_READ, FILE_DELETE_ON_CLOSE);
    CloseHandle(h);
    check("a system DLL opened to go when closed stays", listed("C:\\windows\\system32\\version.dll") > 1);
    h = raw_open(S L"nls", GENERIC_READ, FILE_DIRECTORY_FILE);
    check("a system folder can't be moved away", h && !rename_handle(h, L"C:\\ftest\\nls") && listed(D "nls") == -1);
    CloseHandle(h);
    h = raw_open(S L"..\\..\\EFI\\BOOT\\BOOTX64.EFI", GENERIC_READ, 0);
    check("\"..\" doesn't lead out of the system folder", !h);
    DeleteFileA(D "p.dll");
}

int main(int argc, char **argv) {
    DWORD n, old;
    if (argc > 1) { // the second program: change the file through a view of its own
        HANDLE h = open_(D "map.bin", GENERIC_READ | GENERIC_WRITE, OPEN_EXISTING);
        HANDLE m = CreateFileMappingA(h, 0, PAGE_READWRITE, 0, 0, 0);
        char *v = m ? MapViewOfFile(m, FILE_MAP_WRITE, 0, 0, 0) : 0;
        if (!v || strcmp(v, "from the first")) return 1;
        strcpy(v, "from the second");
        return 0;
    }
    CreateDirectoryA("C:\\ftest", 0);
    check("write, close, read", put(D "a.txt", "first") && has(D "a.txt", "first"));
    check("a new file is listed with its size", listed(D "a*.txt") == 5);
    check("a folder with a new file in it can't be removed", !RemoveDirectoryA("C:\\ftest"));
    check("rename over another", put(D "b.txt", "second one") && MoveFileExA(D "b.txt", D "a.txt", MOVEFILE_REPLACE_EXISTING) && has(D "a.txt", "second one") && !has(D "b.txt", "second one"));
    check("rename keeps out of the way of another", put(D "b.txt", "b") && !MoveFileA(D "b.txt", D "a.txt") && has(D "b.txt", "b"));
    Sleep(1500); // both are on the disk now
    check("rename a new file over a saved one, then delete it", put(D "c.txt", "c") && MoveFileExA(D "c.txt", D "a.txt", MOVEFILE_REPLACE_EXISTING) && DeleteFileA(D "a.txt") && listed(D "a.txt") == -1);
    check("delete", DeleteFileA(D "b.txt") && !has(D "b.txt", "b") && listed(D "b.txt") == -1);

    CreateDirectoryA(D "sub", 0);
    for (int i = 0; i < 30; i++) {
        char p[64];
        sprintf(p, D "sub\\file number %d.txt", i);
        put(p, "x");
    }
    WIN32_FIND_DATAA fd;
    int found = 0;
    HANDLE ff = FindFirstFileA(D "sub\\*", &fd);
    do {
        char p[400];
        sprintf(p, D "sub\\%s", fd.cFileName);
        if (!(fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY)) found += DeleteFileA(p);
    } while (FindNextFileA(ff, &fd));
    FindClose(ff);
    check("a folder emptied while it is listed, then removed", found == 30 && RemoveDirectoryA(D "sub"));

    HANDLE w = open_(D "two.txt", GENERIC_READ | GENERIC_WRITE, CREATE_ALWAYS), r = open_(D "two.txt", GENERIC_READ, OPEN_EXISTING);
    char b[64] = {0};
    WriteFile(w, "hello", 5, &n, 0);
    ReadFile(r, b, 63, &n, 0);
    check("a second handle sees what the first wrote", n == 5 && !strcmp(b, "hello"));
    check("a handle opened for reading can't write", !WriteFile(r, "x", 1, &n, 0));
    check("... or make a mapping to write through", !CreateFileMappingA(r, 0, PAGE_READWRITE, 0, 0, 0));
    HANDLE m = CreateFileMappingA(r, 0, PAGE_READONLY, 0, 0, 0);
    char *v = m ? MapViewOfFile(m, FILE_MAP_READ, 0, 0, 0) : 0;
    check("a view for reading", v && !memcmp(v, "hello", 5));
    check("... can't be written", v && !MapViewOfFile(m, FILE_MAP_WRITE, 0, 0, 0) && !VirtualProtect(v, 4096, PAGE_READWRITE, &old));
    HANDLE mc = CreateFileMappingA(r, 0, PAGE_WRITECOPY, 0, 0, 0);
    char *c = mc ? MapViewOfFile(mc, FILE_MAP_COPY, 0, 0, 0) : 0;
    if (c) c[0] = 'J';
    check("a copy-on-write view keeps its changes to itself", c && c[0] == 'J' && v[0] == 'h');
    SetFilePointer(w, 0, 0, FILE_BEGIN);
    WriteFile(w, "HE", 2, &n, 0);
    check("a view sees what a handle writes", v && !memcmp(v, "HEllo", 5));
    SetFilePointer(w, 2, 0, FILE_BEGIN);
    SetEndOfFile(w);
    SetFilePointer(w, 5, 0, FILE_BEGIN);
    SetEndOfFile(w);
    CloseHandle(w), CloseHandle(r);
    HANDLE z = open_(D "two.txt", GENERIC_READ, OPEN_EXISTING);
    memset(b, 1, sizeof b);
    ReadFile(z, b, 63, &n, 0);
    check("cut and made longer: zeros at the end", n == 5 && !memcmp(b, "HE\0\0\0", 5));
    CloseHandle(z);

    HANDLE f = open_(D "map.bin", GENERIC_READ | GENERIC_WRITE, CREATE_ALWAYS);
    check("an empty file can't be mapped", !CreateFileMappingA(f, 0, PAGE_READWRITE, 0, 0, 0));
    HANDLE fm = CreateFileMappingA(f, 0, PAGE_READWRITE, 0, 100000, 0);
    char *fv = fm ? MapViewOfFile(fm, FILE_MAP_WRITE, 0, 0, 0) : 0;
    check("mapping makes the file longer", fv && GetFileSize(f, 0) == 100000);
    CloseHandle(f), CloseHandle(fm);
    if (fv) strcpy(fv, "from the first");
    STARTUPINFOA si = {sizeof si};
    PROCESS_INFORMATION pi = {0};
    char cmd[300];
    GetModuleFileNameA(0, cmd, 260);
    strcat(cmd, " child");
    DWORD code = 99;
    if (CreateProcessA(0, cmd, 0, 0, 0, 0, 0, 0, &si, &pi)) WaitForSingleObject(pi.hProcess, 20000), GetExitCodeProcess(pi.hProcess, &code);
    check("another program's view is the same memory", fv && code == 0 && !strcmp(fv, "from the second"));
    if (fv) UnmapViewOfFile(fv);
    check("... and it is in the file", has(D "map.bin", "from the second") || (z = open_(D "map.bin", GENERIC_READ, OPEN_EXISTING), ReadFile(z, b, 16, &n, 0), CloseHandle(z), !strcmp(b, "from the second")));

    HANDLE k = open_(D "kept.bin", GENERIC_READ | GENERIC_WRITE, CREATE_ALWAYS);
    static char kk[70000];
    memset(kk, 'k', sizeof kk);
    WriteFile(k, kk, sizeof kk, &n, 0);
    HANDLE km = CreateFileMappingA(k, 0, PAGE_READWRITE, 0, 0, 0);
    char *kv = km ? MapViewOfFile(km, FILE_MAP_WRITE, 0, 0, 0) : 0;
    Sleep(1000); // saved once
    if (kv) memcpy(kv + 5000, "mapped", 6), UnmapViewOfFile(kv);
    check("a file for the disk", kv != 0);

    HANDLE o = CreateFileA(D "port.bin", GENERIC_READ | GENERIC_WRITE, SHARE, 0, CREATE_ALWAYS, FILE_FLAG_OVERLAPPED, 0);
    HANDLE port = CreateIoCompletionPort(o, 0, 42, 1);
    OVERLAPPED ov = {0}, *done = 0;
    ULONG_PTR key = 0;
    ov.hEvent = CreateEventA(0, TRUE, FALSE, 0);
    check("a file joins a completion port", port != 0);
    WriteFile(o, "port", 4, 0, &ov);
    check("a finished write is reported there", GetQueuedCompletionStatus(port, &n, &key, &done, 2000) && n == 4 && key == 42 && done == &ov);
    check("... and by its event", WaitForSingleObject(ov.hEvent, 0) == WAIT_OBJECT_0);
    SetFileCompletionNotificationModes(o, FILE_SKIP_COMPLETION_PORT_ON_SUCCESS);
    memset(b, 0, sizeof b);
    ReadFile(o, b, 4, 0, &ov);
    check("no report when none is wanted", !strcmp(b, "port") && !GetQueuedCompletionStatus(port, &n, &key, &done, 100));
    CloseHandle(o);

    system_files();

    DWORD t = GetTickCount();
    int many = 1;
    for (int i = 0; i < 200; i++) {
        char p[64];
        sprintf(p, D "many%d.tmp", i);
        many &= put(p, "some text") && DeleteFileA(p);
    }
    printf("      200 files made and deleted in %lu ms\n", GetTickCount() - t);
    check("many short-lived files", many);

    t = GetTickCount();
    char *big = VirtualAlloc(0, 1ull << 40, MEM_RESERVE, PAGE_NOACCESS);
    check("reserve a terabyte", big != 0);
    check("... which can't all be memory", big && !VirtualAlloc(big, 1ull << 40, MEM_COMMIT, PAGE_READWRITE));
    char *part = big ? VirtualAlloc(big + (3ull << 38), 1 << 20, MEM_COMMIT, PAGE_READWRITE) : 0;
    if (part) part[77] = 7;
    check("... but parts can", part && part[77] == 7 && VirtualFree(big, 0, MEM_RELEASE));
    printf("      in %lu ms\n", GetTickCount() - t);
    printf(bad ? "filetest: %d FAILED\n" : "filetest: all correct\n", bad);
    return bad;
}
