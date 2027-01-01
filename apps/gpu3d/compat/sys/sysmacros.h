#pragma once
#define major(d) (((unsigned)(d) >> 8) & 0xFF)
#define minor(d) ((unsigned)(d) & 0xFF)
#define makedev(a, b) (((a) << 8) | (b))
