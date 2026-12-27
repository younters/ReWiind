# Installing ReWiind

Choose your system on the [preview downloads page](https://github.com/younters/ReWiind/releases/tag/v0.1.1-preview.2). The desktop packages include the game library. The web host is a separate download for [building browser games](web.md).

This is a preview. Back up your saves before trying a new version.

## Linux

Run `uname -m` if you’re unsure which package to download. The names `aarch64` and `arm64` mean the same thing. An Intel or AMD computer normally reports `x86_64`, also called `amd64`.

Use the command for your distribution in the folder where you downloaded the package. The package manager installs the dependencies and adds **ReWiind** to the app launcher. The graphics driver must support Vulkan 1.3. ReWiind uses system fonts for characters missing from Inter. If Chinese, Japanese or Korean titles show boxes, install a font such as Noto Sans CJK.

### Omarchy and Arch Linux

On an ARM64 machine, install the `aarch64` package.

```sh
sudo pacman -U ./rewiind-0.1.1-1-aarch64.pkg.tar.zst
```

For an Intel or AMD machine, use `rewiind-0.1.1-1-x86_64.pkg.tar.zst`.

### Debian and Ubuntu

On a recent release that provides SDL3, install the `.deb` with Apt. Use `arm64` in place of `amd64` on ARM.

```sh
sudo apt install ./rewiind_0.1.1-1_amd64.deb
```

### Fedora

Install the `.rpm` with DNF. Use `aarch64` in place of `x86_64` on ARM.

```sh
sudo dnf install ./rewiind-0.1.1-1.x86_64.rpm
```

### Other distributions

Extract the Linux `.tar.gz` archive and run `./bin/rewiind home` from the extracted directory. This uses the system’s libraries. You’ll need glibc 2.38 or newer, GTK 3, SDL 3.2.10 or newer, Wayland client libraries, Vulkan, Fontconfig, FreeType, HarfBuzz, xz and zlib. Install Clang and LLD to compile games. ReWiind uses `curl` to fetch cover art.

## macOS

On an Apple Silicon Mac with macOS 15 or newer, unzip the macOS archive and move **ReWiind.app** to Applications. Install the Xcode command line tools with `xcode-select --install` if you don’t already have them. ReWiind uses them to link each game.

The preview has an ad hoc signature and hasn’t been notarized. macOS may block it on first launch.

## Windows

Extract the entire Windows x64 ZIP, then open **ReWiind.exe**. Keep `SDL3.dll` and the `toolchain` directory beside it. The archive includes Clang and LLD to build games. Use a recent Windows version with a Vulkan 1.3 driver.

This preview is unsigned. Windows on ARM runs the x64 build under emulation. The Windows build can’t host the web or phone controller server. USB Bluetooth adapter passthrough is Linux only.

## Add a game

1. Drag a disc image or a folder of games onto the library. ReWiind looks for games directly inside the folder. If you keep them in subfolders, drop those folders too. Supported formats include ISO, RVZ, WBFS and GCM.
2. Select a game to start it. ReWiind compiles new games in the background and saves the code for later launches. The library remembers where you put the disc image, so leave it there.
3. To change the display, choose **Display Settings…** under **File** on macOS or **Settings** in the title bar on Linux and Windows. The Twin button at the bottom left opens all settings.

For **16:9**, select **Widescreen (16:9)** and choose **Aspect only** if the game supports widescreen. **Full** also widens supported 4:3 scenes with the GPU renderer. Select **Save**. Some games also have a widescreen option in their own settings. Enable it if available. A 4:3 picture that can’t be widened stays centered with bars at the sides. If objects pop in at the edges, try **Aspect only** or **Off**.

For a CRT look, open **Display Settings… → Filters**. Try **Living room TV** for softer colours or **Studio monitor** for sharper text. During desktop play, the paused picture shows your changes before you save. [Compare the presets](filters.md).

The **File** or **Settings** menu also lets you add your own Wii Menu, choose the home screen and choose how the HOME button behaves during a game. On Linux and Windows, press **F10** to open it in full screen.

## Wii Remotes and motion

Select the Twin button, then **Controllers**. Choose a Wii Remote port to set its input source, extension and **MotionPlus**. Save changes and restart the game. If a real Remote is using its own accessories, ReWiind gets the extension from the controller.

For a paired Wii Remote, turn on **Real Wii Remotes** in **Remote options**. To use motion from a DSU server, add the server under **Advanced** and choose its slot for the port. You can turn on MotionPlus without a DSU server.

## Where data lives

| System | User data |
| --- | --- |
| Linux | `$XDG_DATA_HOME/ReWiind`, normally `~/.local/share/ReWiind` |
| macOS | `~/Library/Application Support/ReWiind` |
| Windows | `%APPDATA%\ReWiind` |

If a game fails, include the ReWiind version, your OS and GPU, the game ID and what you did. Leave private paths, keys, game images and compiled game files out of public reports.
