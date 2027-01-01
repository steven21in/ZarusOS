// late.dll: loaded with LoadLibrary; its DllMain must run before LoadLibrary returns.
#include <windows.h>
#include <stdio.h>
static int value;
BOOL WINAPI DllMain(HINSTANCE h, DWORD why, LPVOID r) { if (why == DLL_PROCESS_ATTACH) value = 1234; return TRUE; }
__declspec(dllexport) int late_value(void) { return value; }
