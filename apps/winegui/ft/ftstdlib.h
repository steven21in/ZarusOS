/* FreeType's use of the C library, with one change: its jump out of a letter too complex
 * for the drawing buffer (smooth/ftgrays.c; it then draws the letter in halves) goes
 * straight back. mingw's setjmp asks for Windows' unwinding, which looks up every
 * function in between, each time. */
#include <freetype/config/ftstdlib.h>
#include <setjmp.h>
#undef setjmp
#define setjmp( buffer ) _setjmp( ( buffer ), NULL )
