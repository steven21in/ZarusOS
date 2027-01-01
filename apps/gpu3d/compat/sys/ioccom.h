/* Linux's ioctl number layout (asm-generic/ioctl.h), for a Windows build. */
#pragma once
#define _IOC_NRBITS 8
#define _IOC_TYPEBITS 8
#define _IOC_SIZEBITS 14
#define _IOC_NONE 0U
#define _IOC_WRITE 1U
#define _IOC_READ 2U
#define _IOC(dir, type, nr, size) \
    (((unsigned)(dir) << 30) | ((unsigned)(size) << 16) | ((unsigned)(type) << 8) | (unsigned)(nr))
#define _IO(t, nr) _IOC(_IOC_NONE, t, nr, 0)
#define _IOR(t, nr, ty) _IOC(_IOC_READ, t, nr, sizeof(ty))
#define _IOW(t, nr, ty) _IOC(_IOC_WRITE, t, nr, sizeof(ty))
#define _IOWR(t, nr, ty) _IOC(_IOC_READ | _IOC_WRITE, t, nr, sizeof(ty))
#define _IOC_NR(r) ((r) & 0xFF)
#define _IOC_TYPE(r) (((r) >> 8) & 0xFF)
#define _IOC_SIZE(r) (((r) >> 16) & 0x3FFF)
#define _IOC_DIR(r) ((r) >> 30)
