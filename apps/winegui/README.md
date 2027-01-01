# winegui: Wine's window and drawing code as a Zarus OS DLL

Wine's `win32u` (windows, messages, GDI drawing) normally runs as a Unix library,
talking to the `wineserver` process. Here it is built as an ordinary Windows DLL,
`win32u.dll`, that runs inside the program in its sandbox and replaces Wine's
system-call-only `win32u.dll` in `\ZARUS\WINE\`.

- `fetch.sh` downloads Wine 9.0's source (Ubuntu's orig tarball, SHA-256 pinned)
  into `target/winesrc`, generates `server_protocol.h` and applies `patches/`.
- `build.sh` compiles it with MinGW into `apps/winegui/win32u.dll` (kept in git, so
  `zarus.py sysfiles`/`cycle` ship it without MinGW on the PC). It also builds
  FreeType 2.13.2 (fetched by `fetch.sh`, SHA-256 pinned) into it, with the module
  list in `ft/ftmodule.h`.
- `glue/ftlink.c`: Wine's freetype.c `dlopen`s FreeType; here its functions come from
  a table, and font files are read whole instead of `mmap`ed (`ftinc/` shims).
- Fonts: Wine's own (fonts-wine) go to `\ZARUS\WINE\fonts` via `zarus.py wine`.
- `glue/glue.c`: what Wine's ntdll.so would supply (calls back into user32 via
  NtCallbackReturn landing, string helpers).
- `glue/driver.c`: the Zarus OS display driver (windows on our desktop through
  the LzGui calls of `src/user/gui.rs`, touch, pointer and keys back as input).
- `server/server_rt.c`: Wine's own server code for windows, queues, classes, hooks,
  atoms and window stations is built in; this file supplies the rest (requests,
  handles, threads, timeouts, kernel events mirroring queue state).

Licence: Wine is LGPL 2.1 or later (`target/winesrc/wine-9.0/COPYING.LIB`); our
glue and our changes to Wine's files (`patches/`) are under the same licence.
FreeType is under the FreeType License: portions of this software are copyright
(C) The FreeType Project (www.freetype.org). All rights reserved.
