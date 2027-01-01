// dlltest.exe: a program with its own DLLs (helper.dll imported, late.dll loaded at run time).
#include <windows.h>
#include <stdio.h>
__declspec(dllimport) int helper_add(int a, int b);
__declspec(dllimport) int helper_ready(void);
int main(void) {
    int ok = 1;
    printf("helper_add(2,3) = %d, DllMain ran: %s\n", helper_add(2, 3), helper_ready() == 40 ? "yes" : "no");
    ok &= helper_add(2, 3) == 5 && helper_ready() == 40;
    HMODULE late = LoadLibraryA("late.dll");
    int (*lv)(void) = late ? (int (*)(void))GetProcAddress(late, "late_value") : 0;
    printf("LoadLibrary(late.dll) = %p, late_value = %d\n", (void *)late, lv ? lv() : -1);
    ok &= lv && lv() == 1234;
    HMODULE k = GetModuleHandleA("kernel32.dll");
    FARPROC t = GetProcAddress(k, "GetTickCount");
    FARPROC missing = GetProcAddress(k, "NoSuchFunctionAnywhere");
    printf("kernel32 %p, GetTickCount %s, missing function gives %s\n", (void *)k, t ? "found" : "MISSING", missing ? "WRONG" : "null");
    ok &= t && !missing;
    char path[260];
    GetModuleFileNameA(late, path, sizeof path);
    printf("late.dll is %s\n", path);
    printf("dlltest: %s\n", ok ? "all correct" : "FAILED");
    return ok ? 0 : 1;
}
