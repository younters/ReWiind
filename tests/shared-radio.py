"""Exercise the native Linux transport and process handoff without USB hardware."""
import asyncio
import ctypes as c
import os
from pathlib import Path
import runpy
import shlex
import socket
import subprocess
import tempfile
from unittest.mock import Mock

ROOT = Path(__file__).resolve().parents[1]
module = runpy.run_path(str(ROOT / "scripts/linux/shared-radio.py"))
Radio = module["Radio"]


async def test(folder):
    from bumble import hci
    host = module["ClassicHost"]()
    # Replay the old Remote's standalone hint on both HID channels.
    received = []
    host.on("l2cap_pdu", lambda handle, cid, pdu: received.append(pdu))
    link = Mock(handle=1)
    for channel in (0x40, 0x41):
        request = bytes([4, 1, 8, 0, channel, 0, 0, 0]) + bytes.fromhex("80 02 20 03")
        host.on_l2cap_pdu(link, 1, request)
        assert received[-1] == bytes([4, 1, 4, 0, channel, 0, 0, 0])
        host.on_l2cap_pdu(link, channel, request)
        assert received[-1] == request
        mtu = request[:8] + bytes.fromhex("01 02 a0 02")
        host.on_l2cap_pdu(link, 1, mtu)
        assert received[-1] == mtu

    device = module["ClassicDevice"](host=host)
    answers = []
    device.on(device.EVENT_INQUIRY_RESULT, lambda addr, cod, *_: answers.append(cod))
    event = hci.HCI_Inquiry_Result_Event([hci.Address.ANY], [1], [0], [0], [0x2504], [0])
    host.on_hci_event_packet(hci.HCI_Packet.from_bytes(bytes(event)))
    assert answers == [0x2504]

    # Misclassified models are eligible, unrelated devices never get a connection.
    from unittest.mock import AsyncMock
    # Match the five inquiry parameters observed during console SYNC.
    console = module["ClassicDevice"]()
    console.send_sync_command = AsyncMock()
    console.send_async_command = AsyncMock()
    await console.start_discovery()
    inquiry = console.send_async_command.await_args.args[0]
    assert bytes(inquiry)[-5:] == bytes.fromhex("00 8b 9e 04 00")
    simulated = Radio(device)
    device.start_discovery = AsyncMock(side_effect=lambda: [
        device.emit(device.EVENT_INQUIRY_RESULT, addr, 0, None, 0)
        for addr in ("other", "remote")])
    device.stop_discovery = AsyncMock()
    device.request_remote_name = AsyncMock(side_effect=["Other", "Nintendo RVL-CNT-01"])
    simulated.open_channels = AsyncMock()
    await asyncio.wait_for(simulated.connect(), 1)
    simulated.open_channels.assert_awaited_once_with("remote", "Nintendo RVL-CNT-01", pairing=True)
    # A lost live link retries the same peer with its in-memory bond.
    # A fresh red-button search must use legacy pairing instead.
    device = module["ClassicDevice"](host=module["ClassicHost"]())
    recovery = Radio(device)
    conn = Mock()
    conn.authenticate = AsyncMock()
    device.connect_classic = AsyncMock(return_value=conn)
    recovery.host.connect_control_channel = AsyncMock()
    recovery.host.connect_interrupt_channel = AsyncMock()
    modes = []
    async def authenticate():
        modes.append(device.pairing_peer)
    conn.authenticate.side_effect = authenticate
    await recovery.open_channels("remote", "Nintendo RVL-CNT-01", pairing=True)
    assert device.pairing_peer is None
    recovery.input(b"\xa1\x30\x00\x08")
    device.connect_classic.side_effect = [ConnectionError(), conn]
    recovery.disconnected(8)
    assert recovery.name is None
    await asyncio.wait_for(recovery.retry, 5)
    assert device.connect_classic.await_count == 3
    assert modes == ["remote", None]
    assert recovery.name == "Nintendo RVL-CNT-01"
    assert recovery.host.connect_interrupt_channel.await_count == 2
    recovery.input(b"\xa1\x30\x00\x08")
    recovery.disconnected(0x16)
    assert recovery.retry.done()

    flags = subprocess.check_output(["pkg-config", "--cflags", "--libs", "gio-2.0"], text=True)
    output = folder / "radio.so"
    subprocess.run(["cc", "-std=gnu17", "-fPIC", "-shared", "-Wall", "-Werror",
                    ROOT / "blood/pkg/desktop/remote_socket.c",
                    ROOT / "blood/pkg/screens/remote_search.c", "-o", output, *shlex.split(flags)], check=True)
    native = c.CDLL(str(output))
    start = native.rewiind_desktop_radio_start
    stop = native.rewiind_desktop_radio_stop
    send = native.rewiind_desktop_radio_send
    receive = native.rewiind_desktop_radio_poll
    command = native.rewiind_screens_remote_command
    state = native.rewiind_screens_remote_state
    send.restype = c.c_bool
    path = str(folder / "reports")
    os.environ.pop("REWIIND_REMOTE_SOCKET", None)
    assert start() == 1
    os.environ["REWIIND_REMOTE_SOCKET"] = path
    assert start() == 0
    server = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
    server.bind(path)
    server.setblocking(False)
    server.listen(4)
    radio = Radio(Mock())
    radio.host.send_data = Mock()

    async def connect():
        radio.name = "Nintendo RVL-CNT-01"
        radio.announce()

    radio.connect = connect
    worker = asyncio.create_task(radio.listen(server))
    line = c.c_uint32()
    size = c.c_uint64()
    data = c.create_string_buffer(128)

    async def check(handle, kind, expected):
        for _ in range(100):
            got = receive(handle, c.byref(line), data, len(data), c.byref(size))
            if got:
                assert got == kind and line.value == 1 and data.raw[:size.value] == expected
                return
            await asyncio.sleep(.002)
        raise AssertionError("Missing radio event")

    library = start()
    assert library >= 2
    command(1, 0)
    attached = b"Nintendo RVL-CNT-01\x001"
    await check(library, 1, attached)
    assert state((c.c_uint32 * 4)(), 4) == 4
    command(0, 0)
    radio.input(b'\xa1\x30\x00\x08')
    await check(library, 2, b'\x30\x00\x08')
    game = start()
    await check(library, 3, b'')
    await check(game, 1, attached)
    assert send(game, 1, b'\x11\x10', 2)
    await asyncio.sleep(.02)
    radio.host.send_data.assert_called_once_with(b'\x11\x10')
    stop(game)
    await check(library, 1, attached)
    radio.disconnected(8)
    await check(library, 3, b'')
    command(1, 0)
    await check(library, 1, attached)
    command(0, 0)
    stop(library)
    worker.cancel()
    await asyncio.gather(worker, return_exceptions=True)
    server.close()
    print("Library input, game handoff, output reports, return and reconnect passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        asyncio.run(test(Path(directory)))
