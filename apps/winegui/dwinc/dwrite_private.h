/* Zarus OS: the parts of Wine's dlls/dwrite/dwrite_private.h (LGPL) that
 * freetype.c needs. */
#ifndef LZ_DWRITE_PRIVATE_SHIM_H
#define LZ_DWRITE_PRIVATE_SHIM_H
typedef struct MATRIX_2X2 { float m11; float m12; float m21; float m22; } MATRIX_2X2;
static const MATRIX_2X2 identity_2x2 = { 1.0f, 0.0f, 0.0f, 1.0f };
enum dwrite_outline_tags { OUTLINE_BEGIN_FIGURE, OUTLINE_END_FIGURE, OUTLINE_LINE, OUTLINE_BEZIER };
struct dwrite_outline
{
    struct { unsigned char *values; size_t count; size_t size; } tags;
    struct { D2D1_POINT_2F *values; size_t count; size_t size; } points;
};
#endif
