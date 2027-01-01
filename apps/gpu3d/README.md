# gpu3d: the 3D driver

`vulkan-1.dll` lets Windows programs on Zarus OS draw and compute on the Surface Go's
graphics chip (Intel HD 615, "Gen9") through Vulkan. It is Mesa's Intel driver "anv"
(26.3.2, MIT), which normally runs on Linux, built as a Windows DLL.

    program -> vulkan-1.dll (Mesa's anv + shim/) -> \\.\ZarusGpu -> kernel (src/gpu_drm*.rs)

anv believes it talks to Linux's i915 driver. `shim/lzdrm.c` passes those requests on, with
the same numbers and structs.

| | |
|---|---|
| `bin/` | what is built: `vulkan-1.dll.xz` and `vktest.exe`, kept in git so no PC needs the build tools. `tools/zarus.py` puts them in `\ZARUS\GPU`; programs find the DLL in `C:\windows\system32` (src/nt/files.rs) |
| `fetch.sh`, `build.sh` | get Mesa's source (SHA-256 pinned) into `target/gpu3d` and build it, about 5 minutes on 4 processors; the packages it needs are listed in it |
| `patches/` | our changes to Mesa: Windows in place of Linux, this one chip only (a DLL of 22 MB, not 44) |
| `compat/` | small headers for what Linux has and Windows doesn't |
| `shim/` | the requests (`lzdrm.c`), a stand-in for the chip (`stub.c`), the names `vulkan-1.dll` exports (`front.c`) |
| `test/` | `vktest.c`, and `compare.sh`, which checks the build against Mesa's Linux build |
| `LICENSES.txt` | goes next to the DLL |

## The kernel's side

- `\\.\ZarusGpu` is opened like a file. One handle is one DRM file: its buffers,
  contexts, address spaces and syncobjs end with it.
- A DRM request with number `nr` is `NtDeviceIoControlFile` with code
  `0x4C470000 | nr << 2`, and Linux's own struct (x86-64) for input and output. Status 0 is
  success; otherwise `IoStatus.Information` holds Linux's error number.
- `GEM_MMAP_OFFSET` maps the whole buffer into the program and answers its address as the
  "offset". Code `0x4C47FFF0` with `{u64 address, u64 size}` ends that mapping. The size can
  be less than the buffer's, so go by the address.
- `SYNCOBJ_WAIT` times are absolute nanoseconds of `QueryPerformanceCounter`.
- `shim/stub.c` is the shortest list of what must be answered, and how.
- Buffers and fences aren't shared between programs, and a window gets its pictures through
  GDI (a copy by the processor).

## Daybreak

With Settings > Display & Brightness > Graphics > Web pages on, Daybreak's engine
(apps/engine) starts Chromium's drawing process with ANGLE's Vulkan back end, which loads this
DLL from `\ZARUS\ENGINE` (src/nt/files.rs hands it out there too). Finished pictures are read
back and copied into the window as before. If the process can't start, Chromium draws with
the processor after a few tries; if it is stopped, it is started again. Of Chromium's processes
only that one may open the device (src/nt/lock.rs).

To run it in the emulator: build the engine with `EXTRA=-DTRY` and put a flags.txt beside it
with the lines `-disable-gpu`, `-disable-gpu-compositing`, `ignore-gpu-blocklist`,
`use-angle=vulkan` and `env:LZ_GPU=stub`. All of Chromium's and the driver's code runs then,
but the page stays black. For real pictures there, use Chromium's own software Vulkan
(`use-angle=swiftshader`, `enable-unsafe-swiftshader`, `-disable-software-rasterizer`):
CEF's vk_swiftshader.dll and vk_swiftshader_icd.json beside the engine, its
vulkan-1.dll in place of ours, and nodx.dll as Wine's dxgi.dll. It takes seconds a picture.

## Trying it

In the shell: `wine zarus\gpu\vktest.exe` checks a computation and a drawing on the chip,
`... draw 600 16` draws 600 times with a pause of 16 ms after each (without the 16: none),
`... window 10` shows the drawing in a window for 10 seconds. A last word `stub` uses the
stand-in instead of the chip: nothing is drawn or computed, but everything else runs, in the
emulator too. `trace` at the end prints every request that fails and every error.

For any program: `LZ_GPU=stub` (the stand-in) or `off` (no chip), and `LZ_GPU_TRACE=1` prints
each request that fails and each error of the driver, `2` all requests.

After changing Mesa's files in `target/gpu3d/mesa`, make the patch again from the difference
to the original source. Mesa's own rules (its AGENTS.md) don't allow sending work by an AI to
their project.
