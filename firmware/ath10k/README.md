# Qualcomm QCA6174 Wi-Fi firmware

`firmware-6.bin` (WLAN.RM.4.4.1-00309), `board-2.bin` and `board.bin` are copied unchanged
from [linux-firmware](https://gitlab.com/kernel-firmware/linux-firmware)
(`ath10k/QCA6174/hw3.0/`). They are the firmware for the Wi-Fi side of the Surface Go's
QCA6174 chip and its radio calibration (board data). The kernel embeds them and loads them
into the chip at start-up, the same way Linux's ath10k driver does.

Copyright (c) Qualcomm Atheros, Inc. Redistributed in binary form under the terms in
`LICENSE.QualcommAtheros_ath10k`.
