#!/usr/bin/env python3
"""Check the native menu against a simulated Linux panel on a private session bus."""

import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import time

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

ROOT = Path(__file__).resolve().parent.parent
DESKTOP = ROOT / "blood/pkg/desktop"
WATCHER = "org.kde.StatusNotifierWatcher"
ITEM = "org.kde.StatusNotifierItem"
MENU = "com.canonical.dbusmenu"


SAVER = "org.freedesktop.ScreenSaver"


class Saver(dbus.service.Object):
    def __init__(self, bus):
        super().__init__(bus, "/org/freedesktop/ScreenSaver")
        self.taken = []
        self.released = []

    @dbus.service.method(SAVER, in_signature="ss", out_signature="u")
    def Inhibit(self, app, reason):
        assert app == "ReWiind" and reason
        cookie = len(self.taken) + 1
        self.taken.append(cookie)
        return cookie

    @dbus.service.method(SAVER, in_signature="u")
    def UnInhibit(self, cookie):
        self.released.append(cookie)


class Panel(dbus.service.Object):
    def __init__(self, bus):
        super().__init__(bus, "/StatusNotifierWatcher")
        self.items = []

    @dbus.service.method(WATCHER, in_signature="s", sender_keyword="sender")
    def RegisterStatusNotifierItem(self, path, sender=None):
        self.items.append((sender, path))


def wait(process, condition):
    deadline = time.monotonic() + 10
    while not condition():
        assert process.poll() is None, process.returncode
        assert time.monotonic() < deadline, "Menu did not update"
        GLib.MainContext.default().iteration(False)
        time.sleep(.01)


def layout(menu):
    _, tree = menu.GetLayout(0, -1, dbus.Array([], signature="s"))
    return {str(row[1]["label"]).replace("_", ""): (row[0], row[1])
            for row in tree[2] if "label" in row[1]}


def click(menu, row):
    menu.Event(row[0], "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0))


def verify(process, bus, panel, saver):
    for number in range(2):
        wait(process, lambda: panel.items)
        wait(process, lambda: len(saver.taken) == 2 * number + 2 and len(saver.released) == 2 * number + 1)
        assert saver.released == saver.taken[:-1]
        owner, path = panel.items.pop()
        item = bus.get_object(owner, path)
        props = dbus.Interface(item, "org.freedesktop.DBus.Properties").GetAll(ITEM)
        assert props["Title"] == "ReWiind" and props["ItemIsMenu"]
        assert len(props["IconPixmap"]) > 1
        assert all(len(data) == 4 * w * h for w, h, data in props["IconPixmap"])
        menu = dbus.Interface(bus.get_object(owner, props["Menu"]), MENU)
        rows = layout(menu)
        for label in ["Controllers…", "Display Settings…", "Add Wii Menu…", "ReWiind Library",
                      "Wii HOME Menu", "About ReWiind", "Licenses…", "Close Window"]:
            assert label in rows, label
        assert rows["ReWiind Library"][1]["toggle-state"] == 1
        assert menu.GetProperty(rows["Controllers…"][0], "enabled")
        if number == 0:
            bus.release_name(WATCHER)
            bus.request_name(WATCHER)
            wait(process, lambda: panel.items)
            assert panel.items.pop() == (owner, path)
        click(menu, rows["Controllers…"])
        wait(process, lambda: saver.released == saver.taken)
        wait(process, lambda: "Wii Menu" in layout(menu))
        rows = layout(menu)
        assert not rows["Controllers…"][1]["enabled"]
        assert rows["Wii Menu"][1]["toggle-state"] == 1
        # The disabled command must not reach the application.
        click(menu, rows["Controllers…"])
        click(menu, rows["Close Window"])
    assert process.wait(timeout=5) == 0


def main():
    if not os.environ.get("REWIIND_PRIVATE_TEST_BUS"):
        raise SystemExit("Run in dbus-run-session with REWIIND_PRIVATE_TEST_BUS=1")
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    panel = Panel(bus)
    saver = Saver(bus)
    bus.request_name(SAVER, dbus.bus.NAME_FLAG_DO_NOT_QUEUE)
    bus.request_name(WATCHER, dbus.bus.NAME_FLAG_DO_NOT_QUEUE)
    with tempfile.TemporaryDirectory() as temp:
        binary = Path(temp) / "tray"
        flags = subprocess.check_output(["pkg-config", "--cflags", "--libs", "gtk+-3.0", "sdl3",
                                         "wayland-client"], text=True)
        subprocess.run(["clang", "-std=gnu23", "-Wall", "-Werror", "-I", DESKTOP,
                        ROOT / "tests/status-linux.c", DESKTOP / "status_linux.c",
                        *shlex.split(flags), "-o", binary], check=True)
        process = subprocess.Popen([binary], env={**os.environ, "G_DEBUG": "fatal-warnings",
                                                  "GDK_BACKEND": "x11", "NO_AT_BRIDGE": "1"})
        try:
            verify(process, bus, panel, saver)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
    print("Linux tray registration, panel restart, command state and window handoff passed")


if __name__ == "__main__":
    main()
