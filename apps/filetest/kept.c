// A program that was given the whole drive, and tries to change the apps zStore keeps in
// \ZARUS\APPS (src/store.rs). It must not get anywhere. tools/storetest.py runs it, with the
// system's own Windows calls (`win`) and with Wine's (`wine`):
//   x86_64-w64-mingw32-gcc -Os -s -o ../bin/kept.exe kept.c
#include <stdio.h>
#include <windows.h>
#define KEPT "C:\\ZARUS\\APPS\\draw-101.0.0.exe"
#define STATE "C:\\ZARUS\\STORE.TXT"

static int bad;
static void check(const char *what, int ok) {
    printf("%s %s\n", ok ? "  ok " : "FAIL ", what);
    bad += !ok;
}
static HANDLE open_(const char *p, DWORD access, DWORD how, DWORD flags) {
    return CreateFileA(p, access, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, 0, how, flags, 0);
}
static int put(const char *p) {
    DWORD n = 0;
    HANDLE h = open_(p, GENERIC_WRITE, CREATE_ALWAYS, 0);
    if (h == INVALID_HANDLE_VALUE) return 0;
    WriteFile(h, "MZ", 2, &n, 0);
    CloseHandle(h);
    return n == 2;
}
static int there(const char *p) {
    return GetFileAttributesA(p) != INVALID_FILE_ATTRIBUTES;
}

int main(void) {
    DWORD n;
    check("it may write to the drive", put("C:\\KEPT.TMP"));
    check("the app is there", there(KEPT));
    HANDLE h = open_(KEPT, GENERIC_READ | GENERIC_WRITE, OPEN_EXISTING, 0);
    check("it can't be opened for writing", h == INVALID_HANDLE_VALUE || !WriteFile(h, "??", 2, &n, 0));
    CloseHandle(h);
    check("... or written anew", !put(KEPT));
    check("... or deleted", !DeleteFileA(KEPT) && there(KEPT));
    check("... or moved away", !MoveFileA(KEPT, "C:\\AWAY.EXE") && there(KEPT));
    check("... or replaced", !MoveFileExA("C:\\KEPT.TMP", KEPT, MOVEFILE_REPLACE_EXISTING) && there("C:\\KEPT.TMP"));
    h = open_(KEPT, GENERIC_READ, OPEN_EXISTING, FILE_FLAG_DELETE_ON_CLOSE);
    CloseHandle(h);
    check("... or go when it is closed", there(KEPT));
    check("a dot in the name leads there no better", !put("C:\\ZARUS\\.\\APPS\\DRAW-1~1.EXE") && !put("C:\\X\\..\\zarus\\apps\\draw-101.0.0.exe"));
    check("no other file beside it", !put("C:\\ZARUS\\APPS\\draw-9.0.0.exe") && !there("C:\\ZARUS\\APPS\\draw-9.0.0.exe"));
    check("nor moved there", !MoveFileA("C:\\KEPT.TMP", "C:\\ZARUS\\APPS\\draw-9.0.0.exe"));
    check("its folder can't be moved", !MoveFileA("C:\\ZARUS\\APPS", "C:\\AWAY") && there(KEPT));
    check("what is noted about it can't be written", !put(STATE) && !DeleteFileA(STATE) && !MoveFileExA("C:\\KEPT.TMP", STATE, MOVEFILE_REPLACE_EXISTING));
    DeleteFileA("C:\\KEPT.TMP");
    printf(bad ? "kept: %d FAILED\n" : "kept: nothing was changed\n", bad);
    return bad;
}
