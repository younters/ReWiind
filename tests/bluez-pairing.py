#!/usr/bin/env python3
"""Run under dbus-run-session on Linux. No radio, system bus or real device is used."""

import ctypes
import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import threading
import time

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

ROOT = Path(__file__).resolve().parent.parent
ADAPTER = "org.bluez.Adapter1"
DEVICE = "org.bluez.Device1"
HOST = "/org/bluez/hci0"
USB = "/org/bluez/hci2"
USB_REMOTE = USB + "/dev_00_00_00_00_56_FE"
SECOND = False
TARGET = HOST + "/dev_00_00_00_00_12_AB"
OTHER = HOST + "/dev_00_00_00_00_34_CD"
CALLS = []
CLIENTS = set()
POWER = True
PRESENT = True
PAIRED = False
FOUND = True
FAILURE = ""


class BlueZ(dbus.service.Object):
    @dbus.service.method("org.freedesktop.DBus.ObjectManager", out_signature="a{oa{sa{sv}}}")
    def GetManagedObjects(self):
        if not PRESENT:
            return {}
        items = {HOST: {ADAPTER: {"Powered": POWER}}}
        if SECOND:
            items[USB] = {ADAPTER: {"Powered": True}}
            items[USB_REMOTE] = {DEVICE: {"Adapter": dbus.ObjectPath(USB), "Name": "Nintendo RVL-CNT-01",
                                           "Paired": True, "Connected": False, "Address": "00:00:00:00:56:FE"}}
        unrelated = {"Name": "Other controller", "Alias": "Nintendo RVL-CNT-01",
                     "Address": "00:00:00:00:34:CD", "Adapter": dbus.ObjectPath(HOST)}
        items[OTHER] = {DEVICE: unrelated}
        if FOUND:
            items[TARGET] = {DEVICE: {**unrelated, "Paired": PAIRED, "Connected": False,
                                      "Address": "00:00:00:00:12:AB",
                                      "Name": "Nintendo RVL-CNT-01-TR", "RSSI": dbus.Int16(-43)}}
        return items


class Adapter(dbus.service.Object):
    @dbus.service.method(ADAPTER, sender_keyword="sender")
    def StartDiscovery(self, sender=None):
        if FAILURE == "access":
            raise dbus.exceptions.DBusException("denied", name="org.bluez.Error.NotAuthorized")
        CLIENTS.add(sender)
        CALLS.append("start-usb" if self.__dbus_object_path__ == USB else "start")

    @dbus.service.method(ADAPTER, sender_keyword="sender")
    def StopDiscovery(self, sender=None):
        CLIENTS.remove(sender)
        CALLS.append("stop-usb" if self.__dbus_object_path__ == USB else "stop")


class Device(dbus.service.Object):
    @dbus.service.method(DEVICE)
    def Pair(self):
        CALLS.append("pair")
        if FAILURE == "pair":
            raise dbus.exceptions.DBusException("failed", name="org.bluez.Error.AuthenticationFailed")

    @dbus.service.method(DEVICE)
    def Connect(self):
        CALLS.append("connect-usb" if self.__dbus_object_path__ == USB_REMOTE else "connect")
        if FAILURE == "connect":
            raise dbus.exceptions.DBusException("failed", name="org.bluez.Error.Failed")
        if FAILURE == "connected":
            raise dbus.exceptions.DBusException("already", name="org.bluez.Error.AlreadyConnected")


def wait(check):
    deadline = time.monotonic() + 4
    while not check():
        assert time.monotonic() < deadline, (CALLS, CLIENTS)
        time.sleep(.01)


def verify(lib):
    global POWER, PRESENT, PAIRED, FOUND, FAILURE, SECOND
    lib.rewiind_screens_remote_command.restype = None
    lib.rewiind_screens_remote_command.argtypes = [ctypes.c_uint32, ctypes.c_uint32]

    def command(value, radio=0):
        lib.rewiind_screens_remote_command(value, radio)

    state = lib.rewiind_screens_remote_state
    rows = (ctypes.c_uint32 * 4)()

    def phase():
        return state(rows, 4)

    PRESENT = False
    command(1)
    wait(lambda: phase() == 7)
    PRESENT, POWER = True, False
    command(1)
    wait(lambda: phase() == 8)
    POWER, FAILURE = True, "access"
    command(1)
    wait(lambda: phase() == 9)
    assert not CALLS

    FAILURE, SECOND = "", True
    command(1, 2)  # hci1 is missing. Do not pick another powered adapter.
    wait(lambda: phase() == 7)
    assert not CALLS
    command(1, 3)
    wait(lambda: phase() == 1 and list(rows) == [0x556FE, 0, 0, 0])
    command(0x556FE)
    wait(lambda: phase() == 4)
    assert CALLS == ["start-usb", "stop-usb", "connect-usb"] and not CLIENTS
    SECOND = False
    for PAIRED, FAILURE, result in [(False, "", 4), (True, "", 4), (False, "pair", 11),
                                    (True, "connect", 12), (False, "connected", 4)]:
        CALLS.clear()
        command(1)
        target = 0x312AB | (0x40000 if PAIRED else 0)
        wait(lambda: phase() == 1 and list(rows) == [target, 0, 0, 0])
        assert CALLS == ["start"]
        command(0x134CD)  # no selecting an unrelated device
        command(target)
        wait(lambda: phase() == result)
        expected = ["start", "stop"] + ([] if PAIRED else ["pair"])
        assert CALLS == expected + ([] if FAILURE == "pair" else ["connect"])
        assert not any(rows) and not CLIENTS

    FOUND, FAILURE = False, ""
    command(1)
    wait(lambda: phase() == 5)
    wait(lambda: not CLIENTS)
    assert not any(rows)
    command(1)
    wait(lambda: len(CLIENTS) == 1)
    command(1)
    command(0)
    wait(lambda: not CLIENTS)
    assert phase() == 0
    print("BlueZ discovery, selection, pairing, reconnect, failures, timeout and cancellation passed")


def main():
    if not os.environ.get("REWIIND_PRIVATE_TEST_BUS"):
        raise SystemExit("Use dbus-run-session -- env REWIIND_PRIVATE_TEST_BUS=1 python3 tests/bluez-pairing.py")
    os.environ["DBUS_SYSTEM_BUS_ADDRESS"] = os.environ["DBUS_SESSION_BUS_ADDRESS"]
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    name = dbus.service.BusName("org.bluez", bus, do_not_queue=True)
    exported = [BlueZ(name, "/"), Adapter(name, HOST), Device(name, TARGET),
                Adapter(name, USB), Device(name, USB_REMOTE)]
    loop = GLib.MainLoop()
    thread = threading.Thread(target=loop.run, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "search.so"
            flags = subprocess.check_output(["pkg-config", "--cflags", "--libs", "gio-2.0"], text=True)
            subprocess.run(["clang", "-std=c23", "-Wall", "-Werror", "-fPIC", "-shared", "-DRW_SEARCH_SECONDS=1",
                            ROOT / "blood/pkg/desktop/remote_socket.c",
                            ROOT / "blood/pkg/screens/remote_search.c", "-o", path, *shlex.split(flags)], check=True)
            verify(ctypes.CDLL(str(path)))
    finally:
        loop.quit()
        thread.join()
        for obj in exported:
            obj.remove_from_connection()


if __name__ == "__main__":
    main()
