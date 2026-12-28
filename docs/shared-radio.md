# Experimental Wii Remote host for Linux

This launcher keeps one dedicated USB Bluetooth adapter open while you switch between the ReWiind library and a game. The helper owns the physical HID connection. The active window process receives reports through a private local socket. A Wii game sees ReWiind’s emulated Bluetooth adapter. A game with exclusive USB passthrough would reset the dongle during startup.

Shared mode shows the game the emulated adapter’s registered Remotes at boot. The physical pairing list stays in Wii storage for USB passthrough. If a game resumes from a state created with the wrong controller list and ignores input, use Reset from the HOME menu after saving any progress. A new boot reads the correct list.

The prototype supports one Remote and a unique USB vendor/product pair at a specified port. Use an adapter with no other devices connected. Do not use the adapter for your keyboard, mouse or audio. Close other instances of ReWiind first.

The helper comes with the Linux downloads. It runs only when you launch it yourself. Install libusb and Python 3.13 with virtual environment support. Create the environment once.

```sh
python3.13 -m venv ~/.local/share/rewiind-radio
~/.local/share/rewiind-radio/bin/python -m pip install bumble==0.0.236 libusb1
```

Replace the adapter ID below with your dongle’s vendor ID, product ID and USB port. See [USB permissions](install.md#choose-a-bluetooth-adapter-on-linux). For a Debian or RPM install, run this command.

```sh
~/.local/share/rewiind-radio/bin/python /usr/share/rewiind/shared-radio.py --adapter 0a12:0001@3-1.3
```

For a tarball, run this from the extracted directory.

```sh
~/.local/share/rewiind-radio/bin/python share/rewiind/shared-radio.py --adapter 0a12:0001@3-1.3 --binary "$PWD/bin/rewiind"
```

For a [source build](build.md#linux), use `scripts/linux/shared-radio.py` with `--binary "$PWD/target/rewiind"`.

In the library, open Controllers → Wii Remotes → Sync Wii Remote. Press the red SYNC button under the battery cover. Only put the intended Remote in sync mode. The helper connects to the first responding Nintendo Wii Remote model it recognizes. It does not save pairing information across launches. Close the app to release the dongle. Launch normally to return to the saved Linux pairing or passthrough settings.

A timeout after input prompts up to three attempts to reconnect to the same Remote. Press a button to wake it during recovery. If needed, choose Sync Wii Remote from Controllers again. The helper logs gaps longer than 80 ms between incoming HID reports. A gap can also occur when the Remote changes reporting mode.

For a separate check of passthrough, run the regular launcher with `REWIIND_INPUT_TIMING=1 REWIIND_WII_USB_TRACE=1`. The log includes gaps between USB ACL packets, incoming queue depth and main loop stalls over 50 ms. Stalls print at game exit. These observations do not measure end-to-end input latency.

## Verification

Run `~/.local/share/rewiind-radio/bin/python tests/shared-radio.py` to exercise a simulated controller through the Linux socket interface. To check USB discovery without opening a game, pass `--probe` to the helper. Hardware validation should include both Remote models, a game launch, a return to the library, a lost link and recovery, and a check that Linux regains the adapter.
