# Intel display power firmware

`kbl_dmc_ver1_04.bin` is copied unchanged from
[linux-firmware](https://gitlab.com/kernel-firmware/linux-firmware) (`i915/`). It lets the
display part of the Surface Go's processor save power by itself. The kernel embeds it
(`src/power.rs`) and loads it into the chip, the same way Linux's i915 driver does.

Copyright (c) 2015, Intel Corporation. Redistributed in binary form under the terms in
`LICENSE.i915`.
