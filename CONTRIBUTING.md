# Taking part

Bug reports and pull requests are welcome.

- A maintainer reads and approves every change before it goes in.
- By sending a change you agree that it is under the Apache License 2.0, like the rest
  (in `apps/camdrv`, the cameras' driver: under the GPL, version 2 only).
- Say where code, tables or values come from. Code under the GPL, and settings copied from it,
  can't go into the system or its apps. The cameras' driver is made from Linux's drivers, so it is
  a program of its own, `apps/camdrv`: only there GPL code is right, and nothing from there can be
  copied to the rest.
- Keep out firmware dumps, ACPI tables, serial numbers, network names and photos of people.
- If a change can be noticed, add a line to `WHATSNEW.txt`, and run the UI tests
  (`python3 tools/uitest.py`, see README.md).
