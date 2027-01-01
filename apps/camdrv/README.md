# CAMDRV.EXE: the Surface Go's camera driver

This program switches the three cameras of the first Surface Go on and off and hands their
pictures to Zarus OS as they come from the sensor. Without it the Camera app has no picture
and Face ID doesn't work; everything else does.

## Licence

**GNU General Public License, version 2 only.** The text is in `COPYING`. There is no warranty.

The driver is made from drivers of the Linux kernel: how the chips are switched on, their
settings and the order of the steps come from there. They were changed into Rust and to what
the Surface Go needs in 2026.

| Here | From Linux | Licence there |
|---|---|---|
| `src/chips.rs`, power chip TPS68470 | `include/linux/mfd/tps68470.h`, `drivers/clk/clk-tps68470.c`, `drivers/regulator/tps68470-regulator.c`, `drivers/gpio/gpio-tps68470.c`, its LED driver, `drivers/platform/x86/intel/int3472/tps68470_board_data.c` | GPL-2.0 |
| `src/chips.rs`, front camera OV5693 | `drivers/media/i2c/ov5693.c` | GPL-2.0 |
| `src/chips.rs`, back camera OV8865 | `drivers/media/i2c/ov8865.c` | GPL-2.0-or-later |
| `src/chips.rs`, infrared camera OV7251 | `drivers/media/i2c/ov7251.c` | GPL-2.0 |
| `src/chips.rs`, focus motor DW9719 | `drivers/media/i2c/dw9719.c` | GPL-2.0 |
| `src/receiver.rs`, picture receiver CIO2 | `drivers/media/pci/intel/ipu3/ipu3-cio2.c` and `.h` | GPL-2.0 |

Their authors and copyright lines are at the top of those two files. Thank you to all of them.

One file isn't under the GPL: `camlink.rs` (`src/camlink.rs` in the system's repository), the
list of what the system and a camera driver say to each other. It is under the MIT licence, so
that both sides can use it.

## Why it is a program of its own

Zarus OS is under the Apache License 2.0, and code under that licence can't be put into one
program with code that is only under version 2 of the GPL. So this driver is a separate
program with its own memory. It runs like any other program, takes jobs from the system one at
a time ("switch this camera on", "where is the next picture") and answers them. Nothing of it
is in the kernel, and nothing of the kernel is in it. Another driver that knows the same jobs
can take its place.

Please keep it so: code from here must not be copied into the rest of the system, nor the
other way round.

## Source code

The program is on the system's disk at `\ZARUS\CAMDRV.EXE`, and the source it was built from is
beside it in `\ZARUS\CAMDRV`, with the licence. In the repository it is `apps/camdrv` and
`src/camlink.rs`.

To build it, with the Rust version that the repository's `rust-toolchain.toml` names:

    cd apps/camdrv
    cargo build --release

then copy `target/x86_64-pc-windows-msvc/release/camdrv.exe` to `apps/bin/camdrv.exe`. (From the
files on the disk: put the `.rs` files in `src`, `config.toml` in `.cargo`, and in `main.rs`
change the path of `camlink.rs`.)
