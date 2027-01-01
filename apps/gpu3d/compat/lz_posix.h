/* Put in front of every Mesa file (-include): POSIX names that mingw lacks. The
 * driver only reaches most of them to look at Linux's /proc and /sys, or to measure
 * itself, so they answer "not here". */
#pragma once
#ifndef __ASSEMBLER__
#ifndef _USE_MATH_DEFINES
#define _USE_MATH_DEFINES
#endif
#include <errno.h>
#include <fcntl.h>
#include <io.h>
#include <sys/stat.h>
#include <sys/types.h>
#ifndef O_CLOEXEC
#define O_CLOEXEC 0
#endif
#ifndef O_NONBLOCK
#define O_NONBLOCK 0
#endif
#define F_GETFL 3
#define F_SETFL 4
#define F_DUPFD_CLOEXEC 1030
#define AT_FDCWD (-100)
#ifndef S_ISLNK
#define S_ISLNK(m) 0
#endif
typedef int gid_t;
typedef int uid_t;
struct pollfd;
#ifdef __cplusplus
extern "C" {
#endif
static inline int geteuid(void) { return 1000; }
static inline int lz_nosys(void) { errno = ENOSYS; return -1; }
#ifdef __cplusplus
}
#endif
#define fcntl(...) lz_nosys()
#define openat(...) lz_nosys()
#define mkfifoat(...) lz_nosys()
#define lstat(p, s) stat(p, s)
#endif
