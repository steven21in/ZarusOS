/* Zarus OS: the few DirectWrite types dwrite.dll's Linux half (Wine's
 * dlls/dwrite/freetype.c) uses, without the full COM headers. */
#ifndef LZ_DWRITE_SHIM_H
#define LZ_DWRITE_SHIM_H
typedef struct D2D_POINT_2F { float x; float y; } D2D_POINT_2F, D2D1_POINT_2F;
typedef struct DWRITE_GLYPH_METRICS
{
    INT32 leftSideBearing;
    UINT32 advanceWidth;
    INT32 rightSideBearing;
    INT32 topSideBearing;
    UINT32 advanceHeight;
    INT32 bottomSideBearing;
    INT32 verticalOriginY;
} DWRITE_GLYPH_METRICS;
enum { DWRITE_FONT_SIMULATIONS_NONE, DWRITE_FONT_SIMULATIONS_BOLD, DWRITE_FONT_SIMULATIONS_OBLIQUE };
enum { DWRITE_MEASURING_MODE_NATURAL, DWRITE_MEASURING_MODE_GDI_CLASSIC, DWRITE_MEASURING_MODE_GDI_NATURAL };
enum { DWRITE_RENDERING_MODE1_DEFAULT, DWRITE_RENDERING_MODE1_ALIASED };
#endif
