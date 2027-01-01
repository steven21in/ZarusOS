/* Zarus OS: FreeType is linked into win32u.dll, so win32u's freetype.c finds its
 * functions through this table instead of dlopen()ing a shared library. Font files
 * are "mapped" by reading them whole into memory. */
#include <stdlib.h>
#include <string.h>
#include <io.h>
#include <fcntl.h>
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_SFNT_NAMES_H
#include FT_TRUETYPE_TABLES_H
#include FT_WINFONTS_H
#include FT_OUTLINE_H
#include FT_GLYPH_H
#include FT_TRIGONOMETRY_H
#include FT_LCD_FILTER_H
#include FT_MODULE_H
#include FT_DRIVER_H
#include FT_SIZES_H

#define F(n) { #n, (void *)n }
static const struct { const char *name; void *fn; } ft_funcs[] =
{
    F(FT_Done_Face), F(FT_Get_Char_Index), F(FT_Get_First_Char), F(FT_Get_Next_Char),
    F(FT_Get_Sfnt_Name), F(FT_Get_Sfnt_Name_Count), F(FT_Get_Sfnt_Table), F(FT_Get_WinFNT_Header),
    F(FT_Init_FreeType), F(FT_Library_Version), F(FT_Load_Glyph), F(FT_Load_Sfnt_Table),
    F(FT_Matrix_Multiply), F(FT_MulDiv), F(FT_MulFix), F(FT_New_Face), F(FT_New_Memory_Face),
    F(FT_Outline_Get_Bitmap), F(FT_Outline_Get_CBox), F(FT_Outline_Transform), F(FT_Outline_Translate),
    F(FT_Render_Glyph), F(FT_Set_Charmap), F(FT_Set_Pixel_Sizes), F(FT_Vector_Length),
    F(FT_Vector_Transform), F(FT_Vector_Unit), F(FT_Outline_Embolden), F(FT_Get_TrueType_Engine_Type),
    F(FT_Library_SetLcdFilter), F(FT_Property_Set),
    /* dwrite.dll's Linux half (dlls/dwrite/freetype.c) */
    F(FT_Activate_Size), F(FT_Done_FreeType), F(FT_Done_Glyph), F(FT_Done_Size), F(FT_Get_Glyph),
    F(FT_Get_Kerning), F(FT_Glyph_Copy), F(FT_Glyph_Get_CBox), F(FT_Glyph_Transform), F(FT_New_Size),
    F(FT_Outline_Copy), F(FT_Outline_Decompose), F(FT_Outline_Done), F(FT_Outline_New),
    F(FT_Outline_EmboldenXY),
};

static int ft_lib;

void *dlopen( const char *name, int flags )
{
    return strstr( name, "freetype" ) ? (void *)&ft_lib : NULL;   /* no fontconfig */
}

void *dlsym( void *handle, const char *name )
{
    unsigned int i;
    if (handle != &ft_lib) return NULL;
    for (i = 0; i < sizeof(ft_funcs) / sizeof(ft_funcs[0]); i++)
        if (!strcmp( ft_funcs[i].name, name )) return ft_funcs[i].fn;
    return NULL;
}

int dlclose( void *handle ) { return 0; }

void *mmap( void *addr, size_t len, int prot, int flags, int fd, long long off )
{
    char *p = malloc( len ? len : 1 );
    size_t got = 0;
    int n;

    if (!p) return (void *)-1;
    _setmode( fd, _O_BINARY );   /* freetype.c opens without O_BINARY */
    _lseeki64( fd, off, SEEK_SET );
    while (got < len && (n = _read( fd, p + got, len - got > 0x10000000 ? 0x10000000 : len - got )) > 0)
        got += n;
    if (got != len) { free( p ); return (void *)-1; }
    return p;
}

int munmap( void *addr, size_t len )
{
    free( addr );
    return 0;
}

/* WOFF (compressed web fonts) would need zlib inside FreeType; Windows programs use
 * plain TrueType/OpenType files, so it just isn't there. */
FT_Error FT_Gzip_Uncompress( FT_Memory memory, FT_Byte *output, FT_ULong *output_len,
                             const FT_Byte *input, FT_ULong input_len )
{
    return FT_Err_Unimplemented_Feature;
}
