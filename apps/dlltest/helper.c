// helper.dll for dlltest: an export, a forwarder target, and DllMain.
#include <windows.h>
static int ready;
BOOL WINAPI DllMain(HINSTANCE h, DWORD why, LPVOID r) { if (why == DLL_PROCESS_ATTACH) ready = 40; return TRUE; }
__declspec(dllexport) int helper_add(int a, int b) { return a + b + ready - 40; }
__declspec(dllexport) int helper_ready(void) { return ready; }
