/*
 * Zarus OS glue for Wine's win32u running as an ordinary user-mode DLL.
 *
 * In Wine, win32u's real code is a Unix library reached through system calls.
 * On Zarus OS the same code is built as a Windows DLL (win32u.dll) that runs
 * inside the program, in its sandbox. This file supplies what Wine's ntdll.so
 * would: the current TEB, calls back into user32 (KeUserModeCallback), small
 * string helpers and the wineserver call, which goes to the window server part
 * built into the same DLL (server_glue.c).
 *
 * Copyright 2026 Zarus OS authors. Licensed under the GNU LGPL 2.1 or later,
 * like the Wine code it is built with (see COPYING.LIB).
 */
#include <stdarg.h>
#include <string.h>
#include <stdlib.h>
#include <stdio.h>
#include "ntstatus.h"
#define WIN32_NO_STATUS
#include "windef.h"
#include "winbase.h"
#include "winternl.h"
#include "wine/unixlib.h"
#include "wine/server.h"

struct _TEB * WINAPI NtCurrentTeb(void)
{
    struct _TEB *teb;
    __asm__ ( "movq %%gs:0x30,%0" : "=r" (teb) );
    return teb;
}

/* ---- Calls back into user32 -------------------------------------------------------------- */

/* user32's callbacks end with ntdll's NtCallbackReturn (a system call). The
 * kernel sends that system call back here, to callback_landing, on the same
 * stack; it then jumps back into KeUserModeCallback. */
struct callback_frame
{
    void *jmp[5];                   /* __builtin_setjmp buffer */
    struct callback_frame *prev;
    void *ret_ptr;
    ULONG ret_len;
    NTSTATUS status;
};

static DWORD frame_slot = TLS_OUT_OF_INDEXES;

#define LZ_SET_CALLBACK_LANDING 0xFFFF0003u
#define LZ_SET_SERVER_ENTRY 0xFFFF0004u
#define LZ_SET_SERVER_ENTRY32 0xFFFF0005u
#define LZ_SET_UNIX_HALVES 0xFFFF0006u

static void lz_syscall1( unsigned int number, ULONG_PTR arg )
{
    register ULONG_PTR r10 __asm__("r10") = arg;
    unsigned int eax = number;
    __asm__ volatile ( "int $0x2e" : "+a" (eax), "+r" (r10) : : "rcx", "rdx", "r8", "r9", "r11", "memory" );
}

/* user32 also makes a few server requests itself, through ntdll's
 * wine_server_call (a call to ntdll's Linux half): the kernel sends those
 * to our in-process window server. Called once from DllMain. */
/* The same request from a 32-bit user32 (WoW64): its __server_request_info has 32-bit
 * pointers (Wine's wow64_wine_server_call). */
struct lz_server_request_info32
{
    union { union generic_request req; union generic_reply reply; } u;
    unsigned int data_count;
    ULONG reply_data;
    struct { ULONG ptr; data_size_t size; } data[__SERVER_MAX_DATA];
};

static unsigned int CDECL wine_server_call32( void *args )
{
    extern unsigned int CDECL wine_server_call( void *req_ptr );
    struct lz_server_request_info32 *req32 = args;
    struct __server_request_info req;
    unsigned int i, status;

    req.u.req = req32->u.req;
    req.data_count = req32->data_count;
    for (i = 0; i < req.data_count && i < __SERVER_MAX_DATA; i++)
    {
        req.data[i].ptr = ULongToPtr( req32->data[i].ptr );
        req.data[i].size = req32->data[i].size;
    }
    req.reply_data = ULongToPtr( req32->reply_data );
    status = wine_server_call( &req );
    req32->u.reply = req.u.reply;
    return status;
}

/* The Linux halves of other Wine DLLs that live in this DLL (the kernel sends their
 * __wine_unix_call()s here). dll: 1 = dwrite.dll (dlls/dwrite/freetype.c). */
typedef NTSTATUS (*lz_unixlib_entry)( void *args );
extern const lz_unixlib_entry dwrite_unix_funcs[];
#define DWRITE_UNIX_FUNCS 10

static NTSTATUS CDECL lz_unix_half( ULONG dll, ULONG code, void *args )
{
    if (dll == 1 && code < DWRITE_UNIX_FUNCS) return dwrite_unix_funcs[code]( args );
    return STATUS_NOT_IMPLEMENTED;
}

void lz_register_server( void )
{
    extern unsigned int CDECL wine_server_call( void *req_ptr );
    lz_syscall1( LZ_SET_SERVER_ENTRY, (ULONG_PTR)wine_server_call );
    lz_syscall1( LZ_SET_SERVER_ENTRY32, (ULONG_PTR)wine_server_call32 );
    lz_syscall1( LZ_SET_UNIX_HALVES, (ULONG_PTR)lz_unix_half );
}

/* The data a callback returns lives on its stack, which later calls reuse:
 * callback_landing keeps a copy (a few per thread, for nested callbacks). */
static void *keep_reply( const void *ptr, ULONG len )
{
    static __thread void *ring[16];
    static __thread unsigned int next;
    void *copy;
    if (!ptr || !len) return NULL;
    free( ring[next % 16] );
    copy = ring[next++ % 16] = malloc( len );
    if (copy) memcpy( copy, ptr, len );
    return copy;
}

void __attribute__((noreturn)) WINAPI callback_landing( void *ret_ptr, ULONG ret_len, NTSTATUS status )
{
    struct callback_frame *frame = TlsGetValue( frame_slot );
    if (!frame) RtlExitUserThread( status );   /* nothing to return to */
    /* Copy the reply now: it sits on the callback's stack, above us, which
     * KeUserModeCallback's own calls reuse once the longjmp lands there. */
    frame->ret_ptr = keep_reply( ret_ptr, ret_len );
    frame->ret_len = frame->ret_ptr ? ret_len : 0;
    frame->status = status;
    __builtin_longjmp( frame->jmp, 1 );
}

NTSTATUS KeUserModeCallback( ULONG id, const void *args, ULONG len, void **ret_ptr, ULONG *ret_len )
{
    typedef NTSTATUS (WINAPI *callback)( void *, ULONG );
    callback *table = NtCurrentTeb()->Peb->KernelCallbackTable;
    struct callback_frame frame;
    void *copy = NULL;

    if (frame_slot == TLS_OUT_OF_INDEXES)
    {
        frame_slot = TlsAlloc();
        lz_syscall1( LZ_SET_CALLBACK_LANDING, (ULONG_PTR)callback_landing );
    }
    if (!table) return STATUS_NOT_SUPPORTED;
    {
        extern int lz_trace_on(void);
        if (lz_trace_on())
        {
            char text[64];
            const ULONG_PTR *a = args;
            if (id == 3 && len >= 40)
                snprintf( text, sizeof(text), "[cb 3 hwnd %lx msg %04x wp %lx lp %lx]\n", (unsigned long)a[1], (unsigned)a[2], (unsigned long)a[3], (unsigned long)a[4] );
            else
                snprintf( text, sizeof(text), "[cb %u tid %x]\n", (unsigned)id, (unsigned)GetCurrentThreadId() );
            __wine_dbg_output( text );
        }
    }
    if (len)
    {
        copy = __builtin_alloca( (len + 15) & ~15 );
        memcpy( copy, args, len );
    }
    frame.prev = TlsGetValue( frame_slot );
    frame.ret_ptr = NULL;
    frame.ret_len = 0;
    if (!__builtin_setjmp( frame.jmp ))
    {
        TlsSetValue( frame_slot, &frame );
        frame.status = table[id]( copy, len );
    }
    /* Back here either by a plain return or through callback_landing. */
    TlsSetValue( frame_slot, frame.prev );
    if (ret_ptr) *ret_ptr = frame.ret_ptr;
    if (ret_len) *ret_len = frame.ret_len;
    return frame.status;
}

/* ---- Exceptions inside __TRY: not caught here (no Unix signal handler) ---------------------- */

int __attribute__((__nothrow__,__returns_twice__)) __wine_setjmpex( __wine_jmp_buf *buf, EXCEPTION_REGISTRATION_RECORD *frame )
{
    return 0;
}

void ntdll_set_exception_jmp_buf( __wine_jmp_buf *jmp ) { }

/* ---- Strings and paths -------------------------------------------------------------------- */

int ntdll_wcsicmp( const WCHAR *a, const WCHAR *b )
{
    for (;;)
    {
        WCHAR x = RtlUpcaseUnicodeChar( *a++ ), y = RtlUpcaseUnicodeChar( *b++ );
        if (x != y || !x) return x - y;
    }
}

int ntdll_wcsnicmp( const WCHAR *a, const WCHAR *b, int n )
{
    for (; n > 0; n--)
    {
        WCHAR x = RtlUpcaseUnicodeChar( *a++ ), y = RtlUpcaseUnicodeChar( *b++ );
        if (x != y || !x) return x - y;
    }
    return 0;
}

int ntdll_wcstoumbs( const WCHAR *src, DWORD srclen, char *dst, DWORD dstlen, BOOL strict )
{
    DWORD len = 0;
    RtlUnicodeToUTF8N( dst, dstlen, &len, src, srclen * sizeof(WCHAR) );
    return len;
}

/* Wine's data folder: only win32u's font scan uses it, as <data>\fonts. Our
 * C:\windows\fonts already is \ZARUS\WINE\fonts; a data folder whose fonts
 * folder is that same one made every font load twice at start-up. */
const char *ntdll_get_data_dir(void) { return "C:\\windows\\system32\\winedata"; }
const char *ntdll_get_build_dir(void) { return NULL; }

/* Zarus OS has no Unix names: win32u's "Unix" paths are plain Windows paths, so
 * converting just adds or drops the \??\ prefix. *size counts WCHARs with the NUL. */
NTSTATUS WINAPI wine_unix_to_nt_file_name( const char *name, WCHAR *buffer, ULONG *size )
{
    static const char prefix[] = "\\??\\";
    ULONG need = strlen( prefix ) + strlen( name ) + 1, i, n = 0;

    if (*size < need) { *size = need; return STATUS_BUFFER_TOO_SMALL; }
    for (i = 0; prefix[i]; i++) buffer[n++] = prefix[i];
    for (i = 0; name[i]; i++) buffer[n++] = name[i] == '/' ? '\\' : (unsigned char)name[i];
    buffer[n++] = 0;
    *size = n;
    return STATUS_SUCCESS;
}

NTSTATUS WINAPI wine_nt_to_unix_file_name( const OBJECT_ATTRIBUTES *attr, char *nameA, ULONG *size,
                                           UINT disposition )
{
    const UNICODE_STRING *us = attr->ObjectName;
    const WCHAR *src = us->Buffer;
    ULONG len = us->Length / sizeof(WCHAR), i, need;

    if (len >= 4 && src[0] == '\\' && src[1] == '?' && src[2] == '?' && src[3] == '\\') { src += 4; len -= 4; }
    need = len * 3 + 1;
    if (*size < need) { *size = need; return STATUS_BUFFER_TOO_SMALL; }
    RtlUnicodeToUTF8N( nameA, *size - 1, &i, src, len * sizeof(WCHAR) );
    nameA[i] = 0;
    *size = i + 1;
    return STATUS_SUCCESS;
}

/* ---- Things Zarus OS doesn't have yet ---------------------------------------------------- */

const unsigned short vertical_orientation_table[256];   /* all upright */


struct osmesa_funcs;
const struct osmesa_funcs *init_opengl_lib(void) { return NULL; }           /* OpenGL: later */

BOOLEAN KeAddSystemServiceTable( ULONG_PTR *funcs, ULONG_PTR *counters, ULONG limit, BYTE *arguments, ULONG index )
{
    return TRUE;
}

/* syscall.c's: zero bits for allocations (only set for 32-bit programs). */
ULONG_PTR zero_bits = 0;
