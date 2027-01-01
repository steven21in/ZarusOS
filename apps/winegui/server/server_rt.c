/*
 * Zarus OS: the window-server part of Wine's wineserver, inside the program.
 *
 * Wine's win32u asks wineserver (a separate Unix process) for windows, classes,
 * message queues, hooks, atoms and window stations. Here Wine's own server code
 * for those (server/window.c, queue.c, class.c, hook.c, winstation.c, atom.c,
 * user.c, clipboard.c, region.c, object.c) is built into our win32u.dll, and
 * this file is the rest of the server it needs: requests, handles, threads,
 * the process, timeouts, and waits.
 *
 * Waits: a program waits for its message queue with the kernel
 * (NtWaitForMultipleObjects), so the queue handle it gets is a real kernel event
 * that mirrors the queue's signalled state, brought up to date after every
 * request and timer.
 *
 * One program for now: every thread belongs to the one process object.
 *
 * Copyright 2026 Zarus OS authors. GNU LGPL 2.1 or later, like Wine.
 */
#include "config.h"
#include <assert.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "ntstatus.h"
#define WIN32_NO_STATUS
#include "windef.h"
#include "winbase.h"
#include "winternl.h"
#include "object.h"
#include "handle.h"
#include "file.h"
#include "thread.h"
#include "process.h"
#include "request.h"
#include "user.h"
#include "security.h"
#include "unicode.h"
#include "wine/server.h"

/* ---- Globals the server code expects ------------------------------------------------------ */

struct thread *current = NULL;
unsigned int global_error = 0;
int debug_level = 0;
timeout_t current_time;
timeout_t monotonic_time;

static RTL_CRITICAL_SECTION server_lock;
static struct process *the_process;

struct _TEB * WINAPI NtCurrentTeb(void);
extern int __cdecl __wine_dbg_output( const char *str );

#define KUSER 0x7ffe0000
static timeout_t read_ksystem_time( unsigned int offset )
{
    volatile ULONG *p = (volatile ULONG *)(ULONG_PTR)(KUSER + offset);
    ULONG low, high;
    do { high = p[1]; low = p[0]; } while (high != p[2]);
    return ((timeout_t)high << 32) | low;
}

timeout_t monotonic_counter(void) { return read_ksystem_time( 0x08 ); }   /* InterruptTime */

void set_current_time(void)
{
    current_time = read_ksystem_time( 0x14 );                              /* SystemTime */
    monotonic_time = monotonic_counter();
}

/* ---- Threads and the process -------------------------------------------------------------- */

struct thread_wait { struct thread *thread; };

static void thread_dump( struct object *obj, int verbose ) { }
static void process_dump( struct object *obj, int verbose ) { }

static const struct object_ops thread_ops =
{
    sizeof(struct thread), &no_type, thread_dump, no_add_queue, NULL, NULL, NULL, no_signal,
    no_get_fd, default_map_access, default_get_sd, default_set_sd, no_get_full_name,
    no_lookup_name, no_link_name, NULL, no_open_file, no_kernel_obj_list, no_close_handle, NULL
};

static const struct object_ops process_ops =
{
    sizeof(struct process), &no_type, process_dump, no_add_queue, NULL, NULL, NULL, no_signal,
    no_get_fd, default_map_access, default_get_sd, default_set_sd, no_get_full_name,
    no_lookup_name, no_link_name, NULL, no_open_file, no_kernel_obj_list, no_close_handle, NULL
};

static struct list thread_list = LIST_INIT( thread_list );

static struct process *get_the_process(void)
{
    if (!the_process)
    {
        struct process *p = alloc_object( &process_ops );
        size_t hdr = sizeof(p->obj);
        memset( (char *)p + hdr, 0, sizeof(*p) - hdr );
        p->id = (process_id_t)(ULONG_PTR)NtCurrentTeb()->ClientId.UniqueProcess;
        list_init( &p->thread_list );
        list_init( &p->classes );
        list_init( &p->asyncs );
        list_init( &p->locks );
        list_init( &p->views );
        list_init( &p->kernel_object );
        p->running_threads = 1;
        p->machine = IMAGE_FILE_MACHINE_AMD64;
        the_process = p;
    }
    return the_process;
}

static struct thread *thread_for_id( thread_id_t id )
{
    struct thread *t;
    LIST_FOR_EACH_ENTRY( t, &thread_list, struct thread, entry )
        if (t->id == id) return t;
    return NULL;
}

/* The calling thread's server thread object, made on its first request. */
static struct thread *calling_thread(void)
{
    thread_id_t id = (thread_id_t)(ULONG_PTR)NtCurrentTeb()->ClientId.UniqueThread;
    struct thread *t = thread_for_id( id );
    if (t) return t;
    t = alloc_object( &thread_ops );
    {
        size_t hdr = sizeof(t->obj);
        memset( (char *)t + hdr, 0, sizeof(*t) - hdr );
    }
    t->id = id;
    t->process = get_the_process();
    t->teb = (client_ptr_t)(ULONG_PTR)NtCurrentTeb();
    t->state = RUNNING;
    t->desktop = t->process->desktop;
    list_init( &t->mutex_list );
    list_init( &t->system_apc );
    list_init( &t->user_apc );
    list_init( &t->kernel_object );
    list_add_tail( &thread_list, &t->entry );
    list_add_tail( &t->process->thread_list, &t->proc_entry );
    return t;
}

struct thread *get_thread_from_id( thread_id_t id )
{
    struct thread *t = thread_for_id( id );
    if (t) grab_object( t );
    else set_error( STATUS_INVALID_CID );
    return t;
}

struct thread *get_wait_queue_thread( struct wait_queue_entry *entry ) { return entry->wait->thread; }

struct process *get_process_from_id( process_id_t id )
{
    struct process *p = get_the_process();
    if (id == p->id) return (struct process *)grab_object( p );
    set_error( STATUS_INVALID_CID );
    return NULL;
}

struct process *get_process_from_handle( obj_handle_t handle, unsigned int access )
{
    return (struct process *)grab_object( get_the_process() );
}

void enum_processes( int (*cb)(struct process *, void *), void *user )
{
    cb( get_the_process(), user );
}

/* ---- Handles ------------------------------------------------------------------------------ */

/* Server-only handles are numbered from here; waitable ones are kernel event handles. */
#define HANDLE_BASE 0x40000000
#define MAX_HANDLES 65536

struct handle_entry { struct object *obj; unsigned int access; };
static struct handle_entry *handles;
static unsigned int handle_count;

struct mirror { obj_handle_t handle; struct object *obj; int state; };
static struct mirror *mirrors;
static unsigned int mirror_count, mirror_cap;

static int is_waitable( struct object *obj )
{
    return obj->ops->signaled != NULL && obj->ops->add_queue != no_add_queue;
}

obj_handle_t alloc_handle_no_access_check( struct process *process, void *ptr, unsigned int access, unsigned int attr )
{
    struct object *obj = ptr;
    unsigned int i;

    if (is_waitable( obj ) && (access & SYNCHRONIZE))
    {
        HANDLE ev;
        if (NtCreateEvent( &ev, EVENT_ALL_ACCESS, NULL, NotificationEvent, FALSE )) return 0;
        if (mirror_count == mirror_cap)
        {
            mirror_cap = mirror_cap ? mirror_cap * 2 : 16;
            mirrors = realloc( mirrors, mirror_cap * sizeof(*mirrors) );
        }
        mirrors[mirror_count].handle = (obj_handle_t)(ULONG_PTR)ev;
        mirrors[mirror_count].obj = grab_object( obj );
        mirrors[mirror_count].state = -1;
        mirror_count++;
        return (obj_handle_t)(ULONG_PTR)ev;
    }
    if (!handles) handles = calloc( MAX_HANDLES, sizeof(*handles) );
    for (i = 0; i < MAX_HANDLES; i++)
    {
        unsigned int at = (handle_count + i) % MAX_HANDLES;
        if (!handles[at].obj)
        {
            handles[at].obj = grab_object( obj );
            handles[at].access = access;
            handle_count = at + 1;
            return HANDLE_BASE + at * 4;
        }
    }
    set_error( STATUS_NO_MEMORY );
    return 0;
}

obj_handle_t alloc_handle( struct process *process, void *obj, unsigned int access, unsigned int attr )
{
    struct object *o = obj;
    access = o->ops->map_access( o, access ) & ~(0x01000000 | 0x02000000);  /* handle.c's RESERVED_ALL */
    return alloc_handle_no_access_check( process, obj, access, attr );
}

static struct handle_entry *handle_entry( obj_handle_t handle )
{
    unsigned int at;
    if (handle < HANDLE_BASE || (handle - HANDLE_BASE) % 4) return NULL;
    at = (handle - HANDLE_BASE) / 4;
    if (at >= MAX_HANDLES || !handles || !handles[at].obj) return NULL;
    return &handles[at];
}

static struct mirror *mirror_of( obj_handle_t handle )
{
    unsigned int i;
    for (i = 0; i < mirror_count; i++) if (mirrors[i].handle == handle) return &mirrors[i];
    return NULL;
}

struct object *get_handle_obj( struct process *process, obj_handle_t handle, unsigned int access, const struct object_ops *ops )
{
    struct handle_entry *e = handle_entry( handle );
    struct mirror *m;
    struct object *obj = NULL;

    if (e) obj = e->obj;
    else if ((m = mirror_of( handle ))) obj = m->obj;
    if (!obj)
    {
        set_error( STATUS_INVALID_HANDLE );
        return NULL;
    }
    if (ops && obj->ops != ops)
    {
        set_error( STATUS_OBJECT_TYPE_MISMATCH );
        return NULL;
    }
    return grab_object( obj );
}

unsigned int close_handle( struct process *process, obj_handle_t handle )
{
    struct handle_entry *e = handle_entry( handle );
    unsigned int i;

    if (e)
    {
        struct object *obj = e->obj;
        if (!obj->ops->close_handle( obj, process, handle )) return STATUS_HANDLE_NOT_CLOSABLE;
        e->obj = NULL;
        release_object( obj );
        return STATUS_SUCCESS;
    }
    for (i = 0; i < mirror_count; i++)
    {
        if (mirrors[i].handle != handle) continue;
        release_object( mirrors[i].obj );
        NtClose( (HANDLE)(ULONG_PTR)handle );
        mirrors[i] = mirrors[--mirror_count];
        return STATUS_SUCCESS;
    }
    return STATUS_INVALID_HANDLE;
}

obj_handle_t duplicate_handle( struct process *src, obj_handle_t src_handle, struct process *dst,
                               unsigned int access, unsigned int attr, unsigned int options )
{
    struct object *obj = get_handle_obj( src, src_handle, 0, NULL );
    obj_handle_t ret;
    if (!obj) return 0;
    ret = alloc_handle_no_access_check( dst, obj, access, attr );
    release_object( obj );
    return ret;
}

obj_handle_t find_inherited_handle( struct process *process, const struct object_ops *ops ) { return 0; }

/* ---- Directories: one root, and one for window stations ---------------------------------- */

struct directory { struct object obj; struct namespace *entries; };

static void directory_dump( struct object *obj, int verbose ) { }

static struct object *directory_lookup_name( struct object *obj, struct unicode_str *name,
                                             unsigned int attr, struct object *root )
{
    struct directory *dir = (struct directory *)obj;
    struct object *found;
    struct unicode_str tmp;

    if (!name) return NULL;
    tmp.str = name->str;
    tmp.len = get_path_element( name->str, name->len );
    if ((found = find_object( dir->entries, &tmp, attr )))
    {
        if (tmp.len < name->len)
        {
            tmp.len += sizeof(WCHAR);
            name->str += tmp.len / sizeof(WCHAR);
            name->len -= tmp.len;
        }
        else
        {
            name->str = NULL;
            name->len = 0;
        }
        return found;
    }
    if (name->str)
    {
        if (tmp.len == 0) set_error( STATUS_OBJECT_NAME_INVALID );
        else if (tmp.len < name->len) set_error( STATUS_OBJECT_PATH_NOT_FOUND );
    }
    return NULL;
}

int directory_link_name( struct object *obj, struct object_name *name, struct object *parent );

static const struct object_ops directory_ops =
{
    sizeof(struct directory), &no_type, directory_dump, no_add_queue, NULL, NULL, NULL, no_signal,
    no_get_fd, default_map_access, default_get_sd, default_set_sd, default_get_full_name,
    directory_lookup_name, directory_link_name, default_unlink_name, no_open_file,
    no_kernel_obj_list, no_close_handle, NULL
};

int directory_link_name( struct object *obj, struct object_name *name, struct object *parent )
{
    if (parent->ops != &directory_ops)
    {
        set_error( STATUS_OBJECT_TYPE_MISMATCH );
        return 0;
    }
    namespace_add( ((struct directory *)parent)->entries, name );
    name->parent = grab_object( parent );
    return 1;
}

static struct directory *new_directory(void)
{
    struct directory *dir = alloc_object( &directory_ops );
    dir->entries = create_namespace( 37 );
    return dir;
}

static struct directory *root_dir, *winsta_dir;

struct object *get_root_directory(void)
{
    if (!root_dir) root_dir = new_directory();
    return grab_object( root_dir );
}

/* The program opened \Windows\WindowStations (or another directory) with the kernel;
 * here every such handle stands for the window-station directory. */
struct object *get_directory_obj( struct process *process, obj_handle_t handle )
{
    if (!winsta_dir) winsta_dir = new_directory();
    return grab_object( winsta_dir );
}

obj_handle_t open_object( struct process *process, obj_handle_t parent, unsigned int access,
                          const struct object_ops *ops, const struct unicode_str *name,
                          unsigned int attributes )
{
    obj_handle_t handle = 0;
    struct object *obj, *root = NULL;

    if (parent && !(root = name->len ? get_directory_obj( process, parent )
                                     : get_handle_obj( process, parent, 0, NULL ))) return 0;
    if ((obj = open_named_object( root, ops, name, attributes )))
    {
        handle = alloc_handle( process, obj, access, attributes );
        release_object( obj );
    }
    if (root) release_object( root );
    return handle;
}

struct list *no_kernel_obj_list( struct object *obj ) { return NULL; }
void free_kernel_objects( struct object *obj ) { }

/* No security descriptors for window objects yet. */
const struct sid *token_get_owner( struct token *token ) { return NULL; }
const struct sid *token_get_primary_group( struct token *token ) { return NULL; }
const struct acl *token_get_default_dacl( struct token *token ) { return NULL; }
struct acl *replace_security_labels( const struct acl *old_sacl, const struct acl *new_sacl ) { return NULL; }

/* Bring every kernel event that stands for a server object up to date. */
static void sync_mirrors(void)
{
    struct thread_wait wait;
    struct wait_queue_entry entry;
    unsigned int i;

    for (i = 0; i < mirror_count; i++)
    {
        struct object *obj = mirrors[i].obj;
        struct thread *owner = NULL, *t;
        int state;
        /* The queue's own thread is the only one that may wait for it. */
        LIST_FOR_EACH_ENTRY( t, &thread_list, struct thread, entry )
            if ((struct object *)t->queue == obj) { owner = t; break; }
        wait.thread = owner ? owner : current;
        entry.obj = obj;
        entry.wait = &wait;
        state = wait.thread ? obj->ops->signaled( obj, &entry ) != 0 : 0;
        if (state == mirrors[i].state) continue;
        mirrors[i].state = state;
        if (state) NtSetEvent( (HANDLE)(ULONG_PTR)mirrors[i].handle, NULL );
        else NtResetEvent( (HANDLE)(ULONG_PTR)mirrors[i].handle, NULL );
    }
}

/* ---- Waits on server objects: nobody waits inside the server here ------------------------- */

int add_queue( struct object *obj, struct wait_queue_entry *entry )
{
    grab_object( obj );
    entry->obj = obj;
    list_add_tail( &obj->wait_queue, &entry->entry );
    return 1;
}

void remove_queue( struct object *obj, struct wait_queue_entry *entry )
{
    list_remove( &entry->entry );
    release_object( obj );
}

static int mirrors_dirty;
void wake_up( struct object *obj, int max ) { mirrors_dirty = 1; }

/* ---- Server events (the process idle event) ----------------------------------------------- */

struct event { struct object obj; struct list kernel_object; int manual_reset; int signaled; };

static void event_dump( struct object *obj, int verbose ) { }
static int event_signaled( struct object *obj, struct wait_queue_entry *entry )
{
    return ((struct event *)obj)->signaled;
}
static void event_satisfied( struct object *obj, struct wait_queue_entry *entry )
{
    struct event *e = (struct event *)obj;
    if (!e->manual_reset) e->signaled = 0;
}

static const struct object_ops event_ops =
{
    sizeof(struct event), &no_type, event_dump, add_queue, remove_queue, event_signaled,
    event_satisfied, no_signal, no_get_fd, default_map_access, default_get_sd, default_set_sd,
    no_get_full_name, no_lookup_name, no_link_name, NULL, no_open_file, no_kernel_obj_list,
    no_close_handle, NULL
};

struct event *create_event( struct object *root, const struct unicode_str *name, unsigned int attr,
                            int manual_reset, int initial_state, const struct security_descriptor *sd )
{
    struct event *e = alloc_object( &event_ops );
    if (!e) return NULL;
    list_init( &e->kernel_object );
    e->manual_reset = manual_reset;
    e->signaled = initial_state;
    return e;
}

void set_event( struct event *event ) { event->signaled = 1; wake_up( &event->obj, 0 ); }
void reset_event( struct event *event ) { event->signaled = 0; }

/* ---- Timeouts: run by a background thread ----------------------------------------------- */

struct timeout_user
{
    struct list entry;
    timeout_t deadline;            /* monotonic */
    timeout_callback callback;
    void *private;
};

static struct list timeouts = LIST_INIT( timeouts );
static HANDLE timer_event;

struct timeout_user *add_timeout_user( timeout_t when, timeout_callback func, void *private )
{
    struct timeout_user *user, *t;
    if (!(user = mem_alloc( sizeof(*user) ))) return NULL;
    set_current_time();
    user->deadline = when > 0 ? monotonic_time + (when - current_time) : monotonic_time - when;
    user->callback = func;
    user->private = private;
    LIST_FOR_EACH_ENTRY( t, &timeouts, struct timeout_user, entry )
        if (t->deadline > user->deadline) break;
    list_add_before( &t->entry, &user->entry );
    if (timer_event) NtSetEvent( timer_event, NULL );
    return user;
}

void remove_timeout_user( struct timeout_user *user )
{
    list_remove( &user->entry );
    free( user );
}

static DWORD WINAPI timer_thread( void *arg )
{
    for (;;)
    {
        LARGE_INTEGER wait, *timeout = NULL;
        struct list *first;

        RtlEnterCriticalSection( &server_lock );
        set_current_time();
        while ((first = list_head( &timeouts )))
        {
            struct timeout_user *t = LIST_ENTRY( first, struct timeout_user, entry );
            if (t->deadline > monotonic_time) break;
            list_remove( &t->entry );
            current = NULL;
            t->callback( t->private );
            free( t );
        }
        sync_mirrors();
        if ((first = list_head( &timeouts )))
        {
            wait.QuadPart = -(LIST_ENTRY( first, struct timeout_user, entry )->deadline - monotonic_time);
            if (wait.QuadPart > -10000) wait.QuadPart = -10000;
            timeout = &wait;
        }
        RtlLeaveCriticalSection( &server_lock );
        NtWaitForSingleObject( timer_event, FALSE, timeout );
    }
    return 0;
}

/* ---- Security, files and other things the window server doesn't need here --------------- */

int check_object_access( struct token *token, struct object *obj, unsigned int *access )
{
    *access = obj->ops->map_access( obj, *access );
    return 1;
}

struct fd *create_anonymous_fd( const struct fd_ops *fd_user_ops, int unix_fd, struct object *user, unsigned int options )
{
    set_error( STATUS_NOT_SUPPORTED );
    return NULL;
}
void *get_fd_user( struct fd *fd ) { return NULL; }
int check_fd_events( struct fd *fd, int events ) { return 0; }
void set_fd_events( struct fd *fd, int events ) { }
struct file *get_file_obj( struct process *process, obj_handle_t handle, unsigned int access )
{
    set_error( STATUS_NOT_SUPPORTED );
    return NULL;
}
int get_file_unix_fd( struct file *file ) { return -1; }
void file_set_error(void) { set_error( STATUS_UNSUCCESSFUL ); }

struct object *create_user_data_mapping( struct object *root, const struct unicode_str *name,
                                         unsigned int attr, const struct security_descriptor *sd )
{
    set_error( STATUS_NOT_SUPPORTED );
    return NULL;
}

/* ---- Strings ------------------------------------------------------------------------------ */

static WCHAR upper( WCHAR c ) { return (c >= 'a' && c <= 'z') ? c - 32 : c; }

int memicmp_strW( const WCHAR *str1, const WCHAR *str2, data_size_t len )
{
    int ret = 0;
    for (len /= sizeof(WCHAR); len; str1++, str2++, len--)
        if ((ret = upper( *str1 ) - upper( *str2 ))) break;
    return ret;
}

unsigned int hash_strW( const WCHAR *str, data_size_t len, unsigned int hash_size )
{
    unsigned int i, hash = 0;
    for (i = 0; i < len / sizeof(WCHAR); i++) hash = hash * 65599 + upper( str[i] );
    return hash % hash_size;
}

int dump_strW( const WCHAR *str, data_size_t len, FILE *f, const char escape[2] ) { return 0; }

/* ---- Requests ----------------------------------------------------------------------------- */

void *set_reply_data_size( data_size_t size )
{
    assert( size <= get_reply_max_size() );
    if (size && !(current->reply_data = mem_alloc( size ))) size = 0;
    current->reply_size = size;
    return current->reply_data;
}

typedef void (*req_handler)( const void *req, void *reply );
extern const req_handler lz_req_handlers[REQ_NB_REQUESTS];

static void server_init(void)
{
    static LONG done;
    if (InterlockedCompareExchange( &done, 1, 0 )) return;
    RtlInitializeCriticalSection( &server_lock );
    NtCreateEvent( &timer_event, EVENT_ALL_ACCESS, NULL, SynchronizationEvent, FALSE );
    CloseHandle( CreateThread( NULL, 0, timer_thread, NULL, 0, NULL ) );
}

/* Set (e.g. from a debugger or a test build) to print every request and callback. */
int lz_trace;
int lz_trace_on(void) { return lz_trace; }

unsigned int CDECL wine_server_call( void *req_ptr )
{
    struct __server_request_info *const req = req_ptr;
    union generic_reply reply;
    enum request type = req->u.req.request_header.req;
    struct thread *thread;
    unsigned int i, error, size;
    char *data = NULL;

    server_init();
    RtlEnterCriticalSection( &server_lock );
    set_current_time();
    thread = calling_thread();
    current = thread;
    thread->req = req->u.req;
    if (thread->req.request_header.request_size)
    {
        char *p = data = malloc( thread->req.request_header.request_size );
        for (i = 0; i < req->data_count; i++)
        {
            memcpy( p, req->data[i].ptr, req->data[i].size );
            p += req->data[i].size;
        }
    }
    thread->req_data = data;
    thread->reply_data = NULL;
    thread->reply_size = 0;
    clear_error();
    memset( &reply, 0, sizeof(reply) );

    if (lz_trace)
    {
        char text[64];
        snprintf( text, sizeof(text), "[req %d tid %x]\n", type, (unsigned)GetCurrentThreadId() );
        __wine_dbg_output( text );
    }
    if (type < REQ_NB_REQUESTS && lz_req_handlers[type])
        lz_req_handlers[type]( &thread->req, &reply );
    else
    {
        static unsigned char told[REQ_NB_REQUESTS / 8 + 1];
        if (type < REQ_NB_REQUESTS && !(told[type / 8] & (1 << (type % 8))))
        {
            told[type / 8] |= 1 << (type % 8);
            char text[80];
            snprintf( text, sizeof(text), "[winegui] server request %d isn't there yet\n", type );
            __wine_dbg_output( text );
        }
        set_error( STATUS_NOT_IMPLEMENTED );
    }

    error = current ? current->error : global_error;
    size = thread->reply_size;
    reply.reply_header.error = error;
    reply.reply_header.reply_size = size;
    req->u.reply = reply;
    if (size && req->reply_data) memcpy( req->reply_data, thread->reply_data, size );
    if (thread->reply_data != thread->req_data) free( thread->reply_data );
    free( data );
    thread->req_data = thread->reply_data = NULL;
    current = NULL;
    sync_mirrors();
    RtlLeaveCriticalSection( &server_lock );
    return error;
}
