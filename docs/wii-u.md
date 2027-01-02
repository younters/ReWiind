# Wii U in Blood

This branch inspects Wii U titles, runs them without a window for a report, and plays them in one. It compiles the title's code while it runs, and the GPU draws in the window. Every CPU instruction takes one cycle. The Wii U command is independent of the GameCube and Wii storage, UI and recompiler.

## Build and run

Follow the [build guide](build.md) for the complete CLI. Substitute a path to your own title or module. Discs are described [below](#discs).

```sh
./target/rewiind wii-u inspect "/path/to/title.wua" --verify-archive
./target/rewiind wii-u run "/path/to/extracted" --rpx Test.rpx --max-cycles 50000
./target/rewiind wii-u run "/path/to/Test.rpx"
```

For just the Wii U command, put Blood 0.0.20 on PATH and run these commands from the repository root. This executable uses Blood's standard library and the existing PowerPC and machine code packages. It does not need SDL.

```sh
mkdir -p target
(cd blood && blood build wii_u.main --release -o ../target/wii-u)
./target/wii-u inspect "/path/to/Test.rpx"
```

Both commands write one JSON object on success. Execution reports the stop reason, PC and cycle count. A return or exit gives the signed guest status and succeeds on the host. Faults and cycle limits give a nonzero host exit status. Input and link errors go to stderr. Inspection checks the object structure and section checksums and lists the referenced libraries found alongside the program. Linking happens at run time.

| Option | Behavior |
| --- | --- |
| `--title-id HEX` | Select a base title by its 16 hexadecimal digits in a collection. |
| `--update-version N` | Select a matching decimal update version. Use `none` to disable updates. The default selects the newest matching version newer than the base. |
| `--rpx NAME` | Select a basename in the effective code directory and override the launch arguments from cos.xml. |
| `--verify-archive` | During inspection, verify the WUA SHA-256 and read every data block. Normal reads decompress only the blocks needed. |
| `--system FOLDER` | Take the files of the console's own titles, `/vol/storage_mlc01/sys/title/...`, from this folder. |
| `--application` | Run a loose module or folder as an application, with threads, callbacks and every system library. Titles from an archive always run this way. |
| `--interpret` | Run every instruction in the interpreter. |
| `--float-status` | Have compiled code keep all status bits of floating-point results too. It leaves out those that titles do not read. |
| `--max-cycles N` | Limit execution to N steps. The default is 10,000,000. |
| `--max-host-seconds N` | Stop after N seconds of real time. |
| `--report FILE` | Write the report to a file, and one line on standard error when the program did not end by itself. Folders are created. |
| `--observe-cycles START:COUNT` | Record single steps in the report file. |
| `--png FOLDER N,N` | Save the numbered frames of both screens. |
| `--vpad-state RECORD` | Add one recorded GamePad state. |
| `--wiimote-state RECORD` | Add one recorded state of a Wii Remote, or `SAMPLE,CHANNEL,none` for none: `SAMPLE,CHANNEL,KIND`, then the buttons as a hexadecimal number and up to eight numbers for the acceleration, the turning and the pointer. `KIND` is `core`, `nunchuk` or `classic`, `plus`, `plus+nunchuk` or `plus+classic` with MotionPlus, or `pro` for a Pro Controller, which takes two more numbers for its right stick. |

Outputs must lie outside the title's own folder.

## Discs

An image of a disc, `.wud` or `.wux`, is read as it is and decrypted while it plays. ReWiind has no keys. Put yours in the folder of the image:

| File | Contents |
| --- | --- |
| `NAME.key` | The key of the disc `NAME.wux`, as 16 bytes or 32 hexadecimal digits. |
| `common.key` or `otp.bin` | The key that all consoles share, in the same form, or the 1024 bytes of keys dumped from your own console. |

Blocks with hashes are checked as they are read. `python3 scripts/cafe/disc.py` tests this with a made-up disc.

## Play in a window

```sh
./target/rewiind wii-u play "/path/to/title.wua"
```

This opens a window with both screens, or one window for each, plays their sound, and gives the title a GamePad. It needs macOS or Linux and the complete CLI. The play ends when the title does, with the window or from the [HOME screen](#the-home-screen). A title that is too slow for the computer runs in slow motion, and the sound does not fall behind the picture.

On macOS and Linux the library shows `.wua`, `.wux` and `.wud` files as well. Add the file or its folder, and the title appears with its own name and picture. It starts without a build, and the library returns when the play ends. The saves go to `Wii U` in the library's storage folder. A collection of several titles starts with the one that `play` would choose.

`--title-id`, `--update-version`, `--rpx` and `--system` choose the title as above. The other options are:

| Option | Behavior |
| --- | --- |
| `--layout NAME` | Begin with `inset` (the television with the GamePad in its corner, the default), `beside`, `tv`, `gamepad` or `windows` (each screen in a window of its own). |
| `--storage FOLDER` | Keep the saves here. The default is `Wii U` in the ReWiind folder. |
| `--config FILE` | Take the key and controller bindings and the volume from this file instead of the Wii settings. |
| `--volume N`, `--mute`, `--no-audio` | Loudness from 0 to 1, silence, or no sound output at all. |
| `--vpad-state RECORD` | Add one recorded GamePad state, as with `run`. If there are any, they replace the input of the player. |
| `--wiimote-state RECORD` | Add one recorded state of a Wii Remote, as with `run`. |
| `--phone` | Show a code for a phone at once, as F4 does during the play. |
| `--phone-address IP`, `--phone-port N` | Let phones in at this address of the computer and this port. The default is the address of the local network and port 8002, or any free port if that one is taken. |
| `--seconds N` | End after N seconds, and print the speed, the pictures, the loudest sound and the gaps in it. |
| `--window-png FILE` | Save the last picture of the window. With the layout `windows`, the GamePad window's picture goes beside it, with `-gamepad` before the suffix. |
| `--interpret` | Run every instruction in the interpreter. |
| `--renderer NAME` | `metal` draws on the GPU of a Mac and `vulkan` on the GPU elsewhere. Each is the default on its system. `software` draws slowly on the CPU, and is used if the GPU cannot. |

A controller's buttons go by their place, and both stick presses count. The keyboard uses the Classic Controller bindings of the Wii settings, by default:

| GamePad | Keys |
| --- | --- |
| A, B, X, Y | Z, X, C, V |
| L, R, ZL, ZR | W, E, T, G |
| Plus, minus | Return, H |
| [HOME screen](#the-home-screen) | B or Escape |
| D-pad | Arrow keys |
| Left and right stick | A, D, S, F and J, L, K, I (left, right, down, up) |
| Presses of the left and right stick | U, O |
| Touch screen | Click or drag on the GamePad's picture |

### The HOME screen

HOME opens the same screen as over Wii and GameCube games: on the keyboard (B, or Escape), on a controller, on a real Wii Remote or one played by a phone, and on a phone that is the GamePad. The title stands still meanwhile, its sound stops, and its time goes on from there afterwards. It does not see the press. HOME again or **Resume** goes back.

| Entry | What it does |
| --- | --- |
| **Screens** | Chooses the layout: the GamePad in the corner, side by side, the TV only, the GamePad only, or two windows. F2 goes to the next one during the play. |
| **GamePad** | Chooses whether the keyboard, the mouse and the first controller are the GamePad or a Wii Remote, as F3 does. **Use a phone** shows the code for [a phone as the GamePad](#a-phone-as-the-gamepad), as F4 does. |
| **Settings** | The volume and the look of the screen. |
| **Volume** | The loudness. `--volume` and `--mute` fix it for one play. |
| **Controller Settings** | The bindings, and the [Wii Remotes](#wii-remotes) of each player. |
| **Reset** | Starts the title over, with the saves that it has written. |
| **Library** or **Exit game** | Ends the play. |

The arrow keys, a controller, a Wii Remote and the mouse choose as over other games. On a phone that is the GamePad, a finger on the picture leads the light on the television, and lifting it chooses; its buttons work too, with A to choose and B to go back. The phone keeps the last picture of the GamePad. With two windows the screen lies over the television, and the GamePad window keeps its last picture. There are no saved places, captures or display settings for these titles.

Set `REWIIND_SCREENS=0` to play without the screen. Then the title sees HOME, and Escape ends the play.

### The system keyboard and the error window

Titles can ask for the console's keyboard and for a window with an error. ReWiind has its own, in the look of the HOME screen:

- Touch a key on the GamePad, point at it with a Wii Remote, or choose it with the D-pad and A.
- B cancels, and plus takes the text. X erases, Y changes between small and capital letters, and L and R move the caret. ZL and ZR also select.
- **More**, or minus, opens a menu with the suggested word, copy, paste and select all.
- Without the online service, a title often shows an error with only a code, such as 103-1601. OK closes it, and the title goes on.

`wii-u run` and programs that are built without the screens draw both as plain boxes of text.

### A phone as the GamePad

A phone on the same network can show the GamePad's picture and be its touch screen, buttons, sticks and motion sensors:

1. Press F4 during the play, or start it with `--phone`. A code takes the place of the GamePad's picture. F4 again hides it.
2. Scan the code with the phone's camera and open the link. The browser warns about the certificate, because the computer made it itself. Go on to the page anyway.
3. Tap **Connect**, and allow the motion sensors if the phone asks.

Held sideways, the phone has the picture in the middle and the controls on both sides. A stick begins where the thumb lands, and a double tap presses it. The buttons above the picture turn the motion sensors off, show the picture alone and fill the screen. On an iPhone, a page fills the screen once it is on the Home Screen.

The keyboard, the mouse and the controllers keep working beside the phone. While a finger is on the phone's picture, it goes before the mouse. If the phone sends nothing for a second, everything that it held is let go. One phone is the GamePad at a time, and the last to connect takes over. Only devices on the local network that have the code get in, and the code is good for one play. Sound stays on the computer.

Only changed pictures are sent, and a slow connection gets fewer of them. It never slows the title down.

### Wii Remotes

Up to four players can hold a Wii Remote beside the GamePad. The devices and the choices for each player are those of Wii games, from **Controllers** in the library:

- A real Wii Remote is there as soon as it connects, with its Nunchuk, Classic Controller and MotionPlus, its motor and its player light. Pointing needs a sensor bar below the television.
- A phone or another controller on the network plays the Remote that its settings name.
- The second to fourth controller are Pro Controllers if the title knows those, as many games for several players do. In other titles they play the Remotes of players 2 to 4. **GamePad** on the HOME screen has the choice between the two.
- F3 makes the keyboard, the mouse and the first controller the Remote of player 1, and F3 again makes them the GamePad. Until the first F3, and without a real Remote or a phone, player 1 has no Remote.

As a Remote, the keyboard and the mouse work as in Wii games: the mouse points at the television, its buttons are A and B, and the Remote swings with the mouse while the space bar is held. The Remote then tells the title how it turns, as one with MotionPlus. A click on the GamePad's screen still touches it. What a title sends to the speaker of a Remote is heard along with the sound of the screens.

With the layout `windows`, the television stays in the main window and the GamePad gets a second one. It opens next to the main window or below it if the display has room for both, else on another display or over the corner of the main window. Each window can be moved, resized and made fullscreen on its own, on any display, and keeps the shape of its picture. The mouse touches the screen only in the GamePad window, while the keyboard and controllers work whichever of the two is in front. Closing the GamePad window goes back to the layout from before; closing the main window ends the play. A window that is covered, minimized or slow does not hold up the other one or the title. During one play the GamePad window opens again where it was. This layout needs Metal.

Each title has a folder in the storage folder, named by its title ID, with `user.save` and `common.save`, which are written when the title flushes its save and when it ends, and `tasks.save` with its background tasks. A new file replaces the old one only once it is complete. A save that cannot be read is left alone, and the title does not start until it is moved away. A program without a title ID keeps no saves.

## Scope

- The loader reads loose RPX and RPL files, extracted titles, title collections and ZArchive v1 WUA files. It handles raw and Zstandard blocks, zlib sections, base, update and add-on titles, and a bounded subset of UTF-8 app.xml, cos.xml and meta.xml. It rejects unsupported XML constructs including DTDs.
- The linker resolves imports to the system libraries or to the title's own, applies the PowerPC relocations, builds far-branch relays, and runs initializers in dependency order. A missing function stops the program only when it is called.
- The system libraries cover threads and synchronization, heaps, files, saves, temporary folders, foreground changes, controllers, networking without a connection, accounts, the error dialog, add-ons, audio, compression and the GX2 session. Saves last for one `run`, and stay on the disk with `play`.
- On ARM64, code that runs often is compiled into blocks while the program runs, and the interpreter does the rest. Other processors only have the interpreter. Both give the same report, except for how many instructions were `translated` into blocks.
- The GPU renderer needs Metal on a Mac and Vulkan 1.3 elsewhere. It hands draws that it cannot do to the software renderer, and a title that needs many of those is slow. The report lists them under `fallbacks`.
- Titles that show Miis read shared face files from the console's own system storage. Without `--system`, ReWiind supplies plain faces of its own and an empty Mii collection. `--system` supplies the files of your own console instead.
- Recompiling a title ahead of time is not supported yet.

## Checks

The default checks generate synthetic modules and archives in a temporary directory. They need no game, firmware or keys.

```sh
(cd blood && blood test --release cafe)
python3 scripts/cafe/check.py
python3 scripts/cafe/check.py --exe target/rewiind
python3 scripts/cafe/blocks.py
```

The package `msl` compiles the GPU renderer's shader text to SPIR-V for `gx2_vulkan`. `msl.py` lets `spirv-val` and a Vulkan driver check what it makes, as far as they are installed.

```sh
(cd blood && blood test --release msl && blood build msl_texts.main --release -o ../target/msl-texts)
python3 scripts/cafe/msl.py
```

The package `gx2_vulkan` plays the renderer's tape of commands on a Vulkan device: its buffers, images, passes, draws, copies and kernels. Its tests draw without a window and compare the bytes, and they are left out where no device is. The validation layer watches them if it is installed, with synchronization validation.

```sh
(cd blood && blood test --release gx2_vulkan)
```

`gpu.py` draws synthetic programs in software and on the GPU, and compares the pictures and the counted samples. It lists the programs that differ and why draws went back to software. `--renderer` is `metal` or `vulkan`, and the headless programs `cafe_metal` and `cafe_vulkan` draw with them. Anisotropic samples with a nearest filter differ on both, as do some edges.

```sh
(cd blood && blood build cafe_vulkan.main --release -o ../target/wii-u-vulkan)
python3 scripts/cafe/gpu.py --renderer vulkan
```

`play.py` plays a synthetic title in real windows for about 20 seconds. It checks the picture of each layout and of both windows, the sound, the speed, the saves and `--system`, and it needs the complete CLI and a screen. The layout `windows` is checked on macOS only. On Linux a compositor without a screen will do, such as `sway` with `WLR_BACKENDS=headless`, and so will `SDL_AUDIO_DRIVER=dummy` without a sound device.

```sh
python3 scripts/cafe/play.py
```

`phone.py` plays a title that colors its GamePad screen by what is touched and pressed, and joins it as a phone would. It checks the pictures, the input, who is let in, and what happens when the phone goes silent or is slow. It also needs Pillow.

```sh
python3 scripts/cafe/phone.py
```

`home.py` opens the HOME screen over such a title in each layout, makes its choices with simulated keys, clicks and a phone, and checks that the title stood still and went on where it was. `--pictures FOLDER` keeps the pictures. It shows windows for about a minute and needs Pillow.

```sh
python3 scripts/cafe/home.py
```

`blocks.py` runs random programs in compiled blocks and in the interpreter, stops them at random cycles, and compares the reports. `--seed` and `--count` choose other programs.

The other scripts in `scripts/cafe` build synthetic programs for one group of system libraries each and compare the complete reports with a reference build. Pass its path with `--original`.

The reference is the earlier implementation that this one was ported from. It is not public. Without `--original`, `check.py` only checks the results it knows.
