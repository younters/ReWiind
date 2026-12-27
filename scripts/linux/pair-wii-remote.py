#!/usr/bin/env python3
"""Pairs a Wii Remote with this computer's Bluetooth (specs/03f-real-remote.md section 2).

Uses BlueZ through `bluetoothctl` and `busctl`. BlueZ knows Wii Remotes and supplies the PIN
the SYNC button needs, so there is nothing to type.
"""

import argparse
import json
import subprocess
import sys
import time

NAMES = ("Nintendo RVL-CNT-01", "Nintendo RVL-CNT-01-TR")
DEVICE = "org.bluez.Device1"


def objects():
    """Every BlueZ object: path -> interface -> property -> value."""
    out = subprocess.run(
        ["busctl", "--json=short", "call", "org.bluez", "/",
         "org.freedesktop.DBus.ObjectManager", "GetManagedObjects"],
        capture_output=True, text=True)
    if out.returncode:
        sys.exit("Bluetooth is not running on this computer: " + out.stderr.strip())
    return {
        path: {name: {key: value["data"] for key, value in properties.items()}
               for name, properties in interfaces.items()}
        for path, interfaces in json.loads(out.stdout)["data"][0].items()
    }


def remotes():
    """The Wii Remotes BlueZ knows: path -> properties."""
    return {path: interfaces[DEVICE] for path, interfaces in objects().items()
            if interfaces.get(DEVICE, {}).get("Name") in NAMES}


def call(path, method, timeout=30):
    """Calls a device method; returns the error text, or None."""
    out = subprocess.run(
        ["busctl", f"--timeout={timeout}", "call", "org.bluez", path, DEVICE, method],
        capture_output=True, text=True)
    return None if out.returncode == 0 else (out.stderr.strip() or "failed")


def remove(path):
    adapter = path.rsplit("/", 1)[0]
    subprocess.run(["busctl", "call", "org.bluez", adapter, "org.bluez.Adapter1",
                    "RemoveDevice", "o", path], capture_output=True)


def wait_connected(path, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if remotes().get(path, {}).get("Connected"):
            return True
        time.sleep(0.5)
    return False


def pair(path):
    """Pairs, trusts and connects one remote; returns whether it is connected."""
    print("Found a Wii Remote. Pairing ...", flush=True)
    if remotes()[path].get("Paired"):
        # SYNC was pressed on a remote paired earlier: its old key may be gone.
        remove(path)
        print("It was paired before. Press the red SYNC button once more.", flush=True)
        return False
    if error := call(path, "Pair"):
        print(f"Pairing failed ({error}).", flush=True)
        remove(path)
        return False
    # Trusted remotes may connect by themselves when a button is pressed.
    subprocess.run(["busctl", "set-property", "org.bluez", path, DEVICE, "Trusted", "b", "true"],
                   check=True)
    error = call(path, "Connect")
    if wait_connected(path, 5):
        return True
    print(f"Paired, but not connected yet ({error}). Press the A button on the Remote.",
          flush=True)
    return wait_connected(path, 30)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--seconds", type=int, default=120, help="how long to look (default 120)")
    seconds = parser.parse_args().seconds
    adapters = [i["org.bluez.Adapter1"] for i in objects().values() if "org.bluez.Adapter1" in i]
    if not any(adapter.get("Powered") for adapter in adapters):
        sys.exit("Bluetooth is off. Turn it on and start this again.")
    if any(remote.get("Connected") for remote in remotes().values()):
        print("A Wii Remote is already connected.")
        return
    print("Open the battery cover and press the small red SYNC button once.\n"
          "The four lights blink. Keep the Remote near the computer.", flush=True)
    # The scan and the pairing agent last as long as this process.
    control = subprocess.Popen(["bluetoothctl"], stdin=subprocess.PIPE,
                               stdout=subprocess.DEVNULL, text=True)

    def tell(line):
        control.stdin.write(line + "\n")
        control.stdin.flush()

    try:
        tell("default-agent")
        tell("scan bredr")
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            # Only a device seen by the running scan has a signal strength.
            seen = [path for path, remote in remotes().items()
                    if "RSSI" in remote or remote.get("Connected")]
            if seen:
                tell("scan off")
                time.sleep(0.5)
                if pair(seen[0]):
                    print("Done: the Wii Remote is connected. Next time, press any button on it.")
                    return
                tell("scan bredr")
            time.sleep(1)
        sys.exit("No Wii Remote was connected. Check its batteries, then start this again.")
    finally:
        control.stdin.close()
        try:
            control.wait(timeout=5)
        except subprocess.TimeoutExpired:
            control.kill()


if __name__ == "__main__":
    main()
