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
from bumble import hci, utils
from bumble.hid import Host
from bumble.host import Host as HciHost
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


class ClassicHost(HciHost):
    def send_hci_packet(self, packet):
        # Use the legacy Classic first-fragment flag on the dedicated adapter.
        if isinstance(packet, hci.HCI_AclDataPacket) and packet.pb_flag == 0:
            packet.pb_flag = 2
        super().send_hci_packet(packet)

    def on_l2cap_pdu(self, connection, cid, pdu):
        # RVL-CNT-01 sends an optional type-0 hint (80 02 20 03).
        # Bumble rejects it as UNKNOWN_OPTIONS and the Remote never retries.
        # Strip only this standalone hint from a complete Configure Request.
        if (cid == 1 and len(pdu) == 12 and pdu[0] == 4
                and pdu[2:4] == b"\x08\x00"
                and pdu[6:] == bytes.fromhex("00 00 80 02 20 03")):
            logging.info("Ignoring optional Wii Remote configuration hint")
            pdu = pdu[:2] + b"\x04\x00" + pdu[4:8]
        super().on_l2cap_pdu(connection, cid, pdu)

    # Bumble 0.0.236 handles extended and RSSI results but does not forward
    # the plain Inquiry Result event (0x02) used in standard inquiry mode.
    def on_hci_inquiry_result_event(self, event):
        for address, cod in zip(event.bd_addr, event.class_of_device):
            self.emit("inquiry_result", address, cod, b"", 0)


class ClassicDevice(Device):
    pairing_peer = None

    async def get_link_key(self, address):
        if address == self.pairing_peer:
            return None
        return await super().get_link_key(address)

    def on_pin_code_request(self, address):
        if self.pairing_peer is None or address != self.pairing_peer:
            return super().on_pin_code_request(address)
        # Red-button pairing uses the host's public Bluetooth address in
        # controller byte order. It is a binary field, not a UTF-8 string.
        logging.info("Handling Wii Remote legacy pairing")
        utils.AsyncRunner.spawn(self.send_sync_command(
            hci.HCI_PIN_Code_Request_Reply_Command(
                bd_addr=address, pin_code_length=6, pin_code=bytes(self.public_address))))

    async def start_discovery(self, auto_restart=True):
        # Keep auto-restarts in the same mode as the initial inquiry.
        await self.send_sync_command(hci.HCI_Write_Inquiry_Mode_Command(
            inquiry_mode=hci.HCI_INQUIRY_WITH_RSSI_MODE))
        await self.send_async_command(hci.HCI_Inquiry_Command(
            lap=hci.HCI_LIMITED_DEDICATED_INQUIRY_LAP, inquiry_length=4, num_responses=0))
        self.auto_restart_inquiry = auto_restart
        self.discovering = True
        logging.info("Limited inquiry started (RSSI, 5.12 seconds)")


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
        self.last_status = 0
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
            if os.getenv("REWIIND_INPUT_TIMING") and now - self.last_status >= 10:
                self.last_status = now
                logging.info("Remote reports=%d subscribers=%d at_ms=%d",
                             self.count, len(self.clients), now * 1000)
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
        # A sleeping Remote may only become reachable after a button press.
        # Release the lock between attempts so manual SYNC takes priority.
        for attempt in range(1, 4):
            await asyncio.sleep(1)
            async with self.searching:
                if self.name or self.stopping:
                    return
                try:
                    await asyncio.wait_for(self.open_channels(peer, name), 8)
                    return
                except Exception as exc:
                    logging.info("Reconnect %d/3 failed (%s)", attempt, type(exc).__name__)
        logging.info("Select Sync Wii Remote to retry.")

    async def connect(self):
        # Prioritize HID devices, but require the exact model name for all classes.
        candidates = asyncio.PriorityQueue()
        checked = set()
        answers = peripherals = 0
        def found(address, cod, *_):
            nonlocal answers, peripherals
            answers += 1
            if (cod & 0x1f00) == 0x0500:
                peripherals += 1
            if address not in checked:
                checked.add(address)
                logging.info("Checking model (device class 0x%06x)", cod)
                candidates.put_nowait(((cod & 0x1f00) != 0x0500, answers, address))

        self.device.on(self.device.EVENT_INQUIRY_RESULT, found)
        try:
            while True:
                if candidates.empty():
                    await self.device.start_discovery()
                    try:
                        _, _, address = await candidates.get()
                    finally:
                        await self.device.stop_discovery()
                else:
                    _, _, address = candidates.get_nowait()
                try:
                    name = await asyncio.wait_for(self.device.request_remote_name(address), 4)
                except Exception as exc:
                    checked.discard(address)
                    logging.info("Remote name unavailable (%s)", type(exc).__name__)
                    continue
                if name in NAMES:
                    break
                logging.info("Device name did not match a Wii Remote")
        finally:
            self.device.remove_listener(self.device.EVENT_INQUIRY_RESULT, found)
            logging.info("Search ended with %d replies, %d peripheral replies", answers, peripherals)
        logging.info("Found %s", name)
        await self.open_channels(address, name, pairing=True)

    async def open_channels(self, address, name, pairing=False):
        logging.info("Opening Classic link")
        connection = await self.device.connect_classic(address, timeout=6)
        connection.on(connection.EVENT_DISCONNECTION, self.disconnected)
        try:
            logging.info("Classic link open, authenticating")
            self.device.pairing_peer = address if pairing else None
            try:
                await asyncio.wait_for(connection.authenticate(), 6)
            finally:
                self.device.pairing_peer = None
            logging.info("Authenticated, opening control channel")
            await asyncio.wait_for(self.host.connect_control_channel(), 5)
            logging.info("Control ready, opening interrupt channel")
            await asyncio.wait_for(self.host.connect_interrupt_channel(), 5)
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
                if self.retry and not self.retry.done():
                    self.retry.cancel()
                    await asyncio.gather(self.retry, return_exceptions=True)
                client.send(bytes([SEARCH]))
                try:
                    await asyncio.wait_for(self.connect(), 25)
                except TimeoutError:
                    logging.info("Search timed out")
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
    # Match the console's Classic page scan and device class. Keep unsolicited
    # peers out: this host connects only to a Remote identified during SYNC.
    config = DeviceConfiguration(name="Wii", class_of_device=0x000448,
                                 classic_enabled=True, le_enabled=False,
                                 classic_interlaced_scan_enabled=True,
                                 classic_accept_any=False, discoverable=False, connectable=True)
    async with await open_transport(transport_for(args.adapter)) as transport:
        host = ClassicHost(controller_source=transport.source, controller_sink=transport.sink)
        device = ClassicDevice(config=config, host=host)
        radio = Radio(device)
        await asyncio.wait_for(device.power_on(), 10)
        logging.info("Dedicated Bluetooth adapter ready")
        try:
            if args.probe:
                cod = await device.send_sync_command(hci.HCI_Read_Class_Of_Device_Command())
                page = await device.send_sync_command(hci.HCI_Read_Page_Scan_Type_Command())
                logging.info("Device class 0x%06x, page scan type %d, connectable=%s",
                             cod.class_of_device, page.page_scan_type, device.connectable)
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
