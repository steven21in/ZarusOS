/*
 * SetRect / SetRectEmpty for dwrite's Linux half (dlls/dwrite/freetype.c), which
 * calls them without a declaration. Without these the linker took them from
 * user32.dll, and loading the 64-bit user32 into a 32-bit program's WoW64 side
 * crashed every 32-bit program at start (before our DllMain set up the case tables).
 *
 * Copyright 2026 Zarus OS authors. GNU LGPL 2.1 or later, like Wine.
 */
typedef struct { int left, top, right, bottom; } lz_rect;

int __stdcall SetRect( lz_rect *r, int left, int top, int right, int bottom )
{
    if (!r) return 0;
    r->left = left; r->top = top; r->right = right; r->bottom = bottom;
    return 1;
}

int __stdcall SetRectEmpty( lz_rect *r )
{
    if (!r) return 0;
    r->left = r->top = r->right = r->bottom = 0;
    return 1;
}
