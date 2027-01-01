/*
 * Zarus OS display driver for Wine's win32u (like Wine's winex11.drv or
 * wineandroid.drv, but for the Zarus OS desktop).
 *
 * Each visible top-level window gets a window surface: Wine draws into its
 * pixels, and flushing copies them into a Zarus OS window (the same kind our
 * own user32 uses: the LzGui* system calls, src/user/gui.rs). A thread of the
 * program waits for touches, the pointer, keys and close requests from the
 * desktop and hands them to Wine as input.
 *
 * Copyright 2026 Zarus OS authors. GNU LGPL 2.1 or later, like Wine.
 */
#include <stdarg.h>
#include <string.h>
#include <stdlib.h>
#include "ntstatus.h"
#define WIN32_NO_STATUS
#include "windef.h"
#include "winbase.h"
#include "ntgdi_private.h"
#include "ntuser_private.h"
#include "wine/debug.h"

WINE_DEFAULT_DEBUG_CHANNEL(lzdrv);

/* ---- LzGui system calls (numbers 0xFFFF0100 + index of src/user/gui.rs FUNCS) ------------ */

enum { GUI_CREATE, GUI_BUFFER, GUI_RESIZE, GUI_PRESENT, GUI_TITLE, GUI_SHOW, GUI_DESTROY, GUI_EVENT, GUI_FONT, GUI_SCREEN, GUI_PLACE, GUI_DPI, GUI_WORDS = 25 };

static ULONG_PTR lzgui( unsigned int call, ULONG_PTR a, ULONG_PTR b, ULONG_PTR c )
{
    register ULONG_PTR r10 __asm__("r10") = a;
    register ULONG_PTR rdx __asm__("rdx") = b;
    register ULONG_PTR r8 __asm__("r8") = c;
    ULONG_PTR rax = 0xFFFF0100u + call;
    __asm__ volatile ( "int $0x2e" : "+a" (rax), "+r" (r10), "+r" (rdx), "+r" (r8) : : "rcx", "r9", "r11", "memory" );
    return rax;
}

static int screen_w = 1280, screen_h = 800;

static void read_screen(void)
{
    ULONG_PTR s = lzgui( GUI_SCREEN, 0, 0, 0 );
    if ((UINT)s && (s >> 32)) { screen_w = (UINT)s; screen_h = s >> 32; }
}

/* Wine's system DPI when no LogPixels is set (patch 0003): like Windows' own
 * defaults, 150% for a Surface Go-class 1200-line screen. */
UINT lz_default_dpi(void)
{
    /* The size chosen in Settings > Display > Windows programs. */
    UINT dpi = (UINT)lzgui( GUI_DPI, 0, 0, 0 );
    if (dpi >= 96 && dpi <= 480) return dpi;
    read_screen();
    if (screen_h >= 1200) return 144;
    if (screen_h >= 900) return 120;
    return 96;
}

/* ---- Windows we show ---------------------------------------------------------------------- */

struct lz_surface;

struct lz_window
{
    HWND hwnd;
    ULONG_PTR gui;              /* Zarus OS window id (0 = none yet) */
    RECT rect;                  /* what our window shows (the visible rect), screen coordinates */
    RECT frame;                 /* window rect minus visible rect: Wine's frame we leave out */
    int gui_w, gui_h;
    BOOL shown;
    struct window_surface *layered;   /* the picture UpdateLayeredWindow gave it (own reference) */
};

#define MAX_WINDOWS 256
static struct lz_window windows[MAX_WINDOWS];
static RTL_CRITICAL_SECTION win_lock;

static struct lz_window *find_window( HWND hwnd, BOOL create )
{
    struct lz_window *free_slot = NULL;
    int i;
    for (i = 0; i < MAX_WINDOWS; i++)
    {
        if (windows[i].hwnd == hwnd) return &windows[i];
        if (!windows[i].hwnd && !free_slot) free_slot = &windows[i];
    }
    if (!create || !free_slot) return NULL;
    memset( free_slot, 0, sizeof(*free_slot) );
    free_slot->hwnd = hwnd;
    return free_slot;
}

static struct lz_window *window_of_gui( ULONG_PTR gui )
{
    int i;
    for (i = 0; i < MAX_WINDOWS; i++) if (windows[i].hwnd && windows[i].gui == gui) return &windows[i];
    return NULL;
}

static void start_input_thread(void);

/* A pop-up that belongs to another window and isn't a dialog box: Chromium's bubbles,
 * its search-bar list and link status. Our desktop treats a window with a title as a
 * box that holds every touch outside it, so these get none (Brave took no taps on its
 * page while one was up). */
static BOOL is_bubble( HWND hwnd )
{
    DWORD style = NtUserGetWindowLongW( hwnd, GWL_STYLE ), ex_style = NtUserGetWindowLongW( hwnd, GWL_EXSTYLE );
    if ((style & WS_CAPTION) == WS_CAPTION) return FALSE;
    if (!(ex_style & (WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW))) return FALSE;
    return NtUserGetWindowLongPtrW( hwnd, GWLP_HWNDPARENT ) != 0;
}

/* Make (or size) the Zarus OS window for a top-level window. */
static ULONG_PTR ensure_gui( struct lz_window *w, int width, int height )
{
    if (width > screen_w) width = screen_w;
    if (height > screen_h) height = screen_h;
    if (width < 1) width = 1;
    if (height < 1) height = 1;
    if (!w->gui)
    {
        WCHAR title[256];
        title[0] = 0;
        if (!is_bubble( w->hwnd )) NtUserInternalGetWindowText( w->hwnd, title, ARRAY_SIZE(title) );
        w->gui = lzgui( GUI_CREATE, width, height, (ULONG_PTR)title );
        w->gui_w = width;
        w->gui_h = height;
        start_input_thread();
    }
    else if (w->gui_w != width || w->gui_h != height)
    {
        if (lzgui( GUI_RESIZE, w->gui, width, height ))
        {
            w->gui_w = width;
            w->gui_h = height;
        }
    }
    return w->gui;
}

/* ---- Window surfaces ---------------------------------------------------------------------- */

struct lz_surface
{
    struct window_surface header;
    HWND hwnd;
    RTL_CRITICAL_SECTION cs;
    RECT bounds;                /* what changed since the last flush (surface coordinates) */
    void *bits;
    BITMAPINFO info;            /* 32 bpp, top-down */
};

static struct lz_surface *impl( struct window_surface *s ) { return (struct lz_surface *)s; }

static void lz_surface_lock( struct window_surface *s ) { RtlEnterCriticalSection( &impl(s)->cs ); }
static void lz_surface_unlock( struct window_surface *s ) { RtlLeaveCriticalSection( &impl(s)->cs ); }

static void *lz_surface_get_info( struct window_surface *s, BITMAPINFO *info )
{
    *info = impl(s)->info;
    return impl(s)->bits;
}

static RECT *lz_surface_get_bounds( struct window_surface *s ) { return &impl(s)->bounds; }

static void lz_surface_set_region( struct window_surface *s, HRGN region ) { }

static void lz_surface_flush( struct window_surface *s )
{
    struct lz_surface *surface = impl(s);
    int width = s->rect.right - s->rect.left, height = s->rect.bottom - s->rect.top;
    struct lz_window *w;
    UINT *dst;
    RECT r;
    int y;

    lz_surface_lock( s );
    r = surface->bounds;
    SetRectEmpty( &surface->bounds );
    lz_surface_unlock( s );
    if (IsRectEmpty( &r )) return;

    RtlEnterCriticalSection( &win_lock );
    w = find_window( surface->hwnd, FALSE );
    if (w && w->gui && (dst = (UINT *)lzgui( GUI_BUFFER, w->gui, 0, 0 )))
    {
        if (r.right > w->gui_w) r.right = w->gui_w;
        if (r.bottom > w->gui_h) r.bottom = w->gui_h;
        if (r.right > width) r.right = width;
        if (r.bottom > height) r.bottom = height;
        for (y = max( r.top, 0 ); y < r.bottom; y++)
            memcpy( dst + y * w->gui_w + r.left, (UINT *)surface->bits + y * width + r.left,
                    (r.right - r.left) * 4 );
        lzgui( GUI_PRESENT, w->gui, 0, 0 );
    }
    RtlLeaveCriticalSection( &win_lock );
}

static void lz_surface_destroy( struct window_surface *s )
{
    struct lz_surface *surface = impl(s);
    RtlDeleteCriticalSection( &surface->cs );
    free( surface->bits );
    free( surface );
}

static const struct window_surface_funcs lz_surface_funcs =
{
    lz_surface_lock, lz_surface_unlock, lz_surface_get_info, lz_surface_get_bounds,
    lz_surface_set_region, lz_surface_flush, lz_surface_destroy
};

static struct window_surface *create_surface( HWND hwnd, const RECT *rect )
{
    struct lz_surface *surface;
    int width = rect->right - rect->left, height = rect->bottom - rect->top;

    if (!(surface = calloc( 1, sizeof(*surface) ))) return NULL;
    surface->header.funcs = &lz_surface_funcs;
    surface->header.rect = *rect;
    surface->header.ref = 1;
    surface->hwnd = hwnd;
    RtlInitializeCriticalSection( &surface->cs );
    surface->info.bmiHeader.biSize = sizeof(surface->info.bmiHeader);
    surface->info.bmiHeader.biWidth = width;
    surface->info.bmiHeader.biHeight = -height;
    surface->info.bmiHeader.biPlanes = 1;
    surface->info.bmiHeader.biBitCount = 32;
    surface->info.bmiHeader.biCompression = BI_RGB;
    surface->info.bmiHeader.biSizeImage = width * height * 4;
    if (!(surface->bits = calloc( 1, (size_t)width * height * 4 + 4 )))
    {
        free( surface );
        return NULL;
    }
    SetRect( &surface->bounds, 0, 0, width, height );   /* the first flush sends everything */
    return &surface->header;
}

/* ---- Driver entry points ------------------------------------------------------------------ */

static BOOL is_top_level( HWND hwnd )
{
    return NtUserGetAncestor( hwnd, GA_PARENT ) == NtUserGetDesktopWindow();
}

static BOOL has_our_frame( HWND hwnd )
{
    return (NtUserGetWindowLongW( hwnd, GWL_STYLE ) & WS_CAPTION) == WS_CAPTION;
}

extern BOOL WINAPI AdjustWindowRectEx( RECT *rect, DWORD style, BOOL menu, DWORD ex_style );

/* The window rect without the caption and frame, as Wine's WM_NCCALCSIZE (defwnd.c
 * handle_nc_calc_size) takes them off before the menu bar. */
static void inner_rect( HWND hwnd, const RECT *window_rect, const RECT *client_rect, RECT *out )
{
    DWORD style = NtUserGetWindowLongW( hwnd, GWL_STYLE ), ex_style = NtUserGetWindowLongW( hwnd, GWL_EXSTYLE );
    RECT adj = { 0, 0, 0, 0 };

    *out = *client_rect;
    if (style & WS_MINIMIZE) return;
    AdjustWindowRectEx( &adj, style, FALSE, ex_style & ~WS_EX_CLIENTEDGE );
    SetRect( out, window_rect->left - adj.left, window_rect->top - adj.top,
             window_rect->right - adj.right, window_rect->bottom - adj.bottom );
    /* (a program that draws its own frame: keep to what Wine calls the client) */
    if (out->left > client_rect->left || out->top > client_rect->top ||
        out->right < client_rect->right || out->bottom < client_rect->bottom)
        *out = *client_rect;
}

static BOOL lz_WindowPosChanging( HWND hwnd, HWND insert_after, UINT swp_flags, const RECT *window_rect,
                                  const RECT *client_rect, RECT *visible_rect, struct window_surface **surface )
{
    RECT rect;

    *visible_rect = *window_rect;
    if (!is_top_level( hwnd )) return TRUE;
    /* Our desktop draws the title bar and border of a captioned window, so those are
     * left out (like a window manager's decorations under X11). The rest of Wine's
     * non-client area stays: the menu bar, the client edge and scroll bars. */
    if (has_our_frame( hwnd )) inner_rect( hwnd, window_rect, client_rect, visible_rect );
    if (swp_flags & SWP_HIDEWINDOW) return TRUE;
    if (!(swp_flags & SWP_SHOWWINDOW) && !(NtUserGetWindowLongW( hwnd, GWL_STYLE ) & WS_VISIBLE)) return TRUE;

    rect = *visible_rect;
    OffsetRect( &rect, -rect.left, -rect.top );
    if (rect.right < 1 || rect.bottom < 1) return TRUE;
    if (*surface && EqualRect( &(*surface)->rect, &rect )) return TRUE;   /* still fits */
    if (*surface) window_surface_release( *surface );
    *surface = NULL;
    /* A layered window (UpdateLayeredWindow) keeps the picture it was given, also while
     * it was hidden: hand that out again rather than a new, black one. */
    if (NtUserGetWindowLongW( hwnd, GWL_EXSTYLE ) & WS_EX_LAYERED)
    {
        struct lz_window *w;
        RtlEnterCriticalSection( &win_lock );
        if ((w = find_window( hwnd, FALSE )) && w->layered && EqualRect( &w->layered->rect, &rect ))
            *surface = w->layered;
        if (*surface) window_surface_add_ref( *surface );
        RtlLeaveCriticalSection( &win_lock );
    }
    if (!*surface) *surface = create_surface( hwnd, &rect );
    return TRUE;
}

static void lz_WindowPosChanged( HWND hwnd, HWND insert_after, UINT swp_flags, const RECT *window_rect,
                                 const RECT *client_rect, const RECT *visible_rect, const RECT *valid_rects,
                                 struct window_surface *surface )
{
    struct lz_window *w;
    BOOL visible = (NtUserGetWindowLongW( hwnd, GWL_STYLE ) & WS_VISIBLE) != 0;

    if (!is_top_level( hwnd )) return;
    RtlEnterCriticalSection( &win_lock );
    if ((w = find_window( hwnd, visible )))
    {
        w->rect = *visible_rect;
        SetRect( &w->frame, visible_rect->left - window_rect->left, visible_rect->top - window_rect->top,
                 window_rect->right - visible_rect->right, window_rect->bottom - visible_rect->bottom );
        if (visible && surface)
        {
            ensure_gui( w, visible_rect->right - visible_rect->left, visible_rect->bottom - visible_rect->top );
            /* Where it is on Wine's screen: the desktop places menus and other popups
             * by it, beside the window they belong to. */
            lzgui( GUI_PLACE, w->gui, (ULONG_PTR)(LONG_PTR)visible_rect->left, (ULONG_PTR)(LONG_PTR)visible_rect->top );
            if (!w->shown)
            {
                lzgui( GUI_SHOW, w->gui, 1, 1 );
                w->shown = TRUE;
                /* what was drawn before it had a window of ours (a layered window's picture) */
                if (surface->funcs == &lz_surface_funcs)
                {
                    lz_surface_lock( surface );
                    SetRect( &impl(surface)->bounds, 0, 0, surface->rect.right, surface->rect.bottom );
                    lz_surface_unlock( surface );
                    lz_surface_flush( surface );
                }
            }
        }
        else if (!visible && w->shown)
        {
            lzgui( GUI_SHOW, w->gui, 0, 0 );
            w->shown = FALSE;
        }
    }
    RtlLeaveCriticalSection( &win_lock );
}

static void lz_DestroyWindow( HWND hwnd )
{
    struct lz_window *w;
    RtlEnterCriticalSection( &win_lock );
    if ((w = find_window( hwnd, FALSE )))
    {
        if (w->gui) lzgui( GUI_DESTROY, w->gui, 0, 0 );
        if (w->layered) window_surface_release( w->layered );
        w->layered = NULL;
        w->hwnd = 0;
    }
    RtlLeaveCriticalSection( &win_lock );
}

static void lz_SetWindowText( HWND hwnd, const WCHAR *text )
{
    struct lz_window *w;
    RtlEnterCriticalSection( &win_lock );
    if ((w = find_window( hwnd, FALSE )) && w->gui && !is_bubble( hwnd )) lzgui( GUI_TITLE, w->gui, (ULONG_PTR)text, 0 );
    RtlLeaveCriticalSection( &win_lock );
}

static BOOL lz_CreateWindow( HWND hwnd ) { return TRUE; }

/* UpdateLayeredWindow: the program hands over the whole picture of a popup (Chromium's
 * bubbles, menus and tooltips use it). Our windows have no see-through parts, so the
 * picture is laid over a light background; without this the window stayed black. */
static BOOL lz_UpdateLayeredWindow( HWND hwnd, const UPDATELAYEREDWINDOWINFO *info, const RECT *window_rect )
{
    BLENDFUNCTION blend = { AC_SRC_OVER, 0, 255, 0 };
    char buffer[FIELD_OFFSET( BITMAPINFO, bmiColors[256] )];
    BITMAPINFO *bmi = (BITMAPINFO *)buffer;
    struct window_surface *surface = NULL;
    struct lz_window *w;
    void *src_bits, *dst_bits;
    RECT rect, src_rect;
    HBITMAP dib = 0;
    HDC hdc = 0;
    BOOL ret = FALSE;
    WND *win;

    if (!is_top_level( hwnd )) return TRUE;
    rect = *window_rect;
    OffsetRect( &rect, -window_rect->left, -window_rect->top );
    if (rect.right < 1 || rect.bottom < 1) return TRUE;

    RtlEnterCriticalSection( &win_lock );
    if (!(w = find_window( hwnd, TRUE ))) goto unlock;
    if (!w->layered || !EqualRect( &w->layered->rect, &rect ))
    {
        struct window_surface *s = NULL;
        /* the surface the window has now, if it is ours and the right size: what is shown */
        if ((win = get_win_ptr( hwnd )) && win != WND_OTHER_PROCESS && win != WND_DESKTOP)
        {
            if (win->surface && win->surface->funcs == &lz_surface_funcs && EqualRect( &win->surface->rect, &rect ))
                window_surface_add_ref( (s = win->surface) );
            release_win_ptr( win );
        }
        if (!s) s = create_surface( hwnd, &rect );
        if (w->layered) window_surface_release( w->layered );
        w->layered = s;
    }
    if ((surface = w->layered)) window_surface_add_ref( surface );
unlock:
    RtlLeaveCriticalSection( &win_lock );
    if (!surface) return FALSE;
    if (!info->hdcSrc)
    {
        window_surface_release( surface );
        return TRUE;
    }

    dst_bits = surface->funcs->get_info( surface, bmi );
    if (!(dib = NtGdiCreateDIBSection( info->hdcDst, NULL, 0, bmi, DIB_RGB_COLORS, 0, 0, 0, &src_bits ))) goto done;
    if (!(hdc = NtGdiCreateCompatibleDC( 0 ))) goto done;
    NtGdiSelectBitmap( hdc, dib );

    surface->funcs->lock( surface );
    memcpy( src_bits, dst_bits, bmi->bmiHeader.biSizeImage );
    if (info->prcDirty) intersect_rect( &rect, &rect, info->prcDirty );
    {
        int x, y, width = bmi->bmiHeader.biWidth;
        for (y = max( rect.top, 0 ); y < rect.bottom; y++)
            for (x = max( rect.left, 0 ); x < rect.right && x < width; x++)
                ((UINT *)src_bits)[y * width + x] = 0x00f3f3f3;
    }
    src_rect = rect;
    if (info->pptSrc) OffsetRect( &src_rect, info->pptSrc->x, info->pptSrc->y );
    NtGdiTransformPoints( info->hdcSrc, (POINT *)&src_rect, (POINT *)&src_rect, 2, NtGdiDPtoLP );
    if (info->dwFlags & ULW_ALPHA) blend = *info->pblend;
    ret = NtGdiAlphaBlend( hdc, rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top,
                           info->hdcSrc, src_rect.left, src_rect.top,
                           src_rect.right - src_rect.left, src_rect.bottom - src_rect.top,
                           *(DWORD *)&blend, 0 );
    if (ret)
    {
        memcpy( dst_bits, src_bits, bmi->bmiHeader.biSizeImage );
        add_bounds_rect( surface->funcs->get_bounds( surface ), &rect );
    }
    surface->funcs->unlock( surface );
    surface->funcs->flush( surface );

done:
    window_surface_release( surface );
    if (hdc) NtGdiDeleteObjectApp( hdc );
    if (dib) NtGdiDeleteObjectApp( dib );
    return ret;
}


static BOOL lz_UpdateDisplayDevices( const struct gdi_device_manager *manager, BOOL force, void *param )
{
    static const struct gdi_gpu gpu;
    static const struct gdi_adapter adapter =
    {
        .state_flags = DISPLAY_DEVICE_ATTACHED_TO_DESKTOP | DISPLAY_DEVICE_PRIMARY_DEVICE | DISPLAY_DEVICE_VGA_COMPATIBLE,
    };
    struct gdi_monitor monitor = { .state_flags = DISPLAY_DEVICE_ACTIVE | DISPLAY_DEVICE_ATTACHED };
    DEVMODEW mode = { .dmFields = DM_DISPLAYORIENTATION | DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL |
                                  DM_DISPLAYFLAGS | DM_DISPLAYFREQUENCY | DM_POSITION,
                      .dmBitsPerPel = 32, .dmDisplayFrequency = 60 };

    if (!force) return TRUE;
    read_screen();
    SetRect( &monitor.rc_monitor, 0, 0, screen_w, screen_h );
    monitor.rc_work = monitor.rc_monitor;
    mode.dmPelsWidth = screen_w;
    mode.dmPelsHeight = screen_h;
    manager->add_gpu( &gpu, param );
    manager->add_adapter( &adapter, param );
    manager->add_monitor( &monitor, param );
    manager->add_mode( &mode, TRUE, param );
    return TRUE;
}

static BOOL lz_GetCurrentDisplaySettings( LPCWSTR name, BOOL is_primary, LPDEVMODEW devmode )
{
    read_screen();
    devmode->dmDisplayFlags = 0;
    devmode->dmPosition.x = devmode->dmPosition.y = 0;
    devmode->dmDisplayOrientation = 0;
    devmode->dmDisplayFixedOutput = 0;
    devmode->dmPelsWidth = screen_w;
    devmode->dmPelsHeight = screen_h;
    devmode->dmBitsPerPel = 32;
    devmode->dmDisplayFrequency = 60;
    devmode->dmFields = DM_POSITION | DM_DISPLAYORIENTATION | DM_PELSWIDTH | DM_PELSHEIGHT |
                        DM_BITSPERPEL | DM_DISPLAYFLAGS | DM_DISPLAYFREQUENCY;
    return TRUE;
}

static INT lz_GetDisplayDepth( LPCWSTR name, BOOL is_primary ) { return 32; }

static BOOL lz_ProcessEvents( DWORD mask ) { return FALSE; }   /* the input thread does it */

/* ---- Input from the desktop --------------------------------------------------------------- */

enum { EV_DOWN = 1, EV_MOVE, EV_UP, EV_KEYDOWN, EV_KEYUP, EV_CHAR, EV_CLOSE, EV_SIZE, EV_FOCUS, EV_WHEEL };

struct gui_event { UINT kind, pad; ULONG_PTR id; INT x, y; UINT key, ch; };

static void send_mouse( HWND hwnd, int x, int y, DWORD flags, DWORD data )
{
    INPUT in = { .type = INPUT_MOUSE };
    in.mi.dx = x;   /* drivers give screen pixels (only SendInput scales 0..65535) */
    in.mi.dy = y;
    in.mi.mouseData = data;
    in.mi.dwFlags = flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE;
    __wine_send_input( hwnd, &in, NULL );
}

static void send_key( HWND hwnd, WORD vk, WORD scan, DWORD flags )
{
    INPUT in = { .type = INPUT_KEYBOARD };
    in.ki.wVk = vk;
    in.ki.wScan = scan;
    in.ki.dwFlags = flags;
    __wine_send_input( hwnd, &in, NULL );
}

/* Keys that make characters come as the characters themselves (VK_PACKET), so
 * capitals and symbols come out right; other keys come as virtual keys. So do all
 * keys with Ctrl (bit 0 of mods), which the desktop presses and lets go as a key. */
static BOOL key_makes_char( UINT vk, UINT mods )
{
    return !(mods & 1) && ((vk >= 'A' && vk <= 'Z') || (vk >= '0' && vk <= '9') || vk == ' ');
}

/* Wine's plain text boxes don't know two of Windows' keys: Ctrl+A selects all, and
 * Ctrl+Backspace removes what is selected, else the word before the caret. TRUE: done. */
static BOOL edit_box_key( HWND hwnd, UINT vk, UINT mods )
{
    GUITHREADINFO info = { .cbSize = sizeof(info) };
    WCHAR buffer[8];
    UNICODE_STRING name = { .Buffer = buffer, .MaximumLength = sizeof(buffer) };
    static const WCHAR edit[] = { 'e','d','i','t' };
    LRESULT sel;
    int i;

    if (mods != 1 || (vk != 'A' && vk != VK_BACK)) return FALSE;
    if (!NtUserGetGUIThreadInfo( NtUserGetWindowThread( hwnd, NULL ), &info ) || !info.hwndFocus) return FALSE;
    if (NtUserGetClassName( info.hwndFocus, TRUE, &name ) != 4) return FALSE;
    for (i = 0; i < 4; i++) if ((buffer[i] | 0x20) != edit[i]) return FALSE;
    if (vk == 'A')
    {
        NtUserPostMessage( info.hwndFocus, EM_SETSEL, 0, -1 );
        return TRUE;
    }
    sel = send_message_timeout( info.hwndFocus, EM_GETSEL, 0, 0, SMTO_ABORTIFHUNG, 300, FALSE );
    if (LOWORD(sel) == HIWORD(sel))
    {
        send_key( hwnd, VK_SHIFT, 0, 0 );
        send_key( hwnd, VK_LEFT, 0, 0 );
        send_key( hwnd, VK_LEFT, 0, KEYEVENTF_KEYUP );
        send_key( hwnd, VK_SHIFT, 0, KEYEVENTF_KEYUP );
    }
    send_key( hwnd, VK_CONTROL, 0, KEYEVENTF_KEYUP );
    send_key( hwnd, VK_BACK, 0, 0 );
    send_key( hwnd, VK_BACK, 0, KEYEVENTF_KEYUP );
    return TRUE;
}

static char *put_int( char *to, INT v )
{
    char digits[12];
    int n = 0;
    UINT u = v < 0 ? -(UINT)v : v;

    if (v < 0) *to++ = '-';
    do digits[n++] = '0' + u % 10; while (u /= 10);
    while (n) *to++ = digits[--n];
    *to++ = ' ';
    return to;
}

/* Something was typed: tell the desktop where the caret is and what stands before it in its
 * line, for its suggested words (src/wordbar.rs). Only in Windows' own text boxes, and never
 * in one for a password or a number. */
static void tell_typed( HWND hwnd, ULONG_PTR gui, const RECT *rect )
{
    enum { ROOM = 1000 };
    static WCHAR line[ROOM];   /* (the input thread's only) */
    static char out[4 * ROOM];
    GUITHREADINFO info = { .cbSize = sizeof(info) };
    WCHAR buffer[16];
    UNICODE_STRING name = { .Buffer = buffer, .MaximumLength = sizeof(buffer) };
    static const WCHAR edit[] = { 'e','d','i','t' }, rich[] = { 'r','i','c','h','e','d','i','t' };
    char *p = out;
    HWND box;
    DWORD style;
    LRESULT sel, start;
    POINT at;
    int i, len, n;
    BOOL many;

    if (!NtUserGetGUIThreadInfo( NtUserGetWindowThread( hwnd, NULL ), &info ) || !(box = info.hwndFocus)) return;
    len = NtUserGetClassName( box, TRUE, &name );
    if (len != 4 && len < 8) return;
    for (i = 0; i < (len == 4 ? 4 : 8); i++) if ((buffer[i] | 0x20) != (len == 4 ? edit : rich)[i]) return;
    style = NtUserGetWindowLongW( box, GWL_STYLE );
    if (style & (ES_PASSWORD | ES_READONLY | ES_NUMBER)) return;
#define ASK( msg, w, l ) send_message_timeout( box, msg, w, l, SMTO_ABORTIFHUNG, 300, FALSE )
    if (ASK( EM_GETPASSWORDCHAR, 0, 0 )) return;
    many = (style & ES_MULTILINE) != 0;
    sel = ASK( EM_GETSEL, 0, 0 );
    start = many ? ASK( EM_LINEINDEX, -1, 0 ) : 0;
    if (LOWORD(sel) != HIWORD(sel) || LOWORD(sel) == 0xffff || start < 0 || start > LOWORD(sel)) return;
    n = LOWORD(sel) - start;
    line[0] = ROOM - 1;
    len = ASK( EM_GETLINE, many ? ASK( EM_LINEFROMCHAR, -1, 0 ) : 0, (LPARAM)line );
    if (n > len || len >= ROOM) return;
    at.x = info.rcCaret.left;
    at.y = info.rcCaret.top;
    if (!info.hwndCaret || !NtUserClientToScreen( info.hwndCaret, &at )) return;

    p = put_int( p, (INT)gui );
    p = put_int( p, at.x - rect->left );
    p = put_int( p, at.y - rect->top );
    p = put_int( p, info.rcCaret.bottom - info.rcCaret.top );
    p = put_int( p, !many );
    p = put_int( p, many );
    p = put_int( p, 0 );
    p[-1] = '\t';
    /* (Suggestions are plain letters; anything else only has to be no letter.) */
    for (i = n > 300 ? n - 300 : 0; i < n; i++) *p++ = line[i] >= ' ' && line[i] < 0x7f ? (char)line[i] : line[i] < ' ' ? ' ' : '#';
    *p++ = '\t';
    if (n < len && line[n] >= ' ' && line[n] < 0x7f) *p++ = (char)line[n];
    lzgui( GUI_WORDS, 4, (ULONG_PTR)out, p - out );
#undef ASK
}

extern int lz_trace;

/* The window a pointer event at screen point (x, y) is for: a shown pop-up of ours
 * under the point (Chromium's bubbles get their clicks themselves; Wine would hand
 * them to the window named, the main one), else `hwnd`. A press keeps its window
 * until the release. */
static HWND pressed_on;
static HWND pointer_target( HWND hwnd, int x, int y, BOOL down, BOOL up )
{
    HWND ret = hwnd;
    POINT pt = { x, y };
    int i;
    if (pressed_on && !down)
    {
        ret = pressed_on;
        if (up) pressed_on = 0;
        return ret;
    }
    RtlEnterCriticalSection( &win_lock );
    for (i = 0; i < MAX_WINDOWS; i++)
    {
        struct lz_window *o = &windows[i];
        if (!o->hwnd || o->hwnd == hwnd || !o->shown || !o->gui) continue;
        if (!PtInRect( &o->rect, pt )) continue;
        if ((NtUserGetWindowLongW( o->hwnd, GWL_STYLE ) & WS_CAPTION) == WS_CAPTION) continue;
        ret = o->hwnd;
    }
    RtlLeaveCriticalSection( &win_lock );
    if (down) pressed_on = ret;
    return ret;
}

static DWORD WINAPI input_thread( void *arg )
{
    struct gui_event e;
    ULONG_PTR typed = 0;   /* the window typed in since the desktop was told */

    for (;;)
    {
        struct lz_window *w;
        HWND hwnd;
        RECT rect, frame;

        /* (The program needs a moment to put a letter in its text.) */
        BOOL quiet = !lzgui( GUI_EVENT, (ULONG_PTR)&e, typed ? 40 : 0xFFFFFFFF, 0 );
        if (quiet)
        {
            if (!typed) continue;
            e.id = typed;
            typed = 0;
        }
        RtlEnterCriticalSection( &win_lock );
        w = window_of_gui( e.id );
        hwnd = w ? w->hwnd : 0;
        if (w) { rect = w->rect; frame = w->frame; }
        RtlLeaveCriticalSection( &win_lock );
        if (!hwnd) continue;
        if (quiet)
        {
            tell_typed( hwnd, e.id, &rect );
            continue;
        }
        if (e.kind == EV_CHAR && (e.ch >= 0x20 || e.ch == 8)) typed = e.id;

        switch (e.kind)
        {
        case EV_DOWN: send_mouse( pointer_target( hwnd, rect.left + e.x, rect.top + e.y, TRUE, FALSE ), rect.left + e.x, rect.top + e.y, MOUSEEVENTF_LEFTDOWN, 0 ); break;
        case EV_MOVE: send_mouse( pointer_target( hwnd, rect.left + e.x, rect.top + e.y, FALSE, FALSE ), rect.left + e.x, rect.top + e.y, 0, 0 ); break;
        case EV_UP:   send_mouse( pointer_target( hwnd, rect.left + e.x, rect.top + e.y, FALSE, TRUE ), rect.left + e.x, rect.top + e.y, MOUSEEVENTF_LEFTUP, 0 ); break;
        case EV_WHEEL:
            if (e.ch & 1) send_key( hwnd, VK_CONTROL, 0, 0 );
            send_mouse( hwnd, rect.left + e.x, rect.top + e.y, MOUSEEVENTF_WHEEL, (INT)e.key * WHEEL_DELTA );
            if (e.ch & 1) send_key( hwnd, VK_CONTROL, 0, KEYEVENTF_KEYUP );
            break;
        case EV_KEYDOWN:
            if (!key_makes_char( e.key, e.x ) && !edit_box_key( hwnd, e.key, e.x )) send_key( hwnd, e.key, 0, 0 );
            break;
        case EV_KEYUP:   if (!key_makes_char( e.key, e.x )) send_key( hwnd, e.key, 0, KEYEVENTF_KEYUP ); break;
        case EV_CHAR:
            if (e.ch >= 0x20 && e.ch != 0x7f)
            {
                send_key( hwnd, 0, e.ch, KEYEVENTF_UNICODE );
                send_key( hwnd, 0, e.ch, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP );
            }
            break;
        case EV_CLOSE: NtUserPostMessage( hwnd, WM_SYSCOMMAND, SC_CLOSE, 0 ); break;
        case EV_SIZE:
            /* (key, ch: where the desktop shows it, so Wine's screen matches ours and
             * menus open where they fit) */
            NtUserSetWindowPos( hwnd, 0, (INT)e.key - frame.left, (INT)e.ch - frame.top,
                                e.x + frame.left + frame.right, e.y + frame.top + frame.bottom, SWP_NOZORDER | SWP_NOACTIVATE );
            break;
        case EV_FOCUS:
            if (e.x) NtUserSetForegroundWindow( hwnd );
            break;
        }
    }
    return 0;
}

static void start_input_thread(void)
{
    static LONG started;
    if (InterlockedCompareExchange( &started, 1, 0 )) return;
    CloseHandle( CreateThread( NULL, 0, input_thread, NULL, 0, NULL ) );
}

/* ---- Registration ------------------------------------------------------------------------- */

/* Explorer normally sizes and shows the desktop window; there is no explorer here.
 * Until it covers the screen, Wine finds no window under a click. */
static void lz_SetDesktopWindow( HWND hwnd )
{
    /* (NtUserSetWindowPos refuses the desktop window; explorer sizes it when it
     * creates it. Tell the window server directly.) */
    SERVER_START_REQ( set_window_pos )
    {
        req->handle = wine_server_user_handle( hwnd );
        req->swp_flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        req->window.right = req->client.right = screen_w;
        req->window.bottom = req->client.bottom = screen_h;
        wine_server_call( req );
    }
    SERVER_END_REQ;
}

static const struct user_driver_funcs lz_driver =
{
    .pCreateWindow = lz_CreateWindow,
    .pDestroyWindow = lz_DestroyWindow,
    .pSetWindowText = lz_SetWindowText,
    .pSetDesktopWindow = lz_SetDesktopWindow,
    .pWindowPosChanging = lz_WindowPosChanging,
    .pWindowPosChanged = lz_WindowPosChanged,
    .pUpdateLayeredWindow = lz_UpdateLayeredWindow,
    .pUpdateDisplayDevices = lz_UpdateDisplayDevices,
    .pGetCurrentDisplaySettings = lz_GetCurrentDisplaySettings,
    .pGetDisplayDepth = lz_GetDisplayDepth,
    .pProcessEvents = lz_ProcessEvents,
};

extern void lz_register_server( void );

/* In a 32-bit program (WoW64) the 64-bit ntdll never runs its locale_init:
 * Wine's loader hands over to wow64.dll first. Our win32u is that 64-bit half's
 * only user of ntdll's case tables, so set them up here (ANSI and OEM stay UTF-8,
 * as on Wine's Unix side). */
static void wow64_nls_init( void )
{
    static USHORT utf8[2] = { 0, 65001 /* CP_UTF8 */ };
    NLSTABLEINFO info;
    void *case_ptr = NULL;
    SIZE_T size;

    if (!NtCurrentTeb()->WowTebOffset) return;
    if (NtGetNlsSectionPtr( 10, 0, NULL, &case_ptr, &size ) || !case_ptr) return;
    RtlInitNlsTables( utf8, utf8, case_ptr, &info );
    RtlResetRtlTranslations( &info );
}

BOOL WINAPI DllMain( HINSTANCE inst, DWORD reason, void *reserved )
{
    if (reason == DLL_PROCESS_ATTACH)
    {
        wow64_nls_init();
        RtlInitializeCriticalSection( &win_lock );
        read_screen();
        lz_register_server();
        __wine_set_user_driver( &lz_driver, WINE_GDI_DRIVER_VERSION );
    }
    return TRUE;
}
