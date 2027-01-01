# Try it, install it

For the first Surface Go (2018, Pentium Gold 4415Y). Other computers aren't supported.

A web browser (Daybreak) and a player (Music and Video) don't come with the system: open **zStore** in
the dock to get them, once you are online.

You need the `.iso` file, a USB stick of 2 GB or more (everything on it is erased), and a
USB-C adapter unless the stick has a USB-C plug.

## 1. Write the stick

On any computer, write the `.iso` to the stick with one of these:

- **balenaEtcher** (Windows, macOS, Linux): choose the file, choose the stick, Flash.
- **Rufus** (Windows): choose the file, choose the stick, Start. If it asks how to write the
  image, choose **DD image**. The other mode works too, as long as the file system is FAT32.
- **dd** (Linux, macOS), if you know it: write the file to the whole stick, not to a partition.

This makes a normal stick, not a read-only disc: settings and files you make are kept on it. The
first start makes the whole stick usable, up to 32 GB.

## 2. Get the Surface ready

The Surface starts only Microsoft's systems until Secure Boot is off.

1. If Windows is on it, get your **BitLocker recovery key** first, at
   <https://aka.ms/myrecoverykey>. Windows may ask for it at its next start, because Secure Boot
   changed. Without the key you can't get at your Windows files.
2. Shut the Surface down. Hold **Volume Up**, press Power, and let go of Volume Up when the
   Surface logo shows.
3. Under **Security**, change Secure Boot to **None** (or Disabled). Then Exit, Restart.

## 3. Try it from the stick

1. Shut down and plug in the stick.
2. Hold **Volume Down**, press Power, and let go of Volume Down when the logo shows.

Nothing on the Surface's own drive is changed while you try it. To go back to Windows, shut
down, take the stick out and switch on.

## 4. Install it on the SSD, if you like it

It goes next to Windows, into space that no partition uses. It never shrinks, moves or deletes
a partition, so Windows has to make the space:

1. **Back up what matters to you.** Every change to a drive's partitions carries some risk.
2. In Windows, right-click Start and open **Disk Management**. Right-click drive C:, choose
   **Shrink Volume**, and enter 24576 MB (24 GB; the least is 12 GB). Leave the new space
   "Unallocated".
3. Start from the stick again. Open **Settings > Storage > Partitions**.
4. Under **Install on this Surface**, tap **Install...**, read the question and confirm. It shows
   how far it is, and takes a few minutes; your settings and files on the stick come along.
5. Tap **Restart now**, and take the stick out once the screen is dark. Keep the stick: it
   starts the Surface if the SSD ever doesn't.

It checks Windows' partitions before and after, and refuses drives whose partition table is
damaged or unusual. If the power fails half-way, start from the stick and install again.

The Surface Go with 64 GB has eMMC storage instead of an SSD. There it runs from the stick only.

### Which system starts

After the install the Surface starts the new system. If it goes to Windows after being switched
off, open the Surface's settings as in step 2, choose **Boot configuration**, and drag **Internal
Storage** above **Windows Boot Manager**. To start Windows, choose **Restart into Windows** in
the GO! menu.

If it still goes to Windows, open Command Prompt there as administrator, and look up our entry
with `bcdedit /enum firmware`: the `identifier` above the description "Zarus OS". Then, with that identifier in place of `{...}`:

```
bcdedit /set {fwbootmgr} bootsequence {...}
shutdown /r /t 0
```

## Updates

**Settings > About > Update** shows new versions. The system looks once a day when it is online; you
choose when to download, and when to restart. A switch lets it do both by itself at night while
charging. Every version is signed, and one that doesn't start is undone by itself. This works on
the stick as well as on the SSD, and your settings and files stay.

## Removing it

Start Windows and open Terminal or Command Prompt as administrator. Disk Management can't delete
this partition; `diskpart` can:

```
diskpart
list disk
select disk 0
list partition
select partition N
detail partition
delete partition override
```

`N` is the partition with the size you gave it. **Check with `detail partition` that its label is
ZARUSOS before the last line**: `diskpart` deletes whatever is selected, without asking. Then
right-click C: in Disk Management and choose Extend Volume. (That works only if the free space
comes right after C:.) Switch Secure Boot on again if you want it.
