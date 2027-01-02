# Installing ReWiind

Choose your system on the [preview downloads page](https://github.com/younters/ReWiind/releases/tag/v0.1.8-preview.9).

Already have ReWiind? See [how to update](#updating-rewiind) and [how to keep a separate copy of your saves](#saves-and-recovery).

## Linux

Run `uname -m` if you’re unsure which package to download. The names `aarch64` and `arm64` mean the same thing. An Intel or AMD computer normally reports `x86_64`, also called `amd64`.

Choose the format for your distribution. The Debian and Fedora packages install dependencies and add **ReWiind** to the launcher. All Linux builds need a Vulkan 1.3 driver. If some game titles show boxes, install a font such as Noto Sans CJK.

### Arch and others

Download the Linux `.tar.gz` for your processor. On Arch, install the dependencies once.

```sh
sudo pacman -S --needed clang lld curl ca-certificates xdg-utils gtk3 sdl3 vulkan-icd-loader wayland librsvg hicolor-icon-theme fontconfig freetype2 harfbuzz xz zlib
```

On ARM64, `clang` and `lld` are optional but recommended. ReWiind compiles and links games itself, and only needs them in the rare case that its own compiler can’t handle part of a game. It tells you when that happens.

From the download folder, extract the archive and launch ReWiind. These commands are for ARM64. On Intel or AMD, replace `arm64` with `x86_64`.

```sh
tar -xzf ReWiind-0.1.8-linux-arm64.tar.gz
cd ReWiind-0.1.8-linux-arm64
./bin/rewiind home
```

To add ReWiind to your app launcher, close it and run these commands from the extracted folder.

```sh
sudo install -Dm755 bin/rewiind /usr/local/bin/rewiind
sudo cp -R share/. /usr/local/share/
sudo install -d /usr/local/share/licenses/rewiind
sudo cp -R Licenses/. /usr/local/share/licenses/rewiind/
```

On other distributions, the archive uses the system’s libraries. You’ll need glibc 2.38 or newer, GTK 3, SDL 3.2.10 or newer, Wayland client libraries, Vulkan, Fontconfig, FreeType, HarfBuzz, xz and zlib. On Intel and AMD, install Clang and LLD too. ReWiind can’t build a game without them. ReWiind uses `curl` and the system’s CA certificates for cover art and update checks. It opens downloads with `xdg-open`.

### Debian and Ubuntu

On a recent release that provides SDL3, install the `.deb` with Apt. Use `arm64` in place of `amd64` on ARM.

```sh
sudo apt install ./rewiind_0.1.8-1_amd64.deb
```

### Fedora

Install the `.rpm` with DNF. Use `aarch64` in place of `x86_64` on ARM.

```sh
sudo dnf install ./rewiind-0.1.8-1.x86_64.rpm
```

## macOS

On an Apple Silicon Mac with macOS 15 or newer, open the `.dmg` and drag **ReWiind** onto **Applications**. Eject the disk image and launch ReWiind from Applications. ReWiind builds games without the Xcode command line tools. In the rare case that its own compiler can’t handle part of a game, it says so, and you can install them with `xcode-select --install`.

The preview has an ad hoc signature and hasn’t been notarized. macOS may block it on first launch.

## Windows

1. Download [Windows Setup for Preview 9](https://github.com/younters/ReWiind/releases/download/v0.1.8-preview.9/ReWiind-0.1.8-windows-x86_64-setup.exe) and open it. This preview is unsigned, so Windows may show a warning.
2. Choose **Install**, then **Finish**. Leave **Open ReWiind** checked to go straight to the library.
3. Next time, open **ReWiind** from the Start menu.

Setup installs the app and game compiler in `%LOCALAPPDATA%\Programs\ReWiind` for your Windows account. To uninstall, go to **Settings → Apps → Installed apps → ReWiind**. Your saves, settings and backups stay in `%APPDATA%\ReWiind`.

For a portable copy, [download the ZIP](https://github.com/younters/ReWiind/releases/download/v0.1.8-preview.9/ReWiind-0.1.8-windows-x86_64.zip), extract the whole folder and open **ReWiind.exe**. Keep `SDL3.dll` and the `toolchain` directory beside it. Both downloads use the same saves and settings.

Use a recent version of Windows with a Vulkan 1.3 driver. Wii games need Windows 10 version 1803 or newer. Windows on ARM runs the x64 build under emulation. The Windows build can’t host the web or phone controller server. USB Bluetooth adapter passthrough is Linux only.

## Updating ReWiind

If you have Preview 6 or earlier, download the latest preview from GitHub. Starting with Preview 7, the envelope at the bottom right of the library shows a badge when there’s a new build for your computer.

Open the envelope and choose **View update**. You can read the release notes or open a download in your browser. ReWiind won’t install anything for you.

| Message board | Download choices on Linux ARM64 |
| --- | --- |
| [![An update notice with a View update button](images/rewiind-updates.png)](images/rewiind-updates.png) | [![Download buttons for the Linux archive, DEB and RPM, plus Release notes](images/rewiind-downloads.png)](images/rewiind-downloads.png) |

Save your game and quit ReWiind before replacing it. Your [user data](#where-data-lives) stays in place.

- **macOS** — Open the new DMG, drag ReWiind into Applications and choose **Replace**.
- **Windows** — Run the new **Setup** and open ReWiind from Start. You can switch from the ZIP without moving any saves. To keep using the portable version, extract the new ZIP into a fresh folder. The update notice offers both. Preview 7 itself only offers the ZIP, so choose **Release notes** there to find Setup on GitHub.
- **Linux** — Use the [same package format](#linux) you installed. For a tarball, extract the new archive. If you installed ReWiind in `/usr/local`, repeat the [launcher steps](#arch-and-others).

The library checks GitHub once a day for releases, including previews. If the check fails, you can still play and read the last notice. ReWiind tries again after an hour. Select **Check for updates** to check now. Set `REWIIND_NO_UPDATE_CHECK=1` before launching to check only when you ask.

## Add a game

1. Drag a disc image or a folder of games onto the library. ReWiind looks for games directly inside the folder. If you keep them in subfolders, drop those folders too. Supported formats include ISO, RVZ, WBFS and GCM.
2. Select a game to start it. ReWiind compiles new games in the background and saves the code for later launches. The library remembers where you put the disc image, so leave it there.

## Settings and menus

In the library, select the Twin logo at the bottom left to open **Settings**. During a game, press **Esc** or the Wii Remote’s **HOME** button. The main buttons include **Settings**. You’ll find **Controller Settings** on the bottom bar, just below the players.

| Library settings | In-game HOME menu |
| --- | --- |
| [![Library Settings with Controllers at the top right](images/rewiind-settings.png)](images/rewiind-settings.png) | [![HOME with Settings in the middle and Controller Settings below the player cards](images/rewiind-home.png)](images/rewiind-home.png) |

These screenshots use sample titles and devices. Your player cards will show your own controllers.

You can also open **Display Settings…** and **Controllers…** from the ReWiind icon in the system tray on Linux and Windows or the menu bar on macOS. The menu includes home screen and HOME button options, **About ReWiind** and **Licenses…**. If you can’t see the icon, press **F10** on Linux or Windows, or open **File** on macOS.

Under **HOME Button in Games**, choose what a tap of **Esc** or the Wii Remote’s **HOME** button opens. **ReWiind HOME Menu** pauses the game and shows ReWiind’s controls. **Wii HOME Menu** sends the press to the Wii game. Hold either button for a second to reach ReWiind’s menu from there. Use the D-pad to move, **A** to select, **B** to go back and **−** or **+** to turn pages.

Select anywhere on the top bar to resume the game. **B** or **Esc** takes you back one screen at a time.

| To do this | From HOME |
| --- | --- |
| Switch a player’s controller | Select their player card or open **Controller Settings** and choose a player |
| [Pair a Wii Remote](#wii-remotes-and-motion) | **Controller Settings → Wii Remotes → Sync Wii Remote** |
| Change button mappings | **Controller Settings → Gamepad buttons** or **Keyboard** |
| Calibrate the pointer | **Controller Settings → Wii Remotes → Motion & pointer → Calibrate pointer** when available |
| [Change widescreen, upscaling or CRT](#display-settings) | **Settings → Display** |
| Show frame rate or game speed | **Settings → Performance stats** |
| Save or restore a slot | **Save and load**, when the game supports save states |

You can adjust volume, picture size and resolution right on HOME. For other settings, select **Save** to apply your changes. You can edit several players before saving. If you leave with edits pending, choose **Save**, **Discard** or **Cancel** to keep editing.

ReWiind asks the desktop to keep the display awake during active play. Pausing the game, switching to another app, minimizing the window or returning to the library lets the desktop’s usual idle timer take over.

## Play together

You can play a game with up to three friends over the internet. Everybody needs ReWiind, or the [web demo](https://rewiind.pages.dev/), and their own copy of the same disc. All players need the same version of ReWiind, and have to build the game again after an update. ReWiind says so before the game starts if something differs.

1. Right-click the game in the library to open its page. Choose **Play together**, then **Start**.
2. Choose **Copy link** and send the link to your friends. Keep it between you, since whoever has it can join.
3. Friends with the app copy the link, open **Play together** on any game and choose **Join**. In a browser, they open the link.
4. Once everybody is there, choose **Start**. The host is player 1, and the others follow in the order they joined.

Everybody plays with the host’s saves. For a Wii game, the friends’ computers get the saves of that game and the host’s Miis with their names. For a GameCube game, they get the host’s whole memory card in Slot A, with the saves of all games on it, and the one in Slot B if there is one. The friends’ own saves stay as they are. The friends keep nothing.

When the host leaves, or the game ends because something went wrong, ReWiind asks the host whether to keep what was saved. If the host closes the window or the browser tab or quits ReWiind instead, it’s kept. Before the host’s saves change, the app makes a copy of them. To go back, open **Save data → Earlier copies** and choose the newest **Before restore**. If the progress can’t be loaded, the host’s saves stay as they were, and a message says which folder has the progress.

Each computer runs the whole game, and only controller input travels. A press takes a little longer to count than usual, and ReWiind shows that delay before you start. If one computer is too slow for the game or a connection stalls, everybody waits for it. Players connect directly where their networks allow it, so they can see each other’s internet address. Otherwise the [room service](web-demo.md#how-the-demo-works) passes the input on, which is slower and has a daily limit.

Each computer also draws the game with its own graphics processor, and different ones round some pixels differently. ReWiind compares the copies while you play:

- The processor’s registers, the console’s time, everybody’s input and the sound memory always have to match. If they don’t, the session ends with a message. That can happen in games that read back pictures and decide with them, for example whether something hides the sun.
- Main memory has to match between computers with the same graphics processor. Between different ones, and with a browser, a difference there is noted in the log and the game goes on. A browser also keeps some unused results of calculations at other moments, which the console’s system stores.
- Memory that a drawn picture was copied to is left out. In the games we tested, that was between 1.3 and 2.7 MB. The most was about a tenth of a GameCube’s main memory.

Playing together is tested with two copies on one Mac, between a Mac and a Raspberry Pi 5, and between the app and Chrome on one Mac. It isn’t tested yet on Windows or on Linux computers with Intel or AMD processors.

If a player’s computer or connection drops out, the others wait for a few seconds. Then the game goes on without that player, or ends if it was the host. The same happens when a computer gets another network address in the middle of a game, for example by changing from Wi‑Fi to a cable.

Save states, **Reset** and syncing a new Remote don’t work while you play together. Neither does MotionPlus. Opening ReWiind’s HOME menu in the app pauses the game for everybody.

## Display settings

Open **Settings → Display** in the library to change the defaults. To adjust one title, launch it from the library, open **HOME → Settings → Display** and choose **This game** under **Save settings for** before changing anything.

![Display during a Linux game with This game selected and separate controls for widescreen, upscaling and CRT](images/rewiind-display.png)

Start with **Graphics accuracy → Play**. If a game has missing effects or a distorted picture, try **Exact**. Save and relaunch the game. Exact uses more precise graphics calculations and can reduce the frame rate. This choice is available for native games using the GPU renderer.

On a computer that shares memory between the CPU and GPU, leave **Internal resolution** at **Original** and **Anti-aliasing (MSAA)** off to keep memory use down. Use the page arrows below the settings to find anti-aliasing. ReWiind releases presentation buffers when you minimize the window. If it can’t allocate the initial GPU rendering buffers, it tries software rendering. The window still needs a working graphics driver. If the game runs out of memory and returns to the library, close other apps and choose **Try again**.

**Widescreen (16:9)** is off by default. Leave it off for 4:3 games. ReWiind fits the whole picture in the window and adds black bars where needed. **Internal resolution** changes how much detail the game draws. It doesn’t change the shape of the picture.

Turn widescreen **On** for 16:9 games. Save and restart Wii games so they can read the new screen shape at startup. Some titles also have their own widescreen switch. A game that only draws 4:3 will look stretched at 16:9.

Use the arrows on **Upscaling** to choose how to enlarge the finished picture. On Linux and Windows with Vulkan, **FSR 1.0 available** means you can select **FSR 1.0 upscaling**. The value in the middle shows what’s active. On supported Macs, look for **MetalFX Spatial**. Both work when the picture is smaller than the available space.

**CRT effect** is a separate choice on the same page. Compare [Slot mask and Aperture grille](filters.md) on the paused picture before you save.

## Wii Remotes and motion

You can pair a Wii Remote before starting a game. **Real Wii Remotes** is on by default. If you’ve already paired yours, press a button to wake it.

- **In the library**, select the Twin logo at the bottom left, then **Controllers**.
- **In a game**, open HOME and select **Controller Settings** on the bottom bar.

If **GameCube** is selected, switch to **Wii Remotes** at the top left. **Sync Wii Remote** is below the four players, on the right. The extra Sync button on the HOME bar only appears with [USB passthrough](#usb-passthrough-on-linux).

![Controllers in the library with Wii Remotes selected, Sync Wii Remote on the right and Bluetooth adapter at the bottom](images/rewiind-controllers.png)

### Pair a Remote

On Linux, you can [choose a Bluetooth adapter](#choose-a-bluetooth-adapter-on-linux) before you start.

1. Select **Sync Wii Remote**. This also turns real Remote input back on if you switched it off.
2. Press the red **SYNC** button under the battery cover. On Linux, choose **Pair** or **Connect** beside your Remote while the lights flash. On Windows, choose **Add device** in Bluetooth settings and select **Nintendo RVL-CNT-01** or **RVL-CNT-01-TR**. On macOS, allow Bluetooth access if prompted.
3. Wait for **Wii Remote 1 connected** or another player number. Use the D-pad to move, **A** to select and **B** to go back. Pointing with a real Remote requires a powered sensor bar.

![The Sync Wii Remote search on Linux while ReWiind waits for the red SYNC button](images/rewiind-search.png)

### Assign a player and set up motion

Select a player card. Leave **Automatic** selected or pick a device such as **Real Wii Remote 1**. Use **−** or **+** to see more devices. Picking one returns you to the player list. Reopen the card to change **Extension** or **MotionPlus**, then choose **Save**. Changes marked **Next launch** take effect when you restart the game.

![Wii Remote 1 during a game, showing a connected real Remote on page two and the accessory and MotionPlus options below](images/rewiind-player.png)

If the player uses a connected Wii Remote, turn on **Use this Remote’s own accessories** to use the hardware attached to it. This replaces the separate **Extension** and **MotionPlus** choices. MotionPlus works without DSU.

Open **Motion & pointer** on the **Wii Remotes** tab to set gamepad orientation or mouse swing strength. During a game, this page also shows the calibration controls available for your input device.

Hold **Space** and move the mouse to swing the Remote. If a game asks you to push the Remote toward the screen, hold **Space** and move the mouse up. Move it down to pull the Remote back. To twist the Remote, hold **Space** and turn the mouse wheel, or scroll with two fingers on a trackpad.

![Motion and pointer during a game with manual and automatic pointer calibration available](images/rewiind-motion.png)

For a phone running a DSU app, choose **Connect a phone** on the controller screen. To configure a network controller by hand, open **DSU servers**, add a server and choose its slot.

### Bluetooth on Linux

Use an adapter that supports Classic Bluetooth and turn Bluetooth on. If you see **Bluetooth service unavailable**, start BlueZ and select **Sync again**. On Arch, install and start BlueZ with these commands.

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

For ordinary Bluetooth, pick your adapter under **Pair using**, leave **USB passthrough** off and select **Save**. Pair from the library so you can use the Remote between games. If you move a dongle to a different USB port, select it again. If it’s missing, plug it in and choose **Refresh**.

![Linux Bluetooth adapter settings with a USB dongle selected for Pair using and USB passthrough off](images/rewiind-bluetooth.png)

### USB passthrough on Linux

Use **USB passthrough** only if you want a Wii game to take exclusive control of a dedicated Bluetooth dongle. Select the dongle in that row, save and launch the game. Other devices on the same adapter disconnect. Use a separate adapter if your keyboard or mouse depends on Bluetooth. Save states are unavailable in this mode.

With passthrough active, choose **Sync Wii Remote** on the bottom bar of HOME or press **F8**. The button changes to **Sync queued** and the game stays paused. Select the top bar to resume, then press the red **SYNC** button on the Remote. If the game is already running, **F8** starts pairing immediately.

![The HOME menu with Controller Settings and Sync Wii Remote below the player cards](images/rewiind-sync.png)

If the last Remote times out, ReWiind waits three seconds for it to reconnect, then requests SYNC once. Press the Remote’s red button again if needed. Linux takes the adapter back when you quit the game.

The optional [shared USB helper](shared-radio.md) can keep one Remote connected between the library and a game. It’s experimental and requires a dedicated dongle. For ordinary Bluetooth, use **Pair using**.

For passthrough or the shared helper, your account also needs permission to open the USB device. If access is denied, check the vendor and product IDs shown in the picker. For a dedicated adapter with ID `0a12:0001`, put this line in `/etc/udev/rules.d/70-rewiind-dongle.rules`, substituting your own IDs.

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

When you first open a newer desktop build, ReWiind makes a local copy of your Wii saves, Miis, default GameCube memory card and settings before launching a game. It uses your existing saves as usual. You’ll only get a message if the backup fails.

If an update or a restore went wrong, select the SD card beside the Twin logo in the library and open **Save data → Earlier copies**. Choose **Before restore** to undo a restore. **Before 0.1.8** brings back the saves and settings you had when you first opened 0.1.8. The app version stays the same.

| Save data | Earlier copies |
| --- | --- |
| [![Save data with Back up everything and Earlier copies along the bottom](images/rewiind-saves.png)](images/rewiind-saves.png) | [![The copy from before an update and a separate copy from before a restore](images/rewiind-earlier.png)](images/rewiind-earlier.png) |

ReWiind keeps the latest update backup in `Wii/.save-data-history/updates` under your [user data folder](#where-data-lives). It also keeps up to three copies from before you restored a full backup. If the automatic backup fails, check the message board, free up space if needed and restart ReWiind to retry.

For a copy on another drive, choose **Back up everything** and save the file there. Use **Restore everything** to bring it back. Backups exclude game files, save slots and resume points. Use the game’s own save feature to carry progress between releases.

If a slot looks empty after you switch revisions, open the original disc again. ReWiind keeps each version’s slots separate when their names would collide. If a game couldn’t resume, look for **Earlier place** on its library page. An unreadable resume file may be set aside in the game’s `states` folder under a name beginning with `rejected-`.

If a drive fills up or disconnects, free some space or reconnect it before quitting. ReWiind retries pending writes. If it still can’t save, check the path in the error message. A recovery copy may be in `unwritten` beside the save, in `Recovered Saves` in the user data folder, or in a card file ending in `.unsaved`. Keep the original and the copy until you’ve checked both. ReWiind doesn’t restore these files automatically.

If a game fails, include the ReWiind version, your OS and GPU, the game ID and what you did. Leave private paths, keys, game images and compiled game files out of public reports.
