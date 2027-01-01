/* Zarus OS: read-only file "mappings" for win32u's font code (whole file read in). */
#ifndef __LZ_MMAN_H
#define __LZ_MMAN_H
#include <stddef.h>
#include <sys/types.h>
#define PROT_READ 1
#define MAP_PRIVATE 2
#define MAP_FAILED ((void *)-1)
void *mmap( void *addr, size_t len, int prot, int flags, int fd, long long off );
int munmap( void *addr, size_t len );
#endif
