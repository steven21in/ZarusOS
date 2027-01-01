/* wintest.exe: an ordinary Win32 windowed program (MinGW, user32 + gdi32) to test
   Zarus OS's own user32.dll / gdi32.dll: a window class and procedure, painting with
   brushes, pens and text, child controls (label, text box, buttons, check box),
   a timer, mouse drawing, keys, resizing, and message boxes.

   Build: x86_64-w64-mingw32-gcc -O2 -municode -mwindows -o wintest.exe wintest.c */
#include <windows.h>
#include <wchar.h>

#define ID_EDIT 101
#define ID_HELLO 102
#define ID_CLEAR 103
#define ID_BOLD 104
#define ID_CLOCK 105
#define ID_TIMER 1

static HWND edit, hello, clear, bold, clock_label;
static HFONT big;
static POINT dots[512];
static int ndots, ticks;

static void layout(HWND w) {
    RECT r;
    GetClientRect(w, &r);
    int W = r.right, H = r.bottom;
    MoveWindow(clock_label, 16, 12, W - 32, 28, TRUE);
    MoveWindow(edit, 16, 150, W - 32, H - 220, TRUE);
    MoveWindow(hello, 16, H - 56, 150, 40, TRUE);
    MoveWindow(clear, 180, H - 56, 120, 40, TRUE);
    MoveWindow(bold, 316, H - 56, 160, 40, TRUE);
}

static LRESULT CALLBACK proc(HWND w, UINT m, WPARAM wp, LPARAM lp) {
    switch (m) {
    case WM_CREATE: {
        HINSTANCE inst = ((CREATESTRUCTW *)lp)->hInstance;
        clock_label = CreateWindowExW(0, L"STATIC", L"Started", WS_CHILD | WS_VISIBLE, 0, 0, 10, 10, w, (HMENU)ID_CLOCK, inst, NULL);
        edit = CreateWindowExW(WS_EX_CLIENTEDGE, L"EDIT", L"Type here.\r\nThis text box is our own EDIT control.",
                               WS_CHILD | WS_VISIBLE | WS_BORDER | ES_MULTILINE | ES_AUTOVSCROLL, 0, 0, 10, 10, w, (HMENU)ID_EDIT, inst, NULL);
        hello = CreateWindowExW(0, L"BUTTON", L"Say hello", WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON, 0, 0, 10, 10, w, (HMENU)ID_HELLO, inst, NULL);
        clear = CreateWindowExW(0, L"BUTTON", L"Clear", WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON, 0, 0, 10, 10, w, (HMENU)ID_CLEAR, inst, NULL);
        bold = CreateWindowExW(0, L"BUTTON", L"Big text", WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX, 0, 0, 10, 10, w, (HMENU)ID_BOLD, inst, NULL);
        big = CreateFontW(32, 0, 0, 0, FW_BOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, 0, 0, L"Segoe UI");
        SetTimer(w, ID_TIMER, 1000, NULL);
        layout(w);
        SetFocus(edit);
        return 0;
    }
    case WM_SIZE:
        layout(w);
        InvalidateRect(w, NULL, TRUE);
        return 0;
    case WM_TIMER: {
        wchar_t t[64];
        ticks++;
        swprintf(t, 64, L"Running for %d s. Draw with your finger in the strip below.", ticks);
        SetWindowTextW(clock_label, t);
        return 0;
    }
    case WM_COMMAND:
        switch (LOWORD(wp)) {
        case ID_HELLO: {
            wchar_t text[256], msg[320];
            GetWindowTextW(edit, text, 256);
            swprintf(msg, 320, L"Hello from a Windows program!\n\nThe text box holds %d characters.", lstrlenW(text));
            MessageBoxW(w, msg, L"wintest", MB_OK | MB_ICONINFORMATION);
            return 0;
        }
        case ID_CLEAR:
            SetWindowTextW(edit, L"");
            ndots = 0;
            InvalidateRect(w, NULL, TRUE);
            SetFocus(edit);
            return 0;
        case ID_BOLD:
            InvalidateRect(w, NULL, TRUE);
            return 0;
        }
        break;
    case WM_LBUTTONDOWN:
    case WM_MOUSEMOVE:
        if ((m == WM_LBUTTONDOWN || (wp & MK_LBUTTON)) && ndots < 512) {
            int x = (short)LOWORD(lp), y = (short)HIWORD(lp);
            if (y >= 48 && y < 140) {
                dots[ndots].x = x;
                dots[ndots].y = y;
                ndots++;
                RECT r = {x - 6, y - 6, x + 6, y + 6};
                InvalidateRect(w, &r, FALSE);
            }
        }
        return 0;
    case WM_PAINT: {
        PAINTSTRUCT ps;
        HDC dc = BeginPaint(w, &ps);
        RECT r;
        GetClientRect(w, &r);
        /* The drawing strip: a soft blue band with a circle, a line and text. */
        RECT strip = {16, 48, r.right - 16, 140};
        HBRUSH band = CreateSolidBrush(RGB(0xE8, 0xF0, 0xFE));
        FillRect(dc, &strip, band);
        DeleteObject(band);
        HPEN pen = CreatePen(PS_SOLID, 3, RGB(0x2B, 0x5D, 0x9E));
        HGDIOBJ oldpen = SelectObject(dc, pen);
        HBRUSH orange = CreateSolidBrush(RGB(0xF2, 0x9B, 0x38));
        HGDIOBJ oldbr = SelectObject(dc, orange);
        Ellipse(dc, r.right - 120, 58, r.right - 40, 130);
        MoveToEx(dc, r.right - 300, 130, NULL);
        LineTo(dc, r.right - 150, 60);
        SelectObject(dc, oldbr);
        SelectObject(dc, oldpen);
        DeleteObject(orange);
        DeleteObject(pen);
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, RGB(0x20, 0x30, 0x50));
        HGDIOBJ oldfont = NULL;
        if (SendMessageW(bold, BM_GETCHECK, 0, 0) == BST_CHECKED)
            oldfont = SelectObject(dc, big);
        TextOutW(dc, 28, 60, L"Drawn with GDI", 14);
        if (oldfont)
            SelectObject(dc, oldfont);
        HBRUSH ink = CreateSolidBrush(RGB(0xD0, 0x30, 0x50));
        for (int i = 0; i < ndots; i++) {
            RECT d = {dots[i].x - 4, dots[i].y - 4, dots[i].x + 4, dots[i].y + 4};
            FillRect(dc, &d, ink);
        }
        DeleteObject(ink);
        EndPaint(w, &ps);
        return 0;
    }
    case WM_CLOSE:
        if (MessageBoxW(w, L"Close wintest?", L"wintest", MB_YESNO | MB_ICONQUESTION) == IDYES)
            DestroyWindow(w);
        return 0;
    case WM_DESTROY:
        KillTimer(w, ID_TIMER);
        PostQuitMessage(7);
        return 0;
    }
    return DefWindowProcW(w, m, wp, lp);
}

int WINAPI wWinMain(HINSTANCE inst, HINSTANCE prev, PWSTR cmd, int show) {
    (void)prev;
    WNDCLASSEXW wc = {0};
    wc.cbSize = sizeof wc;
    wc.lpfnWndProc = proc;
    wc.hInstance = inst;
    wc.hCursor = LoadCursorW(NULL, (LPCWSTR)IDC_ARROW);
    wc.hbrBackground = (HBRUSH)(COLOR_WINDOW + 1);
    wc.lpszClassName = L"WinTest";
    if (!RegisterClassExW(&wc))
        return 1;
    HWND w = CreateWindowExW(0, L"WinTest", L"wintest - a Windows program", WS_OVERLAPPEDWINDOW, CW_USEDEFAULT, CW_USEDEFAULT, 800, 560, NULL, NULL, inst, NULL);
    if (!w)
        return 2;
    ShowWindow(w, show);
    UpdateWindow(w);
    if (cmd && wcsstr(cmd, L"quit"))
        PostMessageW(w, WM_CLOSE, 0, 0);
    MSG msg;
    while (GetMessageW(&msg, NULL, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    return (int)msg.wParam;
}
