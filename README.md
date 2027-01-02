# Zarus OS

Zarus OS brings the first Surface Go back to life. Windows has left this tablet behind, though
there is nothing wrong with the hardware. Zarus OS is a lightweight operating system made for it:
small and quick enough for its 1.6 GHz Pentium Gold, and built for touch first.

It is written from scratch in Rust, not based on Linux or Windows, for the Microsoft Surface Go
(1st generation: Intel Pentium Gold 4415Y, 8 GB RAM, 256 GB SSD, 1800x1200 touchscreen).

## Get it

[**INSTALL.md**](INSTALL.md) shows with pictures how to try it from a USB stick and how to install it on
the SSD next to Windows.

![Four steps: write the stick, turn Secure Boot off, try it, install it](docs/install/steps.svg)

## Status

**Step 3 in progress.** Steps 1 and 2 are done and verified on the real Surface Go (all 4 CPU
threads, 8 GB RAM, ready in about 400 ms). From step 3 so far:

- **3a, touchscreen (works on the Surface):** PCI scan, I2C devices read from the ACPI tables,
  Intel LPSS (DesignWare) I2C driver, HID over I2C, multi-touch report parsing. The Surface Go's
  touchscreen is an ELAN 04F3:261A on I2C1 at address 0x10. Polled for now.
- **3b, on-screen keyboard and shell (needs testing on the Surface):** touches become finger
  down/move/up events; an on-screen keyboard (keys act when you lift your finger, so you can slide
  to the right key; Shift; Backspace); and a small shell with `help`, `about`, `cpu`, `mem`, `pci`,
  `touch`, `draw`, `uptime`, `echo`, `clear` and `reboot`. The Draw keys switch to finger drawing.

- **3c, Type Cover over USB (needs testing on the Surface):** a polled xHCI (USB 3) host
  controller driver (firmware hand-off, rings, port reset, device addressing, descriptors,
  configuration) and boot-protocol HID keyboards. Keys go straight into the shell. Tested in
  QEMU with emulated high-speed and full-speed USB keyboards. USB hubs aren't supported yet.

- **4a, Bluetooth part 1 (works on the Surface):** finds the Bluetooth chip (Qualcomm
  QCA6174, an internal USB device), reads its Qualcomm firmware status, sends HCI commands
  (reset, version, address, event mask) and receives events. `bt` shows the chip status;
  `bt scan` lists nearby classic and Low Energy devices, so we can see what kind of keyboard
  it is.

- **4b, Bluetooth part 2 (works on the Surface):** `bt pair` connects to a Bluetooth
  Low Energy keyboard in pairing mode: LE connection, L2CAP, Security Manager pairing
  (legacy Just Works) with link encryption, GATT discovery of the HID service, boot protocol,
  and key notifications into the shell. The pairing (keys and the keyboard's layout) is
  saved as `BTKEYS.BIN` on the boot stick; after a restart or when the keyboard wakes up,
  the OS listens for it and reconnects by itself. `bt forget` drops the saved pairing.
  The keyboard's touchpad (and USB mice) move a pointer; a click or tap acts like a
  finger on the screen.

- **Development over the network (works on the Surface):** USB hubs (USB 2 and USB 3,
  nested), a CDC Ethernet (ECM) driver for USB network adapters (tested with a HyperDrive
  hub's Realtek RTL8153), a small IPv4/UDP stack with DHCP, and a network console:
  everything on screen also goes to a PC, which can type commands and reboot the Surface.
- **Self-update from the PC (needs testing on the Surface):** USB mass storage
  (Bulk-Only/SCSI) and just enough FAT32 to replace `EFI\BOOT\BOOTX64.EFI` safely. `update`
  fetches the newest build from the PC over TFTP, writes it to the boot stick beside the
  running one, checks it and restarts. A build that doesn't start is undone (`src/safeupdate.rs`). `tools/zarus.py cycle` drives the whole build-deploy-reboot loop.

- **Windows programs (stage 1, QEMU):** apps run in user mode, each in its own address
  space; a crash stops only the app. `win hello` runs a small 64-bit Windows console .exe
  (our own, in `apps/hello-win`) through our PE loader and kernel32; `win NAME.EXE` runs one
  from the stick's top folder. `win hello crash|kernel|code|missing|spin` tests the isolation.
  Programs built with MinGW run on our own `msvcrt.dll` (apps/msvcrt, user mode): `win ctest`
  prints its arguments, sorts, formats and writes/reads `CTEST.TXT` on the stick. Files:
  only the stick's top folder and 8.3 names for now; the OS's own files there are off limits.

QEMU has no touchscreen, so `--features ui-demo` fakes taps to test the keyboard there.
`SENDKEYS="h e l p ret" scripts/qemu-screenshot.sh out.png` types on the emulated USB keyboard.

| Step | What | State |
|---|---|---|
| 1 | Boot to the screen: UEFI boot, framebuffer console, crash screens | done |
| 2 | Core kernel: memory manager, interrupts and timers, scheduler, all CPU cores | done |
| 3 | Touchscreen and on-screen keyboard, Type Cover (USB) and touchpad, internal SSD, touch shell | in progress (touch done, keyboard + shell next to verify) |
| 4 | Bluetooth keyboard and touchpad, USB Ethernet, built-in WiFi, installer | in progress (Bluetooth keyboard works, USB Ethernet written) |

## Layout

```
src/main.rs           entry point and boot sequence
src/memory/frames.rs  physical frame allocator from the UEFI memory map
src/memory/paging.rs  our page tables, cache types (PAT), kernel stacks with guard pages
src/memory/heap.rs    64 MiB kernel heap
src/acpi.rs           ACPI table parsing (CPUs, IO APICs)
src/apic.rs           local APIC + timer, IO APIC, inter-processor interrupts
src/smp.rs            starting the other CPU threads (real-mode trampoline)
src/sched.rs          preemptive scheduler and kernel threads
src/interrupts.rs     exception handlers and the register-saving timer/yield entry code
src/time.rs           TSC-based time keeping
src/framebuffer.rs    text console with back buffer and status panel support
src/gdt.rs            per-CPU GDT and TSS with a double-fault stack
src/crash.rs          crash screen and panic handler
src/pci.rs            PCI enumeration
src/i2c.rs            Intel LPSS (DesignWare) I2C controller driver
src/hid.rs            HID report descriptor parser, multi-touch decoding
src/i2c_hid.rs        HID over I2C protocol
src/touch.rs          hardware discovery, touchscreen polling, finger events
src/ui.rs             on-screen keyboard, physical keys, pointer, Zarus OS's own commands
src/term.rs           the Terminal's screen: its text, the line being typed, who may print there
src/shell/            the Terminal's command line: Linux-style commands, folders, pipes, history, Tab
src/syslog.rs         the System Log: everything the system prints (src/logapp.rs shows it)
src/xhci.rs           USB 3 host controller driver and boot-protocol USB keyboards
src/bluetooth.rs      Bluetooth keyboards: HCI over USB, LE pairing, HID over GATT
src/usbnet.rs         USB Ethernet adapters (CDC ECM)
src/net.rs            Ethernet/ARP/IPv4/UDP, DHCP and TFTP clients, network console, update
src/usbstorage.rs     USB sticks and card readers (Bulk-Only Transport, SCSI)
src/fat.rs            FAT32: find and safely replace the boot file on our stick
src/safeupdate.rs     updates that undo themselves: two kernels, a trial for the new one, the old system files kept until it works
src/startfile.rs      \ZARUS\START.TXT, which kernel starts (shared with apps/starter)
src/oldnames.rs       a disk from before the system had its name: shows its folders by the new names, moves it over
src/user/mod.rs       apps in user mode: own address space each, int 0x80 system calls, crash = app stopped
src/user/pe.rs        Windows .exe loader (PE32+): sections, relocations, imports, page rights
src/user/win32.rs     our own kernel32 (console, memory, files on the stick, TLS, text conversion)
src/user/threads.rs   threads, events, mutexes, semaphores, locks, condition variables, TLS slots
src/user/files.rs     Windows paths on the stick: folders, long names, FindFirstFile, current folder
src/user/registry.rs  the registry (advapi32 Reg* calls), saved as REGISTRY.BIN on the stick
src/user/sockets.rs   Winsock (ws2_32): TCP/UDP sockets, select/WSAPoll, getaddrinfo; no listening (firewall)
src/user/sandbox.rs   per-program sandbox: private folder (C:\ = \AppData\NAME), internet and files by permission
src/user/gui.rs       windows of Windows programs: surfaces in app memory, touch/key events, lzgui system calls
src/wallpaper.rs      the wallpapers (drawn by formulas, a photo or a plain colour) for the desktop and the lock screen
src/theme.rs          themes: accent colour, font (fonts/, read from \ZARUS\FONTS) and icon style; `theme NAME` in the shell
src/lightlook.rs      the light look: every colour drawn is turned into its light one (apps/common/src/look.rs)
src/winapp.rs         shows a Windows program's window on the desktop (message boxes over it), passes it input
src/progwin.rs        windows of Zarus OS's own programs (Draw, Text Editor, Music, Video, Gallery, Files): starts them, shows what they draw, passes fingers
src/progopen.rs       what their Open windows list: places, folders, files used lately
src/drawapp.rs        the Draw app: DRAW.EXE's keys, menu commands and files
src/editapp.rs        the Text Editor: EDITOR.EXE's keys, menu commands and files
src/musicapp.rs       the Music app: PLAYER.EXE's keys, menu commands, songs and files, and its card in Control Centre
src/user/applink.rs   events and pictures between the desktop and those programs (every finger point, fast part updates)
src/user/draw.rs      system calls for DRAW.EXE (files, clipboard); src/user/edit.rs the same for EDITOR.EXE
src/growstick.rs      a stick made from the .iso grows to its full size at the first start
src/ssdinstall.rs     the Install and Remove buttons: where on the SSD it can go, the copy, the check that nothing else changed
src/nvme/newpart.rs   a partition of our own in space no other one uses
src/sysupdate.rs      new versions over the internet: the signed list, every file checked, put in place at the restart; `update wifi`
src/user/getprog.rs   what UPDATER.EXE may do: fetch from where updates come from, nothing else
src/store.rs          zStore's checks: the signed list, versions installed from it (\ZARUS\APPS), going back, large apps of many files, removing; `store` in the shell
src/storeapp.rs       zStore's window: STORE.EXE's keys and menu commands; src/user/storecalls.rs its system calls
src/fwcfg.rs          what QEMU was told to hand over (test keys for zStore); nothing on a real computer
src/videoapp.rs       the Video app: the same for PLAYER.EXE's other window, and its full screen
src/galleryapp.rs     the Gallery: GALLERY.EXE's keys, menu commands, sheets and slide show; the Camera's folder and newest photo
src/filesapp.rs       Files: FILES.EXE's keys, menu commands and sheets, and everything it does to files; src/fileitem.rs one file in its list
src/user/filescalls.rs  system calls for FILES.EXE: what's in the folder, previews, what was tapped; it changes no file itself
src/settings.rs       Settings: what a tap in SETTINGS.EXE does, page by page (setpages.rs, netapps.rs, fwpage.rs, apppage.rs and
                      others), with its checks, and the sheets for people, PINs and passwords, which never leave the kernel
src/user/settingscalls.rs  system calls for SETTINGS.EXE: it asks for facts (settingsfacts.rs and apps/settings/src/facts.rs) and
                      says what was tapped; it changes nothing itself
src/user/helper.rs    programs that work for the kernel and show nothing: starts one when there is work, hands it the job, and what happens when a job breaks it
src/user/scanner.rs   SCANNER.EXE's jobs: pattern rules and signatures of a file; src/user/faceprog.rs FACEID.EXE's: the faces in a picture
src/user/gallery.rs   system calls for GALLERY.EXE: the photos' drive by path (never the system's files), the bin, other apps
src/pip.rs            picture in picture: the film in a small window over every other app
src/user/play.rs      system calls for PLAYER.EXE: its songs and films, their sound, its card
src/user/playnet.rs   its connections to internet radio stations, and zStore's to GitHub, asked of the firewall like a browser's
src/swap.rs           swap on the USB stick: idle programs' pages move to SWAP.BIN (encrypted), back on touch
src/firewall.rs       firewall: inbound refused + logged, per-program outbound rules, tracker blocking in DNS (FIREWALL.BIN, \ZARUS\TRACKERS.TXT)
src/listsync.rs       the protection lists (malware, its servers and sites) over the internet, signed (tools/zstore.py lists), once a day
src/inet.rs           IPv4 routing, ARP, TCP, UDP and a DNS resolver for apps, over USB Ethernet and Wi-Fi
apps/starter/         STARTER.EFI, what the firmware starts: picks one of the two kernels, back to the old one after two failed starts
apps/msvcrt/          our own msvcrt.dll (C runtime) in Rust: printf engine, stdio, malloc, strings, qsort
apps/user32/          our own user32.dll + gdi32.dll in Rust: windows, messages, painting, text, buttons, text boxes, message boxes
apps/hello-win/       hello.exe test program, Rust, built without Visual Studio
src/user/web.rs       system calls between browser.exe and its engine: messages, the shared pictures, downloads
src/vault.rs          Daybreak's saved passwords: opened by a master password once after each start, then by Face ID or the
                      PIN; src/vaultfile.rs is the encrypted file (XChaCha20-Poly1305, its key by Argon2id)
apps/ctest/           ctest.exe test program, plain C built with MinGW (x86_64-w64-mingw32-gcc)
apps/wintest/         wintest.exe windowed test program, C with MinGW (-mwindows -municode); `win wintest`
apps/draw/            DRAW.EXE, Draw's paint and photo engine and window contents, Rust (`cargo test` runs on a PC)
apps/editor/          EDITOR.EXE, the Text Editor: text, regex search in one text or whole folders, colours for code, column selection, window contents, Rust (`cargo test --lib` runs on a PC)
apps/words/           suggestions for every text box, and corrections for the on-screen keyboards of the Text Editor and the browser (`cargo test` runs on a PC);
                      the word list is assets/words.bin, made by tools/mkwords.py
src/wordbar.rs        the bar of suggested words beside the caret, in every app: our own text boxes, our programs, web pages
                      and Windows programs (apps/winegui/glue/driver.c tells it what was typed there)
src/typing.rs         lends them the word list, keeps each person's learned words (\ZARUS\TYPED<n>.TXT) and the switches
apps/gallery/         GALLERY.EXE, the Gallery: albums, search, private album, collages, GIFs and films, slide show. It was a part of
                      the kernel until 0.7 and shares files with it (src/drawing.rs, src/icons.rs and others by #[path], and
                      apps/common): build both after changing one of them
apps/files/           FILES.EXE, the Files window: folders, tabs, split view, preview, the Rename box. Also a part of the kernel until
                      0.7, and shares files with it and with apps/gallery the same way
apps/settings/        SETTINGS.EXE, the Settings window: draws all its pages. Also a part of the kernel until 0.7. src/facts.rs is the
                      list of what it may ask the kernel and src/codes.rs what a tap is about; both are compiled into the kernel
                      too, so build both after changing one of them
apps/common/          what the kernel and the Gallery both do with pictures, GIFs, Motion JPEG, dates and the private album's lock, the camera's picture making and encryption
apps/lzapp/           what the kernel and its apps agree on: calls, events, numbers, and their version, which every app's file
                      carries and the kernel checks before it starts it. Read src/lib.rs before changing a call (`cargo test` runs on a PC)
apps/updater/         UPDATER.EXE: fetches system updates (HTTPS). It decides nothing: src/sysupdate.rs
apps/store/           STORE.EXE, zStore: shows the apps there are, fetches them and their updates. It decides nothing: src/store.rs
                      checks all it brings (`cargo test --lib` and `cargo run --example preview` run on a PC)
apps/zlist/           zStore's list, shared by the kernel and the PC: how it is written and signed; zsign, which keeps the keys
apps/scanner/         SCANNER.EXE, the malware scanner's program: pattern rules (yara.rs, yarape.rs) and who signed a file (codesign.rs),
                      away from the kernel because they take apart files nobody trusts. src/malscan.rs asks it
apps/faceid/          FACEID.EXE, Face ID's two networks: finds faces and turns one into numbers. The saved faces and the decision to unlock
                      are in the kernel (src/face.rs); src/facenet.rs and src/floats.rs are shared (#[path]): build both after changing them
apps/camdrv/          CAMDRV.EXE, the cameras' driver: switches them on and off and says where the next picture is. GPL, version 2 only
                      (its settings are Linux's), so nothing from there may go into the rest. src/user/camprog.rs asks it, src/camlink.rs is
                      what the two say to each other (build both after changing it), src/camera.rs does all with the pictures
apps/gpu3d/           vulkan-1.dll, the 3D driver: Mesa's Intel Vulkan driver (MIT) built for Zarus OS, and vktest.exe, its test
apps/bin/             the built DLL and test programs the kernel embeds
src/limiter.rs        the mixer's last step: turns down what is too loud, for the volume booster
src/hda.rs            Intel HD Audio controller and sound chip (codec): finds the way to the speakers by itself
src/sound.rs          mixer: several apps play at once, each at its own sample rate; the `sound` command
src/ec.rs             volume buttons on the edge (embedded controller events; they zoom in the Camera app); `power buttons` shows them
src/levels.rs         volume, brightness and microphone sliders: the pill, Control Centre
src/serial.rs         COM1 serial output (debug log in QEMU)
src/print.rs          print!/println! to the Terminal or the System Log, and serial, atomic across cores
scripts/              run in QEMU, take screenshots
tools/updatetest.py   good, broken and cut-off updates in QEMU, on a USB stick and on an internal drive beside Windows; the swap file
tools/mkimage.py      makes the .iso people write to a USB stick, to try the system and install it (INSTALL.md)
tools/imagetest.py    that file in QEMU: its first start, growing to the stick's size, installing next to Windows; what must be refused
tools/zstore.py       puts a version of an app into zStore: its keys, the release, the signed list (tools/zstore/APP.txt); and the signed protection lists
tools/sysrelease.py   a new version for everybody: its .iso and update file on GitHub, and the signed list systems look at
tools/sysupdatetest.py that update in QEMU: its page, what must be refused, broken connections, power cuts, going back, at night
tools/storetest.py    zStore in QEMU: what must be refused, updates and back, power cuts, its window, programs that attack its files
tools/zarus.py        PC side: network boot server, network console, build-and-reboot loop
```

## Build and run in QEMU

Needs `rustup` (the pinned nightly in `rust-toolchain.toml` installs itself), plus QEMU and OVMF
(on Ubuntu/Debian: `sudo apt install qemu-system-x86 ovmf`).

```sh
scripts/run-qemu.sh                          # 4 CPUs, 2 GB RAM; QEMU window plus serial log
scripts/run-qemu.sh --features crash-demo    # boots, then deliberately page-faults
scripts/run-qemu.sh --features ui-demo       # fakes taps to type a few shell commands
scripts/qemu-screenshot.sh boot.png          # headless boot, saves a screenshot
```

`cargo build --release` on its own just builds the kernel; this works on Windows (PowerShell),
macOS or Linux once Rust is installed from https://rustup.rs. The built file appears at
`target/x86_64-unknown-uefi/release/kernel.efi` (not a command, just where the file lands).
The `scripts/` are bash, so on Windows run them inside WSL (Ubuntu).

## Automatic UI tests

`python3 tools/uitest.py` builds the kernel, boots it in QEMU (headless, with a FAT32 USB stick
and a USB network adapter), and runs the scenarios in `tests/ui/`: taps, keys and shell commands,
checks of what the desktop reports about itself, and screenshots compared with the approved ones
in `tests/ui/ref/`. Results and every picture (with a picture of the differences) go to
`target/uitest/report.html`. Needs Python 3 (standard library only), QEMU and OVMF, and
`dosfstools` + `mtools` for the stick (`sudo apt install qemu-system-x86 ovmf dosfstools mtools`).

```sh
python3 tools/uitest.py                  # everything (about 2 minutes without KVM)
python3 tools/uitest.py files            # only scenarios whose file name contains "files"
python3 tools/uitest.py --update         # accept what is on screen now as the new references
python3 tools/uitest.py --surface        # the state checks on the real Surface (no pictures)
```

A scenario is a small text file, one step per line (`tap @WinClose`, `waitfor view Files`,
`screen files-window`, ...): the steps are listed at the top of `tools/uitest.py`. Taps can
name what to tap (`@Dock:Files`, `@WinZoom`) instead of pixels, because the shell's `uistate`
command (src/uistate.rs) reports the screen in front, open apps, floating windows, the open
menu and every tappable area with its name. A scenario with a `known` line documents a bug we
know about: it is reported as KNOWN and doesn't fail the run.

`zarus.py cycle` runs the tests before it installs a build when QEMU is installed on the PC,
and stops if any fails (`--skip-uitest` installs anyway). With `--jobs 16` (Linux only) they run in
16 parts at the same time; no scenario may count on another.

### Bluetooth test

`python3 tools/bttest.py` boots with a pretend Bluetooth chip (`tools/btsim.py`, which QEMU sees as a USB
device), pairs its keyboard and its speaker, plays tones there, reads what arrives (`tools/sbcread.py`), and
checks that the sound is right, its volume and buttons work, it reconnects, and the keyboard never drops. It isn't part of the pull requests' checks; run it
after a change to `src/bluetooth.rs`, `src/bluetooth/` or `src/sound.rs`, also with `--shared`. The encoder has
tests of its own: `rustc --edition 2024 --test src/bluetooth/sbc.rs -o /tmp/sbc && /tmp/sbc`.

### Sound test

`python3 tools/soundtest.py` boots the same way with an HD Audio card, listens to the start-up tune, plays
test tones and a WAV file, sleeps and wakes in the middle of one, and checks the recording QEMU
makes: right side, right pitch, right length, no gaps (about half a minute). On the Surface, `sound
test` in the Terminal plays left, right, then a low note left and a high one right together, and
`sound chip` lists how its sound chip is wired. `sound volume 0-100` and `mute` are remembered;
`sound booster on` (Settings > Sound > Volume booster) lets the volume go to 200, where `limiter.rs` keeps
it from distorting (its tests: `rustc --edition 2024 --test src/limiter.rs -o /tmp/limiter && /tmp/limiter`).

`python3 tools/mictest.py` does the same for the microphone (needs PulseAudio): the pretend machine
hears a different note on each side and records it with `sound record`. In the Terminal, `sound mic`
shows how loud the microphone hears you and `sound record FILE.WAV SECONDS` keeps it. Programs ask
for the microphone in Settings > Privacy, as for the camera.

### Start-up tune

`assets/chime.wav` (`\ZARUS\CHIME.WAV` on the disk) plays beside the start-up animation. It is made
from sine waves by `python tools/chime/mktunes.py OUTDIR` (needs numpy), which writes every tune
there was to pick from. `sound chime` plays it, `sound chime off` keeps start-up silent.

## Make the file for a USB stick

`python3 tools/mkimage.py --download` makes `target/zarus-os-VERSION.iso` (and a .zip of it to download), which anyone can write to a stick with
Rufus or balenaEtcher, try, and install from inside the system. [INSTALL.md](INSTALL.md) is the guide for them.
With `--update` it also makes `zarus-os-VERSION-update.zip`: unpacked onto a stick that has Zarus OS already, replacing the
files there, it brings the new version and leaves settings, files and installed apps alone.
It fetches about 60 MB the first time (block lists, Face ID's networks). The kernel in it has no
development console. `python3 tools/imagetest.py` tests such a file in QEMU, with an emulated drive that has
Windows' partitions on it.

## Boot it on the Surface Go from a USB stick

Nothing here touches the internal SSD or Windows. Unplug the stick and Windows boots as before.

1. **Prepare the stick.** Format a USB stick as FAT32 (any size). Create the folders `EFI\BOOT`
   and copy `kernel.efi` into it, renamed to `BOOTX64.EFI`, so the path is `E:\EFI\BOOT\BOOTX64.EFI`.
2. **Turn off Secure Boot** (our kernel isn't signed by Microsoft). Shut the Surface down. Hold
   **Volume Up**, press and release **Power**, keep holding Volume Up until the UEFI screen
   appears. Go to **Security > Secure Boot**, set it to **Disabled** / **None**, then **Exit >
   Restart now**. (If BitLocker is on, have your recovery key handy; Windows may ask for it once.)
3. **Boot from USB.** Shut down, plug in the stick (the USB-C port, with an adapter if needed).
   Hold **Volume Down**, press and release **Power**, keep holding Volume Down until the screen
   changes.
4. You should see the Zarus OS boot screen with the Pentium Gold 4415Y listed. To get back to
   Windows, hold Power for 10 seconds, remove the stick and turn it on again. Turn Secure Boot
   back on afterwards if you like.

If it shows a red crash screen, take a photo of it: the address and instruction lines are what
we need to debug it.

## Develop over the network

With a USB Ethernet adapter (or a USB-C hub with Ethernet) on the Surface, a PC can watch
the Surface's screen output, type commands and restart it, and the Surface can load the
newest build straight from the PC, without a USB stick. Only Python 3 is needed on the PC.

Only a kernel built with `cargo build --release --features dev-console` listens to a PC
(`zarus.py cycle` builds it that way). It has no password: use it on a cable you trust.

```
python tools/zarus.py log            # live screen output
python tools/zarus.py run "usb"      # type a command, print what it shows
python tools/zarus.py reboot
```

Build-deploy-reboot loop: leave the USB stick in the hub on the Surface, then run

```
python tools/zarus.py cycle          # build, send to the Surface, it updates its stick, restarts; prints the boot log
```

`serve` (below) hands out addresses on a direct cable and answers network boot
requests. The Surface's own firmware only network-boots from Microsoft's Ethernet
adapters, so with other adapters the stick stays in and updates itself instead.

```
python tools/zarus.py serve          # PC and Surface on the same router/switch
python tools/zarus.py serve --direct # Surface cabled straight to the PC (see below)
```

Keep `serve` running in its own window. Windows asks once whether Python may use the
network: allow it. For a direct cable, give the PC's Ethernet port a fixed address first
(PowerShell as administrator; check the adapter name with `Get-NetAdapter`):

```
New-NetIPAddress -InterfaceAlias "Ethernet" -IPAddress 192.168.77.1 -PrefixLength 24
python tools/zarus.py serve --direct --ip 192.168.77.1
```

In QEMU: `QEMU_EXTRA="-device usb-net,bus=xhci.0,netdev=n0 -netdev
user,id=n0,hostfwd=udp:127.0.0.1:6667-:6667" scripts/run-qemu.sh`, then
`python3 tools/zarus.py --host 127.0.0.1 run net`.

## Design notes

- **Why UEFI directly, no separate bootloader:** the kernel *is* a UEFI application
  (`x86_64-unknown-uefi`), so installing is "copy one file" and there's no GRUB or extra boot stage
  adding time. The firmware hands us an identity-mapped address space and a framebuffer.
- **Why nightly Rust:** CPU exception handlers use the `x86-interrupt` calling convention, which
  is still unstable. The toolchain is pinned so builds are reproducible.
- **How a thread switch works:** the timer interrupt entry code pushes all registers and the SSE
  state onto the running thread's stack and hands that stack pointer to the scheduler, which
  returns another thread's saved stack pointer. Switching threads is switching stacks.
  New threads get a hand-built stack that looks like an interrupted one.
- **Interrupt handlers never allocate.** The heap lock could be held by the thread they
  interrupted, so the run queues are pre-sized and exited threads are freed later by a normal thread.
- **Known limits, for later steps:** the tick is a fixed 250 Hz on every core (a tickless idle
  will save battery); there's no TLB shootdown yet (fine while freed stack addresses are never
  reused); and there's no user mode or process isolation yet, everything runs as kernel threads.

## Licence

Zarus OS is under the Apache License 2.0 (`LICENSE`). Some parts come from others and keep
their own licences: `NOTICE` lists them.

The cameras' driver, `apps/camdrv`, is a program of its own under the GNU General Public License,
version 2 only, because it is made from Linux's drivers (`apps/camdrv/COPYING`,
`apps/camdrv/README.md`). The system starts it and talks to it through `src/camlink.rs`; neither
contains code of the other. Its source and licence are also on every disk, in `\ZARUS\CAMDRV`.
