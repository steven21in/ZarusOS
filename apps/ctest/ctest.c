/* ctest.exe: an ordinary C console program (MinGW, msvcrt.dll) to test Surface OS's
   Windows support: arguments, printf, malloc, strings, qsort, files, exit codes. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <winsock2.h>
#include <ws2tcpip.h>
#include <mswsock.h>
#include <windows.h>

static CRITICAL_SECTION cs;
static volatile long counter;
static HANDLE ready;
static SRWLOCK lock = SRWLOCK_INIT;
static CONDITION_VARIABLE cv = CONDITION_VARIABLE_INIT;
static int queue_items, consumed;

static DWORD WINAPI adder(LPVOID arg) {
    for (int i = 0; i < 20000; i++) {
        EnterCriticalSection(&cs);
        counter++;
        LeaveCriticalSection(&cs);
    }
    return (DWORD)(size_t)arg * 10;
}

static DWORD WINAPI signaller(LPVOID arg) {
    (void)arg;
    Sleep(50);
    SetEvent(ready);
    return 0;
}

static DWORD WINAPI consumer(LPVOID arg) {
    (void)arg;
    AcquireSRWLockExclusive(&lock);
    while (consumed < 5) {
        while (queue_items == 0) SleepConditionVariableSRW(&cv, &lock, INFINITE, 0);
        queue_items--;
        consumed++;
    }
    ReleaseSRWLockExclusive(&lock);
    return 0;
}

static DWORD WINAPI spinner(LPVOID arg) {
    (void)arg;
    for (;;) counter++;
}

static __thread int per_thread = 7;

static DWORD WINAPI tls_check(LPVOID arg) {
    per_thread += (int)(size_t)arg;
    return per_thread;
}

static void show(const char *pattern) {
    WIN32_FIND_DATAA d;
    HANDLE h = FindFirstFileA(pattern, &d);
    printf("  listing %s:", pattern);
    if (h == INVALID_HANDLE_VALUE) { printf(" (nothing, error %lu)\n", GetLastError()); return; }
    do printf(" [%s%s %lu]", d.cFileName, (d.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) ? "\\" : "", d.nFileSizeLow);
    while (FindNextFileA(h, &d));
    FindClose(h);
    printf("\n");
}

static int files_test(void) {
    char buf[300];
    printf("files: folders and long names on the stick\n");
    /* Leftovers from an earlier run. */
    DeleteFileA("C:\\Test Folder\\Sub\\Moved and renamed.txt");
    DeleteFileA("C:\\Test Folder\\relative.txt");
    DeleteFileA("C:\\Test Folder\\A long file name.txt");
    RemoveDirectoryA("C:\\Test Folder\\Sub");
    RemoveDirectoryA("C:\\Test Folder");
    printf("  create folder: %s\n", CreateDirectoryA("C:\\Test Folder", NULL) ? "ok" : "failed");
    CreateDirectoryA("C:\\Test Folder\\Sub", NULL);
    FILE *f = fopen("C:\\Test Folder\\A long file name.txt", "w");
    if (!f) { printf("  can't create file\n"); return 1; }
    for (int i = 0; i < 2000; i++) fprintf(f, "line %d of a file with a long name\n", i);
    fclose(f);
    f = fopen("C:\\Test Folder\\A long file name.txt", "r");
    int lines = 0;
    while (f && fgets(buf, sizeof buf, f)) lines++;
    if (f) fclose(f);
    printf("  long file name: wrote 2000 lines, read back %d (%s)\n", lines, lines == 2000 ? "correct" : "WRONG");
    show("C:\\Test Folder\\*");
    SetCurrentDirectoryA("C:\\Test Folder\\Sub");
    GetCurrentDirectoryA(sizeof buf, buf);
    printf("  current folder: %s\n", buf);
    f = fopen("..\\relative.txt", "w");
    if (f) { fputs("relative path works\n", f); fclose(f); }
    GetFullPathNameA("..\\relative.txt", sizeof buf, buf, NULL);
    printf("  full path of ..\\relative.txt: %s\n", buf);
    printf("  rename: %s\n", MoveFileA("C:\\Test Folder\\relative.txt", "C:\\Test Folder\\Sub\\Moved and renamed.txt") ? "ok" : "failed");
    show("C:\\Test Folder\\Sub\\*.txt");
    printf("  OS files hidden and refused: %s\n", fopen("C:\\ACCOUNTS.BIN", "r") == NULL && fopen("C:\\EFI\\x.txt", "w") == NULL ? "yes" : "NO");
    if (__argc > 2) {
        DeleteFileA("C:\\Test Folder\\Sub\\Moved and renamed.txt");
        RemoveDirectoryA("C:\\Test Folder\\Sub");
        DeleteFileA("C:\\Test Folder\\A long file name.txt");
        printf("  clean up: %s\n", RemoveDirectoryA("C:\\Test Folder") ? "removed everything" : "failed");
    }
    return 0;
}

static int threads_test(void) {
    printf("threads: 4 threads x 20000 increments under a critical section\n");
    InitializeCriticalSection(&cs);
    HANDLE h[4];
    for (int i = 0; i < 4; i++) h[i] = CreateThread(NULL, 0, adder, (LPVOID)(size_t)(i + 1), 0, NULL);
    DWORD w = WaitForMultipleObjects(4, h, TRUE, 10000);
    printf("  wait all: %s, counter = %ld (%s)\n", w == 0 ? "ok" : "FAILED", counter, counter == 80000 ? "correct" : "WRONG");
    for (int i = 0; i < 4; i++) {
        DWORD code = 0;
        GetExitCodeThread(h[i], &code);
        printf("  thread %d exit code %lu\n", i + 1, code);
        CloseHandle(h[i]);
    }
    ready = CreateEventA(NULL, TRUE, FALSE, NULL);
    DWORD t0 = GetTickCount();
    HANDLE s = CreateThread(NULL, 0, signaller, NULL, 0, NULL);
    w = WaitForSingleObject(ready, 5000);
    printf("  event from another thread: %s after ~%lu ms\n", w == 0 ? "signaled" : "TIMEOUT", GetTickCount() - t0);
    WaitForSingleObject(s, INFINITE);
    w = WaitForSingleObject(CreateEventA(NULL, FALSE, FALSE, NULL), 100);
    printf("  wait with timeout: %s\n", w == WAIT_TIMEOUT ? "timed out (correct)" : "WRONG");
    HANDLE c = CreateThread(NULL, 0, consumer, NULL, 0, NULL);
    for (int i = 0; i < 5; i++) {
        AcquireSRWLockExclusive(&lock);
        queue_items++;
        ReleaseSRWLockExclusive(&lock);
        WakeConditionVariable(&cv);
        Sleep(5);
    }
    w = WaitForSingleObject(c, 5000);
    printf("  condition variable: consumer took %d of 5 items (%s)\n", consumed, w == 0 && consumed == 5 ? "correct" : "WRONG");
    HANDLE t = CreateThread(NULL, 0, tls_check, (LPVOID)5, 0, NULL);
    WaitForSingleObject(t, INFINITE);
    DWORD tv = 0;
    GetExitCodeThread(t, &tv);
    printf("  thread-local variable: other thread saw %lu, this thread still %d (%s)\n", tv, per_thread, tv == 12 && per_thread == 7 ? "correct" : "WRONG");
    printf("  starting a thread that spins forever, then exiting with code 5...\n");
    CreateThread(NULL, 0, spinner, NULL, 0, NULL);
    Sleep(100);
    ExitProcess(5);
}


/* Registry: create, set, read back (A and W), enumerate, survive a second run. */
static int registry_test(int clean) {
    HKEY k, sub;
    DWORD disp = 0, type = 0, n, size;
    char text[64];
    WCHAR wide[64];
    DWORD runs = 0;
    LONG r = RegCreateKeyExA(HKEY_CURRENT_USER, "Software\\Zarus Test", 0, NULL, 0, KEY_ALL_ACCESS, NULL, &k, &disp);
    printf("create key: %s (%s)\n", r == 0 ? "ok" : "FAILED", disp == 1 ? "new" : "existed");
    if (r) return 1;
    size = sizeof runs;
    RegQueryValueExA(k, "Runs", NULL, NULL, (BYTE *)&runs, &size);
    runs++;
    RegSetValueExA(k, "Runs", 0, REG_DWORD, (BYTE *)&runs, sizeof runs);
    printf("runs so far: %lu\n", runs);
    RegSetValueExA(k, "Greeting", 0, REG_SZ, (const BYTE *)"Hello registry", 15);
    RegSetValueExW(k, L"Wide", 0, REG_SZ, (const BYTE *)L"Wide text", 20);
    size = sizeof text;
    r = RegQueryValueExA(k, "greeting", NULL, &type, (BYTE *)text, &size);
    printf("read back (A): %s [%s] type %lu size %lu\n", r == 0 && strcmp(text, "Hello registry") == 0 ? "ok" : "WRONG", text, type, size);
    size = sizeof wide;
    r = RegQueryValueExW(k, L"Greeting", NULL, NULL, (BYTE *)wide, &size);
    printf("read back (W): %s size %lu\n", r == 0 && wcscmp(wide, L"Hello registry") == 0 ? "ok" : "WRONG", size);
    size = 4;
    r = RegQueryValueExA(k, "Wide", NULL, NULL, (BYTE *)text, &size);
    printf("small buffer: %s (needs %lu)\n", r == ERROR_MORE_DATA ? "more data, correct" : "WRONG", size);
    RegCreateKeyExA(k, "Child B", 0, NULL, 0, KEY_ALL_ACCESS, NULL, &sub, NULL);
    RegCloseKey(sub);
    RegCreateKeyExA(k, "Child A", 0, NULL, 0, KEY_ALL_ACCESS, NULL, &sub, NULL);
    RegCloseKey(sub);
    printf("subkeys:");
    for (DWORD i = 0;; i++) {
        n = sizeof text;
        if (RegEnumKeyExA(k, i, text, &n, NULL, NULL, NULL, NULL)) break;
        printf(" [%s]", text);
    }
    printf("\nvalues:");
    for (DWORD i = 0;; i++) {
        n = sizeof text;
        if (RegEnumValueA(k, i, text, &n, NULL, &type, NULL, NULL)) break;
        printf(" [%s %lu]", text, type);
    }
    DWORD subs = 0, vals = 0;
    RegQueryInfoKeyA(k, NULL, NULL, NULL, &subs, NULL, NULL, &vals, NULL, NULL, NULL, NULL);
    printf("\ninfo: %lu subkeys, %lu values\n", subs, vals);
    r = RegDeleteKeyA(HKEY_CURRENT_USER, "Software\\Zarus Test");
    printf("delete non-empty key refused: %s\n", r != 0 ? "yes" : "NO");
    RegCloseKey(k);
    size = sizeof text;
    r = RegGetValueA(HKEY_LOCAL_MACHINE, "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", "ProductName", RRF_RT_REG_SZ, NULL, text, &size);
    printf("product name: %s\n", r == 0 ? text : "MISSING");
    r = RegOpenKeyExA(HKEY_LOCAL_MACHINE, "SOFTWARE\\No Such Key", 0, KEY_READ, &k);
    printf("missing key: %s\n", r == ERROR_FILE_NOT_FOUND ? "not found, correct" : "WRONG");
    if (clean) {
        r = RegDeleteTreeA(HKEY_CURRENT_USER, "Software\\Zarus Test");
        printf("cleaned up: %s\n", r == 0 ? "ok" : "FAILED");
    }
    return 0;
}

/* Internet: look up a name, download a web page over TCP, a non-blocking connect
   with select, and (udp mode) a UDP echo. */
static int net_test(int argc, char **argv) {
    WSADATA wsa;
    const char *host = argc > 2 ? argv[2] : "example.com";
    const char *port = argc > 3 ? argv[3] : "80";
    const char *path = argc > 4 ? argv[4] : "/";
    int started = WSAStartup(MAKEWORD(2, 2), &wsa);
    printf("WSAStartup: %d (version %x)\n", started, wsa.wVersion);
    if (strcmp(argv[1], "udp") == 0) {
        SOCKET u = socket(AF_INET, SOCK_DGRAM, 0);
        struct sockaddr_in to = {0}, from;
        int fl = sizeof from;
        char buf[200];
        to.sin_family = AF_INET;
        to.sin_port = htons((unsigned short)atoi(port));
        to.sin_addr.s_addr = inet_addr(host);
        DWORD ms = 3000;
        setsockopt(u, SOL_SOCKET, SO_RCVTIMEO, (char *)&ms, sizeof ms);
        sendto(u, "ping from Zarus OS", 18, 0, (struct sockaddr *)&to, sizeof to);
        int n = recvfrom(u, buf, sizeof buf - 1, 0, (struct sockaddr *)&from, &fl);
        if (n >= 0) buf[n] = 0;
        printf("udp echo: %s [%s] from %s:%d\n", n > 0 ? "ok" : "FAILED", n > 0 ? buf : "", inet_ntoa(from.sin_addr), ntohs(from.sin_port));
        closesocket(u);
        return n > 0 ? 0 : 1;
    }
    struct addrinfo hints = {0}, *res = NULL;
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    DWORD t0 = GetTickCount();
    int r = getaddrinfo(host, port, &hints, &res);
    if (r) { printf("getaddrinfo(%s): error %d\n", host, r); return 1; }
    char ip[32];
    inet_ntop(AF_INET, &((struct sockaddr_in *)res->ai_addr)->sin_addr, ip, sizeof ip);
    printf("%s is %s (%lu ms)\n", host, ip, GetTickCount() - t0);
    struct hostent *he = gethostbyname(host);
    printf("gethostbyname: %s\n", he && he->h_addr_list[0] ? inet_ntoa(*(struct in_addr *)he->h_addr_list[0]) : "FAILED");

    SOCKET s = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    t0 = GetTickCount();
    if (connect(s, res->ai_addr, (int)res->ai_addrlen)) { printf("connect failed: %d\n", WSAGetLastError()); return 1; }
    printf("connected in %lu ms\n", GetTickCount() - t0);
    char req[512], buf[4096];
    snprintf(req, sizeof req, "GET %s HTTP/1.1\r\nHost: %s\r\nUser-Agent: ZarusOS-ctest\r\nConnection: close\r\n\r\n", path, host);
    send(s, req, (int)strlen(req), 0);
    long total = 0;
    int n, first = 1;
    while ((n = recv(s, buf, sizeof buf - 1, 0)) > 0) {
        if (first) {
            buf[n] = 0;
            char *eol = strstr(buf, "\r\n");
            if (eol) *eol = 0;
            printf("reply: %s\n", buf);
            first = 0;
        }
        total += n;
    }
    printf("downloaded %ld bytes in %lu ms (last recv %d, error %d)\n", total, GetTickCount() - t0, n, n < 0 ? WSAGetLastError() : 0);
    closesocket(s);

    /* Non-blocking connect, then select until it's done. */
    s = socket(AF_INET, SOCK_STREAM, 0);
    u_long on = 1;
    ioctlsocket(s, FIONBIO, &on);
    r = connect(s, res->ai_addr, (int)res->ai_addrlen);
    int e = WSAGetLastError();
    fd_set w, x;
    FD_ZERO(&w); FD_SET(s, &w);
    FD_ZERO(&x); FD_SET(s, &x);
    struct timeval tv = {10, 0};
    int ready = select(0, NULL, &w, &x, &tv);
    printf("non-blocking connect: %s, select %d, writable %s\n", r == SOCKET_ERROR && e == WSAEWOULDBLOCK ? "would block, correct" : "WRONG", ready, FD_ISSET(s, &w) ? "yes" : "no");
    char one;
    r = recv(s, &one, 1, 0);
    printf("recv with nothing there: %s\n", r == SOCKET_ERROR && WSAGetLastError() == WSAEWOULDBLOCK ? "would block, correct" : "WRONG");
    closesocket(s);
    freeaddrinfo(res);

    s = socket(AF_INET, SOCK_STREAM, 0);
    printf("listen refused (firewall): %s\n", listen(s, 5) == SOCKET_ERROR && WSAGetLastError() == WSAEACCES ? "yes" : "NO");
    closesocket(s);
    printf("IPv6 socket refused: %s\n", socket(AF_INET6, SOCK_STREAM, 0) == INVALID_SOCKET ? "yes" : "NO");
    WSACleanup();
    return total > 0 ? 0 : 1;
}


/* Requests that finish later (Wine layer): completion ports, overlapped WSARecv,
   ConnectEx, WSAEventSelect. Downloads the same page three ways. */
static int fetch_request(char *req, size_t n, const char *host, const char *path) {
    return snprintf(req, n, "GET %s HTTP/1.1\r\nHost: %s\r\nUser-Agent: ZarusOS-ctest\r\nConnection: close\r\n\r\n", path, host);
}

static int async_test(int argc, char **argv) {
    WSADATA wsa;
    const char *host = argc > 2 ? argv[2] : "example.com";
    const char *port = argc > 3 ? argv[3] : "80";
    const char *path = argc > 4 ? argv[4] : "/";
    int fails = 0;
    WSAStartup(MAKEWORD(2, 2), &wsa);
    struct addrinfo hints = {0}, *res = NULL;
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    if (getaddrinfo(host, port, &hints, &res)) { printf("look-up failed\n"); return 1; }
    char req[512], buf[4096];
    int reqlen = fetch_request(req, sizeof req, host, path);

    /* 1. A completion port on its own: post a packet, take it back, time out. */
    HANDLE cport = CreateIoCompletionPort(INVALID_HANDLE_VALUE, NULL, 0, 0);
    DWORD bytes = 0; ULONG_PTR key = 0; OVERLAPPED *ov = NULL;
    OVERLAPPED mine = {0};
    PostQueuedCompletionStatus(cport, 42, 7, &mine);
    BOOL ok = GetQueuedCompletionStatus(cport, &bytes, &key, &ov, 1000);
    printf("port round trip: %s\n", ok && bytes == 42 && key == 7 && ov == &mine ? "ok" : "WRONG");
    fails += !(ok && bytes == 42 && key == 7 && ov == &mine);
    DWORD t0 = GetTickCount();
    ok = GetQueuedCompletionStatus(cport, &bytes, &key, &ov, 200);
    DWORD waited = GetTickCount() - t0;
    printf("empty port times out: %s (%lu ms)\n", !ok && GetLastError() == WAIT_TIMEOUT && waited >= 150 ? "ok" : "WRONG", waited);
    fails += !(!ok && GetLastError() == WAIT_TIMEOUT);

    /* 2. ConnectEx + overlapped WSASend/WSARecv, results through the port. */
    SOCKET s = WSASocketW(AF_INET, SOCK_STREAM, IPPROTO_TCP, NULL, 0, WSA_FLAG_OVERLAPPED);
    CreateIoCompletionPort((HANDLE)s, cport, 99, 0);
    LPFN_CONNECTEX connect_ex = NULL;
    GUID guid = WSAID_CONNECTEX;
    DWORD got;
    WSAIoctl(s, SIO_GET_EXTENSION_FUNCTION_POINTER, &guid, sizeof guid, &connect_ex, sizeof connect_ex, &got, NULL, NULL);
    struct sockaddr_in any = {0};
    any.sin_family = AF_INET;
    bind(s, (struct sockaddr *)&any, sizeof any);
    OVERLAPPED co = {0};
    BOOL c = connect_ex && connect_ex(s, res->ai_addr, (int)res->ai_addrlen, req, reqlen, NULL, &co);
    int e = WSAGetLastError();
    printf("ConnectEx: %s\n", c ? "finished at once" : e == ERROR_IO_PENDING ? "pending, correct" : "FAILED");
    ok = GetQueuedCompletionStatus(cport, &bytes, &key, &ov, 10000);
    printf("ConnectEx done through port: %s (key %lu, sent %lu bytes)\n", ok && ov == &co && key == 99 && bytes == (DWORD)reqlen ? "ok" : "WRONG", (unsigned long)key, bytes);
    fails += !(ok && ov == &co && key == 99);
    setsockopt(s, SOL_SOCKET, SO_UPDATE_CONNECT_CONTEXT, NULL, 0);
    long total = 0;
    int first = 1, pending_seen = 0;
    for (;;) {
        OVERLAPPED ro = {0};
        WSABUF wb = {sizeof buf - 1, buf};
        DWORD flags = 0, n = 0;
        int r = WSARecv(s, &wb, 1, &n, &flags, &ro, NULL);
        if (r == SOCKET_ERROR && WSAGetLastError() == WSA_IO_PENDING) pending_seen = 1;
        else if (r == SOCKET_ERROR) { printf("WSARecv error %d\n", WSAGetLastError()); fails++; break; }
        /* Finished at once or later: either way the packet comes through the port. */
        ok = GetQueuedCompletionStatus(cport, &n, &key, &ov, 10000);
        if (!ok || ov != &ro) { printf("recv completion WRONG (ok %d, error %lu)\n", ok, GetLastError()); fails++; break; }
        if (n == 0) break;
        if (first) {
            buf[n] = 0;
            char *eol = strstr(buf, "\r\n");
            if (eol) *eol = 0;
            printf("overlapped reply: %s\n", buf);
            first = 0;
        }
        total += n;
    }
    printf("overlapped download: %ld bytes, a receive waited (pending): %s\n", total, pending_seen ? "yes" : "no");
    fails += total == 0;
    closesocket(s);

    /* 3. WSAEventSelect: connect, write, read on network events. */
    s = socket(AF_INET, SOCK_STREAM, 0);
    WSAEVENT ev = WSACreateEvent();
    WSAEventSelect(s, ev, FD_CONNECT | FD_READ | FD_CLOSE);
    int r = connect(s, res->ai_addr, (int)res->ai_addrlen);
    printf("event connect: %s\n", r == SOCKET_ERROR && WSAGetLastError() == WSAEWOULDBLOCK ? "would block, correct" : "WRONG");
    WSANETWORKEVENTS ne;
    long seen = 0, etotal = 0;
    int sent = 0, rounds = 0;
    while (rounds++ < 200) {
        DWORD w = WSAWaitForMultipleEvents(1, &ev, FALSE, 10000, FALSE);
        if (w != WSA_WAIT_EVENT_0) { printf("event wait timed out\n"); break; }
        WSAEnumNetworkEvents(s, ev, &ne);
        seen |= ne.lNetworkEvents;
        if ((ne.lNetworkEvents & FD_CONNECT) && ne.iErrorCode[FD_CONNECT_BIT] == 0 && !sent) {
            send(s, req, reqlen, 0);
            sent = 1;
        }
        int closed = 0;
        if (ne.lNetworkEvents & (FD_READ | FD_CLOSE)) {
            int n;
            while ((n = recv(s, buf, sizeof buf, 0)) > 0) etotal += n;
            if (n == 0) closed = 1;
            else if (WSAGetLastError() != WSAEWOULDBLOCK) printf("recv error %d\n", WSAGetLastError());
        }
        if (closed || (ne.lNetworkEvents & FD_CLOSE)) {
            if (etotal < 100) printf("stopped early: closed %d, events %lx\n", closed, ne.lNetworkEvents);
            break;
        }
    }
    printf("event download: %ld bytes, events:%s%s%s\n", etotal, seen & FD_CONNECT ? " connect" : "", seen & FD_READ ? " read" : "", seen & FD_CLOSE ? " close" : "");
    fails += !(etotal > 0 && (seen & FD_CONNECT) && (seen & FD_READ));
    closesocket(s);
    WSACloseEvent(ev);
    CloseHandle(cport);
    freeaddrinfo(res);
    WSACleanup();
    printf("async test: %s\n", fails ? "FAILED" : "all correct");
    return fails;
}

static int cmp(const void *a, const void *b) { return *(const int *)a - *(const int *)b; }

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "threads") == 0) return threads_test();
    if (argc > 1 && (strcmp(argv[1], "net") == 0 || strcmp(argv[1], "udp") == 0)) return net_test(argc, argv);
    if (argc > 1 && strcmp(argv[1], "async") == 0) return async_test(argc, argv);
    if (argc > 1 && strcmp(argv[1], "registry") == 0) return registry_test(argc > 2);
    if (argc > 1 && strcmp(argv[1], "files") == 0) return files_test();
    if (argc > 1 && strcmp(argv[1], "read") == 0) {
        /* Keyboard input: echo each typed line in capitals until ^Z. */
        char line[256];
        int n = 0;
        printf("type lines (^Z alone to finish):\n");
        while (fgets(line, sizeof line, stdin)) {
            for (char *p = line; *p; p++) if (*p >= 'a' && *p <= 'z') *p -= 32;
            printf("  you typed: %s", line);
            n++;
        }
        printf("  %d lines, end of input\n", n);
        return n;
    }
    printf("ctest: a C program (MinGW + msvcrt) on Surface OS\n");
    for (int i = 0; i < argc; i++) printf("  argv[%d] = \"%s\"\n", i, argv[i]);
    int n = 1000;
    int *v = malloc(n * sizeof *v);
    for (int i = 0; i < n; i++) v[i] = (i * 7919) % n;
    qsort(v, n, sizeof *v, cmp);
    int sorted = 1;
    for (int i = 0; i < n; i++) sorted &= v[i] == i;
    printf("  qsort of %d numbers: %s\n", n, sorted ? "correct" : "WRONG");
    free(v);
    char buf[64];
    snprintf(buf, sizeof buf, "%s-%05.2f-%x-%c", "fmt", 3.14159, 0xBEEF, 'Z');
    printf("  formatting: %s (%zu chars)\n", buf, strlen(buf));
    FILE *f = fopen("CTEST.TXT", "w");
    if (f) {
        fprintf(f, "written by ctest.exe on Surface OS\n");
        fclose(f);
        f = fopen("CTEST.TXT", "r");
        if (f && fgets(buf, sizeof buf, f)) printf("  file round trip: %s", buf);
        else printf("  file round trip: read back failed\n");
        if (f) fclose(f);
    } else {
        printf("  file round trip: can't create CTEST.TXT\n");
    }
    fprintf(stderr, "  (this line goes to stderr)\n");
    return argc > 1 ? atoi(argv[1]) : 0;
}
