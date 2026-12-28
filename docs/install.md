# Installing ReWiind

Choose your system on the [preview downloads page](https://github.com/younters/ReWiind/releases/tag/v0.1.5-preview.6).

This is a preview. Back up your saves before trying a new version.

## Linux

Run `uname -m` if you’re unsure which package to download. The names `aarch64` and `arm64` mean the same thing. An Intel or AMD computer normally reports `x86_64`, also called `amd64`.

Choose the format for your distribution. The Debian and Fedora packages install dependencies and add **ReWiind** to the launcher. All Linux builds need a Vulkan 1.3 driver. If some game titles show boxes, install a font such as Noto Sans CJK.

### Omarchy, Arch Linux and other distributions

Download the Linux `.tar.gz` for your processor. On Omarchy or Arch, install the dependencies once.

```sh
sudo pacman -S --needed clang lld curl ca-certificates gtk3 sdl3 vulkan-icd-loader wayland librsvg hicolor-icon-theme fontconfig freetype2 harfbuzz xz zlib
```

From the download folder, extract the archive and launch ReWiind. These commands are for ARM64. On Intel or AMD, replace `arm64` with `x86_64`.

```sh
tar -xzf ReWiind-0.1.5-linux-arm64.tar.gz
cd ReWiind-0.1.5-linux-arm64
./bin/rewiind home
```

To add ReWiind to your app launcher, close it and run these commands from the extracted folder.

```sh
sudo install -Dm755 bin/rewiind /usr/local/bin/rewiind
sudo cp -R share/. /usr/local/share/
sudo install -d /usr/local/share/licenses/rewiind
sudo cp -R Licenses/. /usr/local/share/licenses/rewiind/
```

On other distributions, the archive uses the system’s libraries. You’ll need glibc 2.38 or newer, GTK 3, SDL 3.2.10 or newer, Wayland client libraries, Vulkan, Fontconfig, FreeType, HarfBuzz, xz and zlib. Install Clang and LLD to compile games. ReWiind uses `curl` and the system’s CA certificates to fetch cover art.

### Debian and Ubuntu

On a recent release that provides SDL3, install the `.deb` with Apt. Use `arm64` in place of `amd64` on ARM.

```sh
sudo apt install ./rewiind_0.1.5-1_amd64.deb
```

### Fedora

Install the `.rpm` with DNF. Use `aarch64` in place of `x86_64` on ARM.

```sh
sudo dnf install ./rewiind-0.1.5-1.x86_64.rpm
```

## macOS

On an Apple Silicon Mac with macOS 15 or newer, open the `.dmg` and drag **ReWiind** onto **Applications**. Eject the disk image and launch ReWiind from Applications. Install the Xcode command line tools with `xcode-select --install` if you don’t already have them. ReWiind uses them to link each game.

The preview has an ad hoc signature and hasn’t been notarized. macOS may block it on first launch.

## Windows

Extract the entire Windows x64 ZIP, then open **ReWiind.exe**. Keep `SDL3.dll` and the `toolchain` directory beside it. The archive includes Clang and LLD to build games. Use a recent Windows version with a Vulkan 1.3 driver.

This preview is unsigned. Windows on ARM runs the x64 build under emulation. The Windows build can’t host the web or phone controller server. USB Bluetooth adapter passthrough is Linux only.

## Add a game

1. Drag a disc image or a folder of games onto the library. ReWiind looks for games directly inside the folder. If you keep them in subfolders, drop those folders too. Supported formats include ISO, RVZ, WBFS and GCM.
2. Select a game to start it. ReWiind compiles new games in the background and saves the code for later launches. The library remembers where you put the disc image, so leave it there.

## Settings and menus

Select the ReWiind icon in the system tray on Linux and Windows, or in the Mac menu bar. The menu works in the library and while a game is running. It includes **Display Settings…**, **Controllers…**, the home screen and HOME button options, **About ReWiind** and **Licenses…**.

If you can’t see the icon, press **F10** on Linux or Windows, or open **File** on macOS. The Twin button at the bottom left of the library also opens settings.

Under **HOME Button in Games**, choose what a tap of **Esc** or the Wii Remote’s **HOME** button opens. **ReWiind HOME Menu** pauses the game and shows ReWiind’s controls. **Wii HOME Menu** sends the press to the Wii game. Hold either button for a second to reach ReWiind’s menu from there. Use the D-pad to move, **A** to select, **B** to go back and **−** or **+** to turn pages.

Select anywhere on the top bar to resume the game. **B** or **Esc** takes you back one screen at a time. The bottom bar keeps player shortcuts and **Controller Settings** together.

| To do this | From HOME |
| --- | --- |
| Switch a player’s controller | Select their player card or open **Controller Settings** and choose a player |
| Pair a Wii Remote | **Controller Settings → Wii Remotes → Sync Wii Remote** |
| Change button mappings | **Controller Settings → Gamepad buttons** or **Keyboard** |
| Calibrate the pointer | **Controller Settings → Wii Remotes → Motion & pointer** |
| Change widescreen, upscaling or CRT | **Settings → Display** |
| Show frame rate or game speed | **Settings → Performance stats** |
| Save or restore a slot | **Save and load**, when the game supports save states |

You can adjust volume, picture size and resolution right on HOME. For other settings, select **Save** to apply your changes. You can edit several players before saving. If you leave with edits pending, choose **Save**, **Discard** or **Cancel** to keep editing.

ReWiind asks the desktop to keep the display awake during active play. Pausing the game, switching to another app, minimizing the window or returning to the library lets the desktop’s usual idle timer take over.

## Display settings

Start with **Graphics accuracy → Play**. If a game has missing effects or a distorted picture, open **Display Settings…** while it’s running, set **Save settings for** to **This game** and try **Exact**. Save and relaunch the game. Exact uses more precise graphics calculations and can reduce the frame rate. This choice is available for native games using the GPU renderer.

On a computer that shares memory between the CPU and GPU, leave internal resolution at **1×** and anti-aliasing off to keep memory use down. ReWiind releases presentation buffers when you minimize the window. If it can’t allocate the initial GPU rendering buffers, it tries software rendering. The window still needs a working graphics driver. If the game runs out of memory and returns to the library, close other apps and choose **Try again**.

**Widescreen (16:9)** is off by default. Leave it off for 4:3 games. ReWiind fits the whole picture in the window and adds black bars where needed. **Internal resolution** changes how much detail the game draws. It doesn’t change the shape of the picture.

Turn widescreen **On** for 16:9 games. Save and restart Wii games so they can read the new screen shape at startup. Some titles also have their own widescreen switch. A game that only draws 4:3 will look stretched at 16:9.

Use **Upscaling** to choose how to enlarge the finished picture. Look for **FSR 1.0 upscaling** on Linux and Windows with Vulkan, or **MetalFX** on supported Macs. These work when the picture is smaller than the available space. If you already render at a high internal resolution, the picture may need to shrink instead.

**CRT effect** is a separate choice on the same page. Compare [Slot mask and Aperture grille](filters.md) on the paused picture before you save.

![Display settings on Linux with separate rows for widescreen, upscaling and CRT](images/rewiind-display.png)

## Wii Remotes and motion

In the library, select the Twin button, then **Controllers**. During a game, choose **Controller Settings** at the bottom of HOME. Both open the same screen. Real Wii Remotes are on by default. To turn them off, select **Wii Remotes**, change **Real Wii Remotes** to **Off** and save. If a Remote is already paired, wake it by pressing a button.

1. For a new Remote, choose **Wii Remotes → Sync Wii Remote**. This also turns real Remote input back on.
2. Press the red **SYNC** button under the Remote’s battery cover. On Linux, select **Pair** or **Connect** beside your Remote while the lights flash. On Windows, choose **Add device** in Bluetooth settings. On macOS, allow Bluetooth access if prompted.
3. Wait for **Wii Remote 1 connected** or another player number. Use the D-pad to move, **A** to select and **B** to go back. Pointing requires a powered sensor bar.

![The Controllers screen with the Sync Wii Remote button below the four player slots](images/rewiind-controllers.png)

Select a player to change their input source, extension or **MotionPlus** setting. A real Remote can use its own accessories. Use **−** or **+** to see more devices. Picking a source brings you back to the player list.

![The player picker with the keyboard selected and four real Wii Remotes below it](images/rewiind-player.png)

For a phone running a DSU app, choose **Connect a phone**. To configure a network controller by hand, open **DSU servers**, add a server and choose its slot. MotionPlus works without DSU. Settings marked **Next launch** take effect when you restart the game.

### Bluetooth on Linux

Use an adapter that supports Classic Bluetooth and turn Bluetooth on. On Omarchy or Arch, install and start BlueZ if needed.

```sh
sudo pacman -S --needed bluez bluez-utils
sudo systemctl enable --now bluetooth
```

The DEB and RPM include a rule that lets the logged-in desktop user read Wii Remote input. If you installed the tar archive, run these commands once from the extracted folder.

```sh
sudo install -Dm644 lib/udev/rules.d/70-rewiind-wii-remote.rules /etc/udev/rules.d/70-rewiind-wii-remote.rules
sudo udevadm control --reload-rules
```

Disconnect and reconnect the Remote after installing the rule. Run ReWiind as your normal user. If **Bluetooth connected** stays on screen, the app is still waiting for input. Check that the rule is installed and that another program isn’t using the Remote.

### Choose a Bluetooth adapter on Linux

In **Controllers → Wii Remotes**, select **Bluetooth adapter** at the bottom of the screen.

- **Pair using** chooses the adapter for **Sync Wii Remote**. If you use a USB dongle, pick its entry, leave **USB passthrough** off and save. Pair once from the library. This keeps the Remote available to the library between games. If you move the dongle to a different USB port, select it again.
- **USB passthrough** gives a Wii game exclusive use of a dedicated Bluetooth dongle on the next launch. Other devices on that adapter disconnect. Use a separate adapter if your keyboard or mouse depends on Bluetooth. Save states are unavailable in this mode.

With passthrough active, choose **Sync Wii Remote** on the bottom bar of HOME or press **F8**. The button changes to **Sync queued** and the game stays paused. Select the top bar to resume, then press the red **SYNC** button on the Remote. If the game is already running, **F8** starts pairing immediately.

![The HOME menu with Controller Settings and Sync Wii Remote below the player cards](images/rewiind-sync.png)

If the last Remote times out, ReWiind waits three seconds for it to reconnect, then requests SYNC once. Press the Remote’s red button again if needed. Linux takes the adapter back when you quit the game.

The optional [shared USB helper](shared-radio.md) can keep one Remote connected between the library and a game. It’s experimental and requires a dedicated dongle. For ordinary Bluetooth, use **Pair using**.

![Linux Bluetooth adapter settings showing the system pairing choice and USB passthrough turned off](images/rewiind-bluetooth.png)

If the dongle is missing, plug it in and choose **Refresh**. For passthrough or the shared helper, your account also needs permission to open the USB device. If access is denied, check the vendor and product IDs shown in the picker. For example, for a dedicated adapter with ID `0a12:0001`, put this line in `/etc/udev/rules.d/70-rewiind-dongle.rules`, substituting your own IDs.

```udev
SUBSYSTEM=="usb", ENV{DEVTYPE}=="usb_device", ATTR{idVendor}=="0a12", ATTR{idProduct}=="0001", TAG+="uaccess"
```

Run `sudo udevadm control --reload-rules` and reconnect the dongle. The standard Wii Remote input rule is enough for normal Bluetooth pairing.

## Where data lives

| System | User data |
| --- | --- |
| Linux | `$XDG_DATA_HOME/ReWiind`, normally `~/.local/share/ReWiind` |
| macOS | `~/Library/Application Support/ReWiind` |
| Windows | `%APPDATA%\ReWiind` |

## Saves and recovery

Use **Save data → Back up everything** in the library before switching versions. Use a game’s own save feature for progress you want to carry between releases. Save slots and resume points depend on the game revision and executable.

If a slot looks empty after you switch revisions, open the original disc again. ReWiind keeps each version’s slots separate when their names would collide. If a game couldn’t resume, look for **Earlier place** on its library page. An unreadable resume file may be set aside in the game’s `states` folder under a name beginning with `rejected-`.

If a drive fills up or disconnects, free some space or reconnect it before quitting. ReWiind retries pending writes. If it still can’t save, check the path in the error message. A recovery copy may be in `unwritten` beside the save, in `Recovered Saves` in the user data folder, or in a card file ending in `.unsaved`. Keep the original and the copy until you’ve checked both. ReWiind doesn’t restore these files automatically.

If a game fails, include the ReWiind version, your OS and GPU, the game ID and what you did. Leave private paths, keys, game images and compiled game files out of public reports.
