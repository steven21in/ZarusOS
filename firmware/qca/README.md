# Qualcomm QCA6174 Bluetooth firmware

`rampatch_usb_00000302.bin` and `nvm_usb_00000302.bin` are copied unchanged from
[linux-firmware](https://gitlab.com/kernel-firmware/linux-firmware) (`qca/`, version
BTFM.RM.4.4.1-00028-QCABTFMSWP-1). They are the RAM patch and settings for the Bluetooth
ROM (version 0x302) in the Surface Go's QCA6174 chip. The kernel embeds them and sends
them to the chip at boot, the same way Linux's btusb driver does.

Copyright (c) Qualcomm Atheros, Inc. Redistributed in binary form under the terms in
`LICENSE.QualcommAtheros_ath10k`.
