# Installing ReWiind

Choose your system on the [preview downloads page](https://github.com/younters/ReWiind/releases/tag/v0.1.2-preview.3).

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
tar -xzf ReWiind-0.1.2-linux-arm64.tar.gz
cd ReWiind-0.1.2-linux-arm64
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
sudo apt install ./rewiind_0.1.2-1_amd64.deb
```

### Fedora

Install the `.rpm` with DNF. Use `aarch64` in place of `x86_64` on ARM.

```sh
sudo dnf install ./rewiind-0.1.2-1.x86_64.rpm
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

## Display settings

Start with **Graphics accuracy → Play**. If a game has missing effects or a distorted picture, open **Display Settings…** while it’s running, set **Save settings for** to **This game** and try **Exact**. Save and relaunch the game. Exact uses more precise graphics calculations and can reduce the frame rate. This choice is available for native games using the GPU renderer.

On a computer that shares memory between the CPU and GPU, leave internal resolution at **1×** and anti-aliasing off to keep memory use down. ReWiind releases presentation buffers when you minimize the window. If it can’t allocate the initial GPU rendering buffers, it tries software rendering. The window still needs a working graphics driver. If the game runs out of memory and returns to the library, close other apps and choose **Try again**.

For **16:9**, select **Widescreen (16:9)** and choose **Aspect only** if the game supports widescreen. **Full** also widens supported 4:3 scenes with the GPU renderer. Select **Save**. Some games also have a widescreen option in their own settings. Enable it if available. A 4:3 picture that can’t be widened stays centered with bars at the sides. If objects pop in at the edges, try **Aspect only** or **Off**.

For a CRT look, open **Display Settings… → Filters**. Try **Living room TV** for softer colours or **Studio monitor** for sharper text. During desktop play, the paused picture shows your changes before you save. [Compare the presets](filters.md).

## Wii Remotes and motion

1. Open **Controllers… → Wii Remotes → Sync Wii Remote** in the library or during a game. Sync turns on real Remote input and remembers that choice.
2. Press the red **SYNC** button under the Remote’s battery cover. On Linux, select **Pair** or **Connect** beside your Remote while the lights flash. On Windows, choose **Add device** in Bluetooth settings. On macOS, allow Bluetooth access if prompted.
3. Wait for **Wii Remote 1 connected** or another player number. Use the D-pad to move, **A** to select and **B** to go back. Pointing requires a powered sensor bar.

![The Controllers screen with the Sync Wii Remote button below the four player slots](images/rewiind-controllers.png)

Select a player to change their input source, extension or **MotionPlus** setting. A real Remote can use its own accessories. For motion from a gamepad or phone, add a server under **DSU servers** and choose the slot for that player. MotionPlus works without DSU. Settings marked **Next launch** take effect when you restart the game.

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

## Where data lives

| System | User data |
| --- | --- |
| Linux | `$XDG_DATA_HOME/ReWiind`, normally `~/.local/share/ReWiind` |
| macOS | `~/Library/Application Support/ReWiind` |
| Windows | `%APPDATA%\ReWiind` |

If a game fails, include the ReWiind version, your OS and GPU, the game ID and what you did. Leave private paths, keys, game images and compiled game files out of public reports.
