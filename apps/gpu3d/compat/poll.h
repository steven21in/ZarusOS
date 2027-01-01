#pragma once
#include <winsock2.h>
static inline int poll(struct pollfd *p, unsigned long n, int ms) { (void)p; (void)n; (void)ms; return -1; }
