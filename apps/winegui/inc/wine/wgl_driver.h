/* Zarus OS: minimal stand-in for Wine's generated wgl_driver.h (no OpenGL yet). */
#ifndef __LZ_WGL_DRIVER_H
#define __LZ_WGL_DRIVER_H
#define WINE_WGL_DRIVER_VERSION 23
struct wgl_context;
struct opengl_funcs
{
    struct
    {
        BOOL (WINAPI *p_wglCopyContext)(struct wgl_context *, struct wgl_context *, UINT);
        struct wgl_context *(WINAPI *p_wglCreateContext)(HDC);
        BOOL (WINAPI *p_wglDeleteContext)(struct wgl_context *);
        int (WINAPI *p_wglDescribePixelFormat)(HDC, int, UINT, PIXELFORMATDESCRIPTOR *);
        int (WINAPI *p_wglGetPixelFormat)(HDC);
        PROC (WINAPI *p_wglGetProcAddress)(LPCSTR);
        BOOL (WINAPI *p_wglMakeCurrent)(HDC, struct wgl_context *);
        BOOL (WINAPI *p_wglSetPixelFormat)(HDC, int, const PIXELFORMATDESCRIPTOR *);
        BOOL (WINAPI *p_wglShareLists)(struct wgl_context *, struct wgl_context *);
        BOOL (WINAPI *p_wglSwapBuffers)(HDC);
    } wgl;
};
#endif
