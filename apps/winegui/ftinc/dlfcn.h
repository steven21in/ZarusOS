/* Zarus OS: FreeType is linked into win32u.dll; "dlopen" finds its functions
 * in a table (glue/ftlink.c) instead of a shared library. */
#ifndef __LZ_DLFCN_H
#define __LZ_DLFCN_H
#define RTLD_NOW 2
void *dlopen( const char *name, int flags );
void *dlsym( void *handle, const char *name );
int dlclose( void *handle );
#endif
