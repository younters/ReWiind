"""Experimental single Wii Remote host for ReWiind on Linux.

Use with a dedicated Bluetooth USB adapter only. Library and game receive
standard HID reports. Neither one resets the physical link at handoff.
"""
import argparse
import asyncio
import contextlib
import logging
import os
from pathlib import Path
import socket
import tempfile
import time

from bumble.device import Device, DeviceConfiguration
from bumble.hid import Host
from bumble.transport import open_transport

NAMES = ("Nintendo RVL-CNT-01", "Nintendo RVL-CNT-01-TR")
SEARCH, READY, TIMEOUT, FAILED = 1, 4, 5, 12


def transport_for(key):
    vid_pid, _, port = key.partition("@")
    matches = []
    for path in Path("/sys/bus/usb/devices").iterdir():
        try:
            identity = (path / "idVendor").read_text().strip() + ":" + (path / "idProduct").read_text().strip()
        except OSError:
            continue
        if identity == vid_pid:
            matches.append(path)
    if len(matches) != 1 or matches[0].name != port:
        raise RuntimeError("Expected exactly one matching USB adapter on the chosen port")
    interface = Path(str(matches[0]) + ":1.0")
    if (interface / "bInterfaceClass").read_text().strip() != "e0":
        raise RuntimeError("Not a Bluetooth adapter")
    if (interface / "driver").resolve().name not in ("btusb", "driver"):
        raise RuntimeError("The adapter is already in use")
    if list(interface.glob("bluetooth/hci*/hci*:*")):
        raise RuntimeError("Disconnect devices using this adapter first")
    return "usb:" + vid_pid


class Radio:
    def __init__(self, device):
        self.device = device
        self.clients = []
        self.retry = None
        self.peer = None
        self.stopping = False
        self.name = None
        self.host = Host(device)
        self.host.on(self.host.EVENT_INTERRUPT_DATA, self.input)
        self.searching = asyncio.Lock()
        self.last = 0
        self.count = 0

    def notify(self, message):
        if not self.clients:
            return
        client = self.clients[-1]
        try:
            client.send(message)
        except BlockingIOError:
            # A stalled game must not tear down a live radio link.
            logging.warning("HID subscriber queue full")
        except OSError:
            logging.info("HID subscriber closed")

    def input(self, data):
        if self.name and data[:1] == b'\xa1' and 1 < len(data) <= 65:
            now = time.monotonic()
            if self.last and now - self.last > .08:
                logging.info("Remote report gap_ms=%.1f start_ms=%d", 1000 * (now - self.last), self.last * 1000)
            self.last = now
            self.count += 1
            if self.count == 1:
                logging.info("First Remote input")
            self.notify(b'\x02' + data[1:])

    def announce(self):
        if self.name:
            self.notify(b'\x01' + self.name.encode() + b'\x001')

    def disconnected(self, reason):
        logging.info("Remote disconnected, reason 0x%02x after %d reports", reason, self.count)
        if (not self.stopping and self.name and self.peer and self.count
                and reason in (8, 0x22) and (not self.retry or self.retry.done())):
            self.retry = asyncio.create_task(self.reconnect(self.peer, self.name))
        self.name = None
        self.notify(b'\x03')

    async def reconnect(self, peer, name):
        await asyncio.sleep(1)
        async with self.searching:
            if self.name or self.stopping:
                return
            try:
                await asyncio.wait_for(self.open_channels(peer, name), 8)
            except Exception as exc:
                logging.info("Reconnect failed (%s). Select Sync Wii Remote to retry.", type(exc).__name__)

    async def connect(self):
        # A Remote in sync mode advertises a gamepad/joystick device class.
        candidates = asyncio.Queue()
        def found(address, cod, *_):
            if (cod & 0x1f00) == 0x0500:
                candidates.put_nowait(address)

        self.device.on(self.device.EVENT_INQUIRY_RESULT, found)
        try:
            while True:
                await self.device.start_discovery()
                try:
                    address = await candidates.get()
                finally:
                    await self.device.stop_discovery()
                try:
                    name = await asyncio.wait_for(self.device.request_remote_name(address), 4)
                except Exception as exc:
                    logging.info("Remote name unavailable (%s)", type(exc).__name__)
                    continue
                if name in NAMES:
                    break
        finally:
            self.device.remove_listener(self.device.EVENT_INQUIRY_RESULT, found)
        logging.info("Found %s", name)
        await self.open_channels(address, name)

    async def open_channels(self, address, name):
        connection = await self.device.connect_classic(address, timeout=6)
        connection.on(connection.EVENT_DISCONNECTION, self.disconnected)
        try:
            await self.host.connect_control_channel()
            await self.host.connect_interrupt_channel()
        except BaseException:
            with contextlib.suppress(Exception):
                await asyncio.wait_for(connection.disconnect(), 2)
            raise
        self.last = self.count = 0
        self.name = name
        self.peer = address
        self.announce()
        logging.info("Remote HID channels open")

    async def sync(self, client):
        async with self.searching:
            if not self.name:
                client.send(bytes([SEARCH]))
                try:
                    await asyncio.wait_for(self.connect(), 25)
                except TimeoutError:
                    client.send(bytes([TIMEOUT]))
                    return
                except Exception:
                    logging.exception("Remote connection failed")
                    client.send(bytes([FAILED]))
                    return
            client.send(bytes([READY]))

    async def serve(self, client):
        loop = asyncio.get_running_loop()
        try:
            kind = await loop.sock_recv(client, 1)
            if kind == b'S':
                task = asyncio.create_task(self.sync(client))
                try:
                    await loop.sock_recv(client, 1)
                finally:
                    task.cancel()
                    with contextlib.suppress(asyncio.CancelledError):
                        await task
            elif kind == b'R':
                if self.clients and self.name:
                    self.notify(b'\x03')
                self.clients.append(client)
                self.announce()
                while packet := await loop.sock_recv(client, 65):
                    if self.name and self.clients[-1] is client and len(packet) <= 64:
                        self.host.send_data(packet)
        except OSError:
            pass
        finally:
            if client in self.clients:
                current = self.clients[-1] is client
                self.clients.remove(client)
                if current:
                    self.announce()
            client.close()

    async def listen(self, server):
        jobs = set()
        try:
            while True:
                client, _ = await asyncio.get_running_loop().sock_accept(server)
                client.setblocking(False)
                task = asyncio.create_task(self.serve(client))
                jobs.add(task)
                task.add_done_callback(jobs.discard)
        finally:
            self.stopping = True
            if self.retry:
                jobs.add(self.retry)
            for task in list(jobs):
                task.cancel()
            await asyncio.gather(*jobs, return_exceptions=True)


async def main(args):
    config = DeviceConfiguration(name="ReWiind", classic_enabled=True, le_enabled=False,
                                 classic_accept_any=False, discoverable=False, connectable=False)
    async with await open_transport(transport_for(args.adapter)) as transport:
        device = Device.from_config_with_hci(config, transport.source, transport.sink)
        radio = Radio(device)
        await asyncio.wait_for(device.power_on(), 10)
        try:
            if args.probe:
                await device.start_discovery()
                await asyncio.sleep(1)
                await device.stop_discovery()
                logging.info("Classic discovery started and stopped")
                return
            with tempfile.TemporaryDirectory(prefix="rewiind-radio-") as root:
                path = str(Path(root) / "reports")
                with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as server:
                    server.bind(path)
                    server.listen(8)
                    server.setblocking(False)
                    server_task = asyncio.create_task(radio.listen(server))
                    try:
                        child = await asyncio.create_subprocess_exec(
                            args.binary, "home", "--real-remotes",
                            env=dict(os.environ, REWIIND_REMOTE_SOCKET=path))
                        return await child.wait()
                    finally:
                        server_task.cancel()
                        with contextlib.suppress(asyncio.CancelledError):
                            await server_task
        finally:
            await asyncio.wait_for(device.power_off(), 5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adapter", required=True, help="VID:PID@USB-port")
    parser.add_argument("--binary", default="rewiind")
    parser.add_argument("--probe", action="store_true")
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(message)s")
    raise SystemExit(asyncio.run(main(parser.parse_args())))
