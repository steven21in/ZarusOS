/* FreeType's system layer for win32u.dll: FreeType's own ANSI version (base/ftsystem.c),
 * except that FT_Stream_Open reads the whole font file into memory at once.
 * The ANSI version seeks and reads a few bytes at a time; on Zarus OS each of those
 * is a system call, which made scanning the fonts at start-up take ~25 s. */
#include <io.h>
#include <fcntl.h>
#include <stdlib.h>

#define FT_Stream_Open ft_ansi_stream_open_unused
#include "base/ftsystem.c"
#undef FT_Stream_Open

static void lz_stream_close( FT_Stream stream )
{
    free( stream->base );
    stream->base = NULL;
    stream->size = 0;
}

FT_BASE_DEF( FT_Error )
FT_Stream_Open( FT_Stream stream, const char *filepathname )
{
    int fd;
    long long len, got = 0;
    unsigned char *buf;

    if (!stream) return FT_THROW( Invalid_Stream_Handle );
    stream->descriptor.pointer = NULL;
    stream->pathname.pointer = (char *)filepathname;
    stream->base = NULL;
    stream->pos = 0;
    stream->read = NULL;
    stream->close = NULL;

    if ((fd = _open( filepathname, _O_RDONLY | _O_BINARY )) == -1) return FT_THROW( Cannot_Open_Resource );
    len = _filelengthi64( fd );
    if (len <= 0 || len >= 0x7fffffff || !(buf = malloc( len )))
    {
        _close( fd );
        return FT_THROW( Cannot_Open_Stream );
    }
    while (got < len)
    {
        int n = _read( fd, buf + got, (unsigned)(len - got) );
        if (n <= 0) break;
        got += n;
    }
    _close( fd );
    if (got != len)
    {
        free( buf );
        return FT_THROW( Invalid_Stream_Operation );
    }
    stream->base = buf;
    stream->size = (unsigned long)len;
    stream->close = lz_stream_close;
    return FT_Err_Ok;
}
