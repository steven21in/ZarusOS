# Try it, install it

![A tablet that starts from a USB stick](docs/install/cover.jpg)

For the first Surface Go (2018, Pentium Gold 4415Y). Other computers aren't supported.

![Four steps: write the stick, turn Secure Boot off, try it, install it](docs/install/steps.svg)

Steps 1 to 3 change nothing on the Surface's drive. Step 4 is only for those who like it.

**You need**

- the `.zip` of the newest version, from [Releases](https://github.com/steven21in/ZarusOS/releases)
- a USB stick of 2 GB or more; **everything on it is erased**
- a USB-C adapter, unless the stick has a USB-C plug
- the charger, or a well charged battery

## 1. Write the stick

On any computer, unpack the `.zip`. Write the `.iso` that is in it to the stick with one of these:

| | |
|---|---|
| [**balenaEtcher**](https://etcher.balena.io) (Windows, macOS, Linux) | Choose the file, choose the stick, press Flash. |
| [**Rufus**](https://rufus.ie) (Windows) | Choose the file, choose the stick, press Start. If it asks how to write the image, choose **DD image**. The other mode works too, as long as the file system is FAT32. |
| **dd** (Linux, macOS), if you know it | Write the file to the whole stick, not to a partition. |

Copying the `.iso` onto the stick isn't enough: the Surface wouldn't start from it.

If Windows then offers to format the stick, say no. It is a normal stick, not a read-only disc:
settings and files you make are kept on it. The first start makes the whole stick usable, up to 32 GB.

## 2. Turn Secure Boot off

The Surface starts only Microsoft's systems until Secure Boot is off. You do this once.

1. If Windows is on it, get your **BitLocker recovery key** first, at
   <https://aka.ms/myrecoverykey>, and write it down. Windows may ask for it at its next start,
   because Secure Boot changed. **Without the key you can't get at your Windows files.**
2. Shut the Surface down. Hold **Volume Up**, press Power, and let go of Volume Up when the
   Surface logo shows.
3. Under **Security**, change Secure Boot to **None** (or Disabled). Then Exit, Restart.

![Which buttons to hold: Volume Up for the Surface's settings, Volume Down for the USB stick](docs/install/buttons.svg)

## 3. Try it from the stick

1. Shut down and plug in the stick.
2. Hold **Volume Down**, press Power, and let go of Volume Down when the logo shows.
3. Zarus OS starts and says hello. **Later** closes the greeting; **Show Me** opens the page for
   step 4.

![The first start, with the greeting](docs/install/welcome.png)

Look around for as long as you like. Nothing on the Surface's own drive is changed while you try
it. The Wi-Fi symbol at the top right brings you online.

To go back to Windows, shut down, take the stick out and switch on.

## 4. Install it on the SSD, if you like it

It goes next to Windows, into space that no partition uses. It never shrinks, moves or deletes
a partition, so Windows has to make the space first.

![The drive before, after shrinking Windows, and after the install](docs/install/drive.svg)

**In Windows, make the space**

1. **Back up what matters to you.** Every change to a drive's partitions carries some risk.
2. Right-click Start and open **Disk Management**.
3. Right-click drive C: and choose **Shrink Volume**. Enter `24576` (MB, that is 24 GB; the least is
   12 GB) and press Shrink.
4. Leave the new space "Unallocated". Don't make a volume in it.

**In Zarus OS, install**

1. Start from the stick again, as in step 3.
2. Open **Settings > Storage > Partitions**. Under **Install on this Surface**, tap **Install...**

   ![Settings, Storage, Partitions: Install on this Surface](docs/install/offer.png)

3. Read the question and tap **Install**. Nothing is written before that.

   ![The question before the install](docs/install/question.png)

4. It shows how far it is, and takes a few minutes. Your settings and files on the stick come along.
5. Tap **Restart now**, and take the stick out once the screen is dark.

   ![Installed: Restart now](docs/install/done.png)

Keep the stick: it starts the Surface if the SSD ever doesn't.

The installer checks Windows' partitions before and after, and refuses drives whose partition table is
damaged or unusual. If the power fails half-way, start from the stick and install again.

The Surface Go with 64 GB has eMMC storage instead of an SSD. There it runs from the stick only.

### Which system starts

After the install the Surface starts Zarus OS. To start Windows, choose **Restart into Windows** in
the GO! menu.

If the Surface goes to Windows after being switched off, open its settings as in step 2, choose
**Boot configuration**, and drag **Internal Storage** above **Windows Boot Manager**.

If it still goes to Windows, open Command Prompt there as administrator, and look up our entry
with `bcdedit /enum firmware`: the `identifier` above the description "Zarus OS". Then, with that identifier in place of `{...}`:

```
bcdedit /set {fwbootmgr} bootsequence {...}
shutdown /r /t 0
```

## A browser, music and video

A web browser (Daybreak) and a player (Music and Video) don't come with the system: open
**zStore** in the dock to get them, once you are online.

## Windows programs

Zarus OS and its apps don't need them, so what runs them isn't part of the download. If you want to
run programs made for Windows, open **zStore** in the dock and install **Windows programs**. You are also
asked when you open such a program without it. The Daybreak browser needs it too, and brings it along.

![Windows programs in zStore](docs/install/windows-programs.png)

Many smaller programs work. Large ones, and games with copy protection, often don't.

## If something doesn't work

| What you see | What helps |
|---|---|
| A message about Secure Boot (such as "Security Boot Fail"), and it doesn't start | Secure Boot is still on: step 2. |
| A red bar with an open lock when the Surface starts | That is normal: it only says that Secure Boot is off. |
| Windows starts although the stick is in | Shut down fully, then hold **Volume Down** before you press Power. Try the stick without a hub. |
| Windows asks for a recovery key | That is BitLocker, because of step 2. Enter the key you wrote down. |
| No **Install...** button | The page says why. Most often there is no unallocated space of 12 GB or more yet. |
| Shrink Volume offers less than 12 GB | Windows has files at the end of the drive. Turning hibernation off (`powercfg /h off` as administrator) and restarting often helps. |

## Updates

**Settings > About > Update** shows new versions. The system looks once a day when it is online; you
choose when to download, and when to restart. A switch lets it do both by itself at night while
charging. Every version is signed, and one that doesn't start is undone by itself. This works on
the stick as well as on the SSD, and your settings and files stay.

## Removing it

**Two steps take it off the SSD again.** Save what you want to keep first: its files and settings go with it.

1. Start from the USB stick (hold **Volume Down**, press Power) and open **Settings > Storage >
   Partitions**. Tap **Remove...**, read the question, and tap **Remove**.

   ![The question before it is removed](docs/install/remove.png)

   This deletes the Zarus OS partition and its entry in the Surface's start menu, and nothing else.
   Then tap **Restart into Windows**, and take the stick out.

2. In Windows, give the space back: right-click Start, open **Disk Management**, right-click drive C:
   and choose **Extend Volume**. (That works only if the free space comes right after C:.)

Switch Secure Boot on again if you want it. As with any deleted partition, the files aren't
overwritten: somebody with special tools could still find some until Windows uses the space.

<details>
<summary>Without the USB stick: with Windows' own diskpart</summary>

Writing a new stick is easier and safer. If you can't, open Terminal or Command Prompt in Windows as
administrator. Disk Management can't delete this partition; `diskpart` can:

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
ZARUSOS before the last line**: `diskpart` deletes whatever is selected, without asking.

</details>

---

The picture at the top was made with Z-Image Turbo in ComfyUI. The others are drawings, and the system itself.
