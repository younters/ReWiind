use super::{Adapter, DEFAULT_ADDRESS, Notice};

const ADDRESS: [u8; 6] = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06];
const ADDRESS_LE: [u8; 6] = [0x06, 0x05, 0x04, 0x03, 0x02, 0x01];

fn command_packet(opcode: u16, parameters: &[u8]) -> Vec<u8> {
    let mut packet = vec![opcode as u8, (opcode >> 8) as u8, parameters.len() as u8];
    packet.extend(parameters);
    packet
}

fn check(opcode: u16, parameters: &[u8], expected: &[u8]) {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    assert_eq!(
        adapter.command(1_000, &command_packet(opcode, parameters)),
        Vec::new()
    );
    assert_eq!(adapter.next_time(), Some(1_100));
    assert_eq!(adapter.take_event(1_099), None);
    assert_eq!(adapter.take_event(1_100), Some(expected.to_vec()));
    assert_eq!(adapter.next_time(), None);
    assert_eq!(adapter.take_event(1_100), None);
}

fn take(adapter: &mut Adapter, now: u64) -> Vec<u8> {
    adapter.take_event(now).expect("event should be ready")
}

fn write_one_key(adapter: &mut Adapter, now: u64, address: [u8; 6], key: [u8; 16]) {
    let mut parameters = vec![1];
    parameters.extend(ADDRESS_LE);
    parameters[1..7].copy_from_slice(&packet_address(address));
    parameters.extend(key);
    assert_eq!(
        adapter.command(now, &command_packet(0x0C11, &parameters)),
        Vec::new()
    );
    assert_eq!(
        take(adapter, now + 100),
        vec![0x0E, 0x05, 0x01, 0x11, 0x0C, 0x00, 0x01]
    );
}

fn packet_address(address: [u8; 6]) -> [u8; 6] {
    [
        address[5], address[4], address[3], address[2], address[1], address[0],
    ]
}

#[test]
fn simple_command_complete_events_match_the_command_table() {
    check(
        0x0C01,
        &[1, 2, 3, 4, 5, 6, 7, 8],
        &[0x0E, 0x04, 0x01, 0x01, 0x0C, 0x00],
    );
    check(0x0C05, &[0xA5], &[0x0E, 0x04, 0x01, 0x05, 0x0C, 0x00]);
    check(0x0C09, &[], &[0x0E, 0x05, 0x01, 0x09, 0x0C, 0x00, 0x00]);
    check(0x0C0A, &[1], &[0x0E, 0x04, 0x01, 0x0A, 0x0C, 0x00]);
    check(
        0x0C0D,
        &[6, 5, 4, 3, 2, 1, 0],
        &[0x0E, 0x08, 0x01, 0x0D, 0x0C, 0x00, 0xFF, 0x00, 0x00, 0x00],
    );
    check(
        0x0C12,
        &[6, 5, 4, 3, 2, 1, 0],
        &[0x0E, 0x06, 0x01, 0x12, 0x0C, 0x00, 0x00, 0x00],
    );
    check(0x0C13, &[0x5A; 248], &[0x0E, 0x04, 0x01, 0x13, 0x0C, 0x00]);
    let mut read_name = vec![0x0E, 0xFC, 0x01, 0x14, 0x0C, 0x00];
    read_name.extend([0; 248]);
    check(0x0C14, &[], &read_name);
    check(0x0C16, &[0x34, 0x12], &[0x0E, 0x04, 0x01, 0x16, 0x0C, 0x00]);
    check(0x0C18, &[0x78, 0x56], &[0x0E, 0x04, 0x01, 0x18, 0x0C, 0x00]);
    check(0x0C19, &[], &[0x0E, 0x05, 0x01, 0x19, 0x0C, 0x00, 0x00]);
    check(0x0C1A, &[3], &[0x0E, 0x04, 0x01, 0x1A, 0x0C, 0x00]);
    check(0x0C1C, &[1, 2, 3, 4], &[0x0E, 0x04, 0x01, 0x1C, 0x0C, 0x00]);
    check(0x0C1E, &[5, 6, 7, 8], &[0x0E, 0x04, 0x01, 0x1E, 0x0C, 0x00]);
    check(0x0C20, &[1], &[0x0E, 0x04, 0x01, 0x20, 0x0C, 0x00]);
    check(0x0C22, &[2], &[0x0E, 0x04, 0x01, 0x22, 0x0C, 0x00]);
    check(
        0x0C23,
        &[],
        &[0x0E, 0x07, 0x01, 0x23, 0x0C, 0x00, 0x00, 0x00, 0x00],
    );
    check(
        0x0C24,
        &[0x11, 0x22, 0x33],
        &[0x0E, 0x04, 0x01, 0x24, 0x0C, 0x00],
    );
    check(0x0C26, &[0x60, 0x00], &[0x0E, 0x04, 0x01, 0x26, 0x0C, 0x00]);
    check(0x0C31, &[1], &[0x0E, 0x04, 0x01, 0x31, 0x0C, 0x00]);
    check(
        0x0C33,
        &[1, 2, 3, 4, 5, 6, 7],
        &[0x0E, 0x04, 0x01, 0x33, 0x0C, 0x00],
    );
    check(0x0C3A, &[0xCC], &[0x0E, 0x04, 0x01, 0x3A, 0x0C, 0x00]);
    check(0x0C43, &[1], &[0x0E, 0x04, 0x01, 0x43, 0x0C, 0x00]);
    check(0x0C45, &[2], &[0x0E, 0x04, 0x01, 0x45, 0x0C, 0x00]);
    check(0x0C47, &[1], &[0x0E, 0x04, 0x01, 0x47, 0x0C, 0x00]);
    check(0x080F, &[0x34, 0x12], &[0x0E, 0x04, 0x01, 0x0F, 0x08, 0x00]);
}

#[test]
fn informational_reads_and_vendor_commands_match_the_command_table() {
    check(
        0x1001,
        &[],
        &[
            0x0E, 0x0C, 0x01, 0x01, 0x10, 0x00, 0x03, 0x0A, 0x04, 0x03, 0x0F, 0x00, 0x61, 0x20,
        ],
    );
    check(
        0x1003,
        &[],
        &[
            0x0E, 0x0C, 0x01, 0x03, 0x10, 0x00, 0xFF, 0xFF, 0x8D, 0xFE, 0x9B, 0xF9, 0x00, 0x80,
        ],
    );
    check(
        0x1005,
        &[],
        &[
            0x0E, 0x0B, 0x01, 0x05, 0x10, 0x00, 0x53, 0x01, 0x40, 0x0A, 0x00, 0x00, 0x00,
        ],
    );
    check(
        0x1009,
        &[],
        &[
            0x0E, 0x0A, 0x01, 0x09, 0x10, 0x00, 0x52, 0x4F, 0x50, 0x7D, 0x1A, 0x00,
        ],
    );
    check(0xFC00, &[], &[0x0E, 0x04, 0x01, 0x00, 0xFC, 0x00]);
    check(0xFC4C, &[], &[0x0E, 0x04, 0x01, 0x4C, 0xFC, 0x00]);
    check(0xFC4F, &[], &[0x0E, 0x04, 0x01, 0x4F, 0xFC, 0x00]);
    check(0xFC5A, &[], &[0x0E, 0x04, 0x01, 0x5A, 0xFC, 0x00]);
}

#[test]
fn status_commands_and_connection_handle_errors_match_the_table() {
    check(
        0x0406,
        &[0x34, 0x12, 0x01],
        &[0x0F, 0x04, 0x02, 0x01, 0x06, 0x04],
    );
    check(
        0x0409,
        &[6, 5, 4, 3, 2, 1, 0],
        &[0x0F, 0x04, 0x02, 0x01, 0x09, 0x04],
    );
    check(
        0x040A,
        &[6, 5, 4, 3, 2, 1, 1],
        &[0x0F, 0x04, 0x02, 0x01, 0x0A, 0x04],
    );
    check(0x041B, &[0x34, 0x12], &[0x0F, 0x04, 0x02, 0x01, 0x1B, 0x04]);
    check(0x041D, &[0x34, 0x12], &[0x0F, 0x04, 0x02, 0x01, 0x1D, 0x04]);
    check(
        0x0C2D,
        &[0x34, 0x12, 0],
        &[0x0E, 0x07, 0x01, 0x2D, 0x0C, 0x02, 0x34, 0x12, 0x00],
    );
    check(
        0x0C37,
        &[0x34, 0x12, 0x20, 0x00],
        &[0x0E, 0x06, 0x01, 0x37, 0x0C, 0x02, 0x34, 0x12],
    );
    check(
        0x080D,
        &[0x34, 0x12, 0x0F, 0x00],
        &[0x0E, 0x06, 0x01, 0x0D, 0x08, 0x02, 0x34, 0x12],
    );
}

#[test]
fn link_key_and_pin_replies_return_the_reversed_address() {
    let mut link_key = ADDRESS_LE.to_vec();
    link_key.extend([0xA5; 16]);
    check(
        0x040B,
        &link_key,
        &[
            0x0E, 0x0A, 0x01, 0x0B, 0x04, 0x00, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01,
        ],
    );
    check(
        0x040C,
        &ADDRESS_LE,
        &[
            0x0E, 0x0A, 0x01, 0x0C, 0x04, 0x00, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01,
        ],
    );
    let mut pin = ADDRESS_LE.to_vec();
    pin.extend([4, 1, 2, 3, 4]);
    pin.extend([0; 12]);
    check(
        0x040D,
        &pin,
        &[
            0x0E, 0x0A, 0x01, 0x0D, 0x04, 0x00, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01,
        ],
    );
    check(
        0x040E,
        &ADDRESS_LE,
        &[
            0x0E, 0x0A, 0x01, 0x0E, 0x04, 0x00, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01,
        ],
    );
}

#[test]
fn inquiry_has_status_and_delayed_completion() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    assert_eq!(
        adapter.command(1_000, &command_packet(0x0401, &[0x33, 0x8B, 0x9E, 2, 0])),
        Vec::new()
    );
    assert_eq!(adapter.next_time(), Some(1_100));
    assert_eq!(
        take(&mut adapter, 1_100),
        vec![0x0F, 0x04, 0x00, 0x01, 0x01, 0x04]
    );
    assert_eq!(adapter.next_time(), Some(2_561_100));
    assert_eq!(adapter.take_event(2_561_099), None);
    assert_eq!(take(&mut adapter, 2_561_100), vec![0x01, 0x01, 0x00]);
}

#[test]
fn zero_inquiry_length_counts_as_one_and_repeat_is_rejected() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    let inquiry = command_packet(0x0401, &[0x33, 0x8B, 0x9E, 0, 1]);
    adapter.command(0, &inquiry);
    assert_eq!(
        take(&mut adapter, 100),
        vec![0x0F, 0x04, 0x00, 0x01, 0x01, 0x04]
    );
    adapter.command(10, &inquiry);
    assert_eq!(
        take(&mut adapter, 110),
        vec![0x0F, 0x04, 0x0C, 0x01, 0x01, 0x04]
    );
    assert_eq!(adapter.next_time(), Some(1_280_100));
    assert_eq!(take(&mut adapter, 1_280_100), vec![0x01, 0x01, 0x00]);
}

#[test]
fn inquiry_cancel_removes_completion_and_reports_when_idle() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    adapter.command(0, &command_packet(0x0401, &[0x33, 0x8B, 0x9E, 8, 1]));
    assert_eq!(
        take(&mut adapter, 100),
        vec![0x0F, 0x04, 0x00, 0x01, 0x01, 0x04]
    );
    adapter.command(200, &command_packet(0x0402, &[]));
    assert_eq!(
        take(&mut adapter, 300),
        vec![0x0E, 0x04, 0x01, 0x02, 0x04, 0x00]
    );
    assert_eq!(adapter.next_time(), None);

    adapter.command(400, &command_packet(0x0402, &[]));
    assert_eq!(
        take(&mut adapter, 500),
        vec![0x0E, 0x04, 0x01, 0x02, 0x04, 0x0C]
    );

    adapter.command(600, &command_packet(0x0401, &[0x33, 0x8B, 0x9E, 1, 1]));
    assert_eq!(
        take(&mut adapter, 700),
        vec![0x0F, 0x04, 0x00, 0x01, 0x01, 0x04]
    );
}

#[test]
fn create_connection_times_out_with_exact_event_bytes() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    let mut parameters = ADDRESS_LE.to_vec();
    parameters.extend([0x18, 0xCC, 0, 0, 0, 0, 0]);
    adapter.command(1_000, &command_packet(0x0405, &parameters));
    assert_eq!(
        take(&mut adapter, 1_100),
        vec![0x0F, 0x04, 0x00, 0x01, 0x05, 0x04]
    );
    assert_eq!(adapter.next_time(), Some(5_121_100));
    assert_eq!(
        take(&mut adapter, 5_121_100),
        vec![
            0x03, 0x0B, 0x04, 0x00, 0x00, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x01, 0x00,
        ]
    );
}

#[test]
fn create_cancel_replaces_only_the_matching_pending_completion() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    let mut create = ADDRESS_LE.to_vec();
    create.extend([0; 7]);
    adapter.command(0, &command_packet(0x0405, &create));
    assert_eq!(
        take(&mut adapter, 100),
        vec![0x0F, 0x04, 0x00, 0x01, 0x05, 0x04]
    );

    adapter.command(200, &command_packet(0x0408, &ADDRESS_LE));
    assert_eq!(
        take(&mut adapter, 300),
        vec![
            0x0E, 0x0A, 0x01, 0x08, 0x04, 0x00, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01,
        ]
    );
    assert_eq!(adapter.next_time(), Some(400));
    assert_eq!(
        take(&mut adapter, 400),
        vec![
            0x03, 0x0B, 0x02, 0x00, 0x00, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x01, 0x00,
        ]
    );
    assert_eq!(adapter.next_time(), None);

    adapter.command(500, &command_packet(0x0408, &ADDRESS_LE));
    assert_eq!(
        take(&mut adapter, 600),
        vec![
            0x0E, 0x0A, 0x01, 0x08, 0x04, 0x02, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01,
        ]
    );
}

#[test]
fn remote_name_request_has_its_delayed_248_byte_name() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    let mut parameters = ADDRESS_LE.to_vec();
    parameters.extend([1, 2, 0, 0]);
    adapter.command(0, &command_packet(0x0419, &parameters));
    assert_eq!(
        take(&mut adapter, 100),
        vec![0x0F, 0x04, 0x00, 0x01, 0x19, 0x04]
    );
    assert_eq!(adapter.next_time(), Some(5_120_100));
    let mut expected = vec![0x07, 0xFF, 0x04, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01];
    expected.extend([0; 248]);
    assert_eq!(take(&mut adapter, 5_120_100), expected);
}

#[test]
fn host_completed_packets_has_no_event() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    assert_eq!(
        adapter.command(50, &command_packet(0x0C35, &[1])),
        Vec::new()
    );
    assert_eq!(adapter.next_time(), None);
    assert_eq!(adapter.take_event(u64::MAX), None);
}

#[test]
fn event_mask_is_stored_without_filtering_events() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    adapter.command(0, &command_packet(0x0C01, &[0; 8]));
    assert_eq!(
        take(&mut adapter, 100),
        vec![0x0E, 0x04, 0x01, 0x01, 0x0C, 0x00]
    );
    adapter.command(200, &command_packet(0x1009, &[]));
    assert_eq!(
        take(&mut adapter, 300),
        vec![
            0x0E, 0x0A, 0x01, 0x09, 0x10, 0x00, 0x52, 0x4F, 0x50, 0x7D, 0x1A, 0x00,
        ]
    );
}

#[test]
fn writes_update_public_state_and_reads_return_all_bytes() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    adapter.command(0, &command_packet(0x0C1A, &[2]));
    assert_eq!(
        take(&mut adapter, 100),
        vec![0x0E, 0x04, 0x01, 0x1A, 0x0C, 0x00]
    );
    assert_eq!(adapter.scan_enable(), 2);
    adapter.command(200, &command_packet(0x0C19, &[]));
    assert_eq!(
        take(&mut adapter, 300),
        vec![0x0E, 0x05, 0x01, 0x19, 0x0C, 0x00, 0x02]
    );

    adapter.command(400, &command_packet(0x0C24, &[0x11, 0x22, 0x33]));
    assert_eq!(
        take(&mut adapter, 500),
        vec![0x0E, 0x04, 0x01, 0x24, 0x0C, 0x00]
    );
    assert_eq!(adapter.class_of_device(), [0x11, 0x22, 0x33]);
    adapter.command(600, &command_packet(0x0C23, &[]));
    assert_eq!(
        take(&mut adapter, 700),
        vec![0x0E, 0x07, 0x01, 0x23, 0x0C, 0x00, 0x11, 0x22, 0x33]
    );

    adapter.command(800, &command_packet(0x0C0A, &[1]));
    assert_eq!(
        take(&mut adapter, 900),
        vec![0x0E, 0x04, 0x01, 0x0A, 0x0C, 0x00]
    );
    adapter.command(1_000, &command_packet(0x0C09, &[]));
    assert_eq!(
        take(&mut adapter, 1_100),
        vec![0x0E, 0x05, 0x01, 0x09, 0x0C, 0x00, 0x01]
    );

    adapter.command(1_200, &command_packet(0x0C13, &[0xA5; 248]));
    assert_eq!(
        take(&mut adapter, 1_300),
        vec![0x0E, 0x04, 0x01, 0x13, 0x0C, 0x00]
    );
    assert_eq!(adapter.local_name(), &[0xA5; 248]);
    adapter.command(1_400, &command_packet(0x0C14, &[]));
    let mut expected = vec![0x0E, 0xFC, 0x01, 0x14, 0x0C, 0x00];
    expected.extend([0xA5; 248]);
    assert_eq!(take(&mut adapter, 1_500), expected);
}

#[test]
fn equal_ready_times_keep_creation_order_and_later_events_sort_by_time() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    adapter.command(1_000, &command_packet(0x1009, &[]));
    adapter.command(1_000, &command_packet(0x1003, &[]));
    adapter.command(900, &command_packet(0x0401, &[0x33, 0x8B, 0x9E, 1, 0]));

    assert_eq!(adapter.next_time(), Some(1_000));
    assert_eq!(
        take(&mut adapter, 1_000),
        vec![0x0F, 0x04, 0x00, 0x01, 0x01, 0x04]
    );
    assert_eq!(adapter.next_time(), Some(1_100));
    assert_eq!(
        take(&mut adapter, 1_100),
        vec![
            0x0E, 0x0A, 0x01, 0x09, 0x10, 0x00, 0x52, 0x4F, 0x50, 0x7D, 0x1A, 0x00,
        ]
    );
    assert_eq!(
        take(&mut adapter, 1_100),
        vec![
            0x0E, 0x0C, 0x01, 0x03, 0x10, 0x00, 0xFF, 0xFF, 0x8D, 0xFE, 0x9B, 0xF9, 0x00, 0x80,
        ]
    );
    assert_eq!(adapter.next_time(), Some(1_281_000));
    assert_eq!(take(&mut adapter, 1_281_000), vec![0x01, 0x01, 0x00]);
}

#[test]
fn short_packets_and_bad_parameter_lengths_report_status_12_once_per_opcode() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    assert_eq!(adapter.command(0, &[]), Vec::new());
    assert_eq!(adapter.command(0, &[0x01]), Vec::new());
    assert_eq!(adapter.counts(), &[]);
    assert_eq!(adapter.next_time(), None);

    assert_eq!(
        adapter.command(0, &[0x01, 0x0C]),
        vec![Notice::BadLength(0x0C01)]
    );
    assert_eq!(
        take(&mut adapter, 100),
        vec![0x0E, 0x04, 0x01, 0x01, 0x0C, 0x12]
    );
    assert_eq!(adapter.command(200, &[0x01, 0x0C, 0x01]), Vec::new());
    assert_eq!(
        take(&mut adapter, 300),
        vec![0x0E, 0x04, 0x01, 0x01, 0x0C, 0x12]
    );
    adapter.command(400, &[0x01, 0x0C, 0x00, 0xAA]);
    assert_eq!(
        take(&mut adapter, 500),
        vec![0x0E, 0x04, 0x01, 0x01, 0x0C, 0x12]
    );

    adapter.command(600, &command_packet(0x0406, &[0x34]));
    assert_eq!(
        take(&mut adapter, 700),
        vec![0x0E, 0x04, 0x01, 0x06, 0x04, 0x12]
    );
    adapter.command(800, &command_packet(0x0C11, &[2, 6, 5, 4, 3, 2, 1]));
    assert_eq!(
        take(&mut adapter, 900),
        vec![0x0E, 0x04, 0x01, 0x11, 0x0C, 0x12]
    );
}

#[test]
fn unknown_opcodes_are_logged_once_and_extra_parameters_are_ignored() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    assert_eq!(
        adapter.command(0, &command_packet(0x1234, &[])),
        vec![Notice::UnknownOpcode(0x1234)]
    );
    assert_eq!(
        take(&mut adapter, 100),
        vec![0x0E, 0x04, 0x01, 0x34, 0x12, 0x01]
    );
    assert_eq!(
        adapter.command(200, &command_packet(0x1234, &[1, 2, 3])),
        Vec::new()
    );
    assert_eq!(
        take(&mut adapter, 300),
        vec![0x0E, 0x04, 0x01, 0x34, 0x12, 0x01]
    );

    adapter.command(400, &command_packet(0x0C1A, &[3, 0xAA, 0xBB]));
    assert_eq!(
        take(&mut adapter, 500),
        vec![0x0E, 0x04, 0x01, 0x1A, 0x0C, 0x00]
    );
    assert_eq!(adapter.scan_enable(), 3);
}

#[test]
fn one_stored_key_can_be_read_replaced_and_deleted() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    let mut write = vec![1];
    write.extend(ADDRESS_LE);
    write.extend(0..16);
    adapter.command(0, &command_packet(0x0C11, &write));
    assert_eq!(
        take(&mut adapter, 100),
        vec![0x0E, 0x05, 0x01, 0x11, 0x0C, 0x00, 0x01]
    );
    assert_eq!(
        adapter.link_key(ADDRESS),
        Some([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15])
    );

    adapter.command(200, &command_packet(0x0C0D, &[6, 5, 4, 3, 2, 1, 0]));
    let mut returned = vec![0x15, 0x17, 0x01];
    returned.extend(ADDRESS_LE);
    returned.extend(0..16);
    assert_eq!(take(&mut adapter, 300), returned);
    assert_eq!(
        take(&mut adapter, 300),
        vec![0x0E, 0x08, 0x01, 0x0D, 0x0C, 0x00, 0xFF, 0x00, 0x01, 0x00]
    );

    let mut replace = vec![1];
    replace.extend(ADDRESS_LE);
    replace.extend([0xEE; 16]);
    adapter.command(400, &command_packet(0x0C11, &replace));
    assert_eq!(
        take(&mut adapter, 500),
        vec![0x0E, 0x05, 0x01, 0x11, 0x0C, 0x00, 0x01]
    );
    assert_eq!(adapter.link_key(ADDRESS), Some([0xEE; 16]));

    adapter.command(600, &command_packet(0x0C12, &[6, 5, 4, 3, 2, 1, 0]));
    assert_eq!(
        take(&mut adapter, 700),
        vec![0x0E, 0x06, 0x01, 0x12, 0x0C, 0x00, 0x01, 0x00]
    );
    assert_eq!(adapter.link_key(ADDRESS), None);
}

#[test]
fn reading_twelve_keys_uses_eleven_and_one_key_events() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    adapter.stored_keys.clear();
    for index in 0..12 {
        let address = [0, 0, 0, 0, 0, index];
        write_one_key(&mut adapter, u64::from(index) * 200, address, [index; 16]);
    }
    adapter.command(3_000, &command_packet(0x0C0D, &[0, 0, 0, 0, 0, 0, 1]));

    let mut first = vec![0x15, 0xF3, 0x0B];
    for index in 0..11 {
        first.extend([index, 0, 0, 0, 0, 0]);
        first.extend([index; 16]);
    }
    assert_eq!(take(&mut adapter, 3_100), first);

    let mut second = vec![0x15, 0x17, 0x01, 11, 0, 0, 0, 0, 0];
    second.extend([11; 16]);
    assert_eq!(take(&mut adapter, 3_100), second);
    assert_eq!(
        take(&mut adapter, 3_100),
        vec![0x0E, 0x08, 0x01, 0x0D, 0x0C, 0x00, 0xFF, 0x00, 0x0C, 0x00]
    );
}

#[test]
fn stored_key_overflow_writes_only_entries_that_fit() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    adapter.stored_keys.clear();
    for index in 0..254 {
        write_one_key(
            &mut adapter,
            index * 200,
            [0, 0, 0, 0, 1, index as u8],
            [index as u8; 16],
        );
    }
    let mut parameters = vec![3];
    for index in 0..3 {
        parameters.extend([index, 2, 0, 0, 0, 0]);
        parameters.extend([0xA0 + index; 16]);
    }
    adapter.command(60_000, &command_packet(0x0C11, &parameters));
    assert_eq!(
        take(&mut adapter, 60_100),
        vec![0x0E, 0x05, 0x01, 0x11, 0x0C, 0x00, 0x01]
    );
    assert_eq!(adapter.link_key([0, 0, 0, 0, 2, 0]), Some([0xA0; 16]));
    assert_eq!(adapter.link_key([0, 0, 0, 0, 2, 1]), None);
    assert_eq!(adapter.link_key([0, 0, 0, 0, 2, 2]), None);

    write_one_key(&mut adapter, 60_200, [0, 0, 0, 0, 2, 0], [0xBB; 16]);
    assert_eq!(adapter.link_key([0, 0, 0, 0, 2, 0]), Some([0xBB; 16]));
}

#[test]
fn delete_all_removes_every_key_and_returns_a_little_endian_count() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    for index in 0..3 {
        write_one_key(
            &mut adapter,
            index * 200,
            [0, 0, 0, 0, 0, index as u8],
            [index as u8; 16],
        );
    }
    adapter.command(1_000, &command_packet(0x0C12, &[0, 0, 0, 0, 0, 0, 1]));
    assert_eq!(
        take(&mut adapter, 1_100),
        vec![0x0E, 0x06, 0x01, 0x12, 0x0C, 0x00, 0x07, 0x00]
    );
    assert_eq!(adapter.link_key([0, 0, 0, 0, 0, 0]), None);
    assert_eq!(adapter.link_key([0, 0, 0, 0, 0, 1]), None);
    assert_eq!(adapter.link_key([0, 0, 0, 0, 0, 2]), None);
}

#[test]
fn reset_clears_events_and_settings_but_preserves_keys_address_and_counts() {
    let mut adapter = Adapter::new(ADDRESS);
    write_one_key(&mut adapter, 0, ADDRESS, [0x5A; 16]);
    adapter.command(200, &command_packet(0x0C1A, &[3]));
    take(&mut adapter, 300);
    adapter.command(400, &command_packet(0x0C24, &[1, 2, 3]));
    take(&mut adapter, 500);
    adapter.command(600, &command_packet(0x0C13, &[0xA5; 248]));
    take(&mut adapter, 700);
    adapter.command(800, &command_packet(0x0C0A, &[1]));
    take(&mut adapter, 900);
    adapter.command(1_000, &command_packet(0x0401, &[0x33, 0x8B, 0x9E, 8, 1]));
    adapter.command(1_000, &command_packet(0x1001, &[]));
    assert_eq!(adapter.next_time(), Some(1_100));

    adapter.command(1_050, &command_packet(0x0C03, &[]));
    assert_eq!(adapter.next_time(), Some(1_150));
    assert_eq!(
        take(&mut adapter, 1_150),
        vec![0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00]
    );
    assert_eq!(adapter.next_time(), None);
    assert_eq!(adapter.scan_enable(), 0);
    assert_eq!(adapter.class_of_device(), [0; 3]);
    assert_eq!(adapter.local_name(), &[0; 248]);
    assert_eq!(adapter.link_key(ADDRESS), Some([0x5A; 16]));
    assert_eq!(
        adapter.counts(),
        &[
            (0x0C11, 1),
            (0x0C1A, 1),
            (0x0C24, 1),
            (0x0C13, 1),
            (0x0C0A, 1),
            (0x0401, 1),
            (0x1001, 1),
            (0x0C03, 1),
        ]
    );

    adapter.command(1_200, &command_packet(0x1009, &[]));
    assert_eq!(
        take(&mut adapter, 1_300),
        vec![
            0x0E, 0x0A, 0x01, 0x09, 0x10, 0x00, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01,
        ]
    );
    adapter.command(1_400, &command_packet(0x0402, &[]));
    assert_eq!(
        take(&mut adapter, 1_500),
        vec![0x0E, 0x04, 0x01, 0x02, 0x04, 0x0C]
    );
    adapter.command(1_600, &command_packet(0x0C0D, &[0, 0, 0, 0, 0, 0, 1]));
    let mut returned = vec![0x15, 111, 5];
    for number in 1..=4 {
        returned.extend([0x50 + number, 0x4f, 0x50, 0xab, 0x17, 0]);
        returned.extend([number; 16]);
    }
    returned.extend(ADDRESS_LE);
    returned.extend([0x5A; 16]);
    assert_eq!(take(&mut adapter, 1_700), returned);
    assert_eq!(
        take(&mut adapter, 1_700),
        vec![0x0E, 0x08, 0x01, 0x0D, 0x0C, 0x00, 0xFF, 0x00, 0x05, 0x00]
    );
}

#[test]
fn command_counts_keep_first_use_order_and_include_errors() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    adapter.command(0, &command_packet(0x1009, &[]));
    adapter.command(0, &command_packet(0x1234, &[]));
    adapter.command(0, &command_packet(0x1009, &[]));
    adapter.command(0, &[0x01, 0x0C]);
    adapter.command(0, &[0xFF]);
    adapter.command(0, &command_packet(0x1234, &[]));
    assert_eq!(adapter.counts(), &[(0x1009, 2), (0x1234, 2), (0x0C01, 1)]);
}

#[test]
fn cloning_in_the_middle_of_pending_events_preserves_equality_and_behavior() {
    let mut original = Adapter::new(ADDRESS);
    original.command(0, &command_packet(0x0401, &[0x33, 0x8B, 0x9E, 1, 1]));
    let mut create = ADDRESS_LE.to_vec();
    create.extend([0; 7]);
    original.command(10, &command_packet(0x0405, &create));
    let mut cloned = original.clone();
    assert_eq!(cloned, original);
    assert_eq!(cloned.next_time(), original.next_time());
    assert_eq!(
        take(&mut original, 100),
        vec![0x0F, 0x04, 0x00, 0x01, 0x01, 0x04]
    );
    assert_eq!(
        take(&mut cloned, 100),
        vec![0x0F, 0x04, 0x00, 0x01, 0x01, 0x04]
    );
    assert_eq!(cloned, original);
    assert_eq!(take(&mut original, 110), take(&mut cloned, 110));
    assert_eq!(cloned, original);
}

#[test]
fn times_saturate_instead_of_panicking_at_u64_max() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    adapter.command(u64::MAX, &command_packet(0x1009, &[]));
    adapter.command(
        u64::MAX,
        &command_packet(0x0401, &[0x33, 0x8B, 0x9E, 0xFF, 1]),
    );
    assert_eq!(adapter.next_time(), Some(u64::MAX));
    assert!(!take(&mut adapter, u64::MAX).is_empty());
    assert!(!take(&mut adapter, u64::MAX).is_empty());
    assert_eq!(take(&mut adapter, u64::MAX), vec![0x01, 0x01, 0x00]);
}

#[test]
fn deterministic_random_packets_do_not_panic() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    let mut state = 0xD1B5_4A32_1928_7C6Du64;
    for index in 0..2_000u64 {
        let length = (index as usize * 37 % 301).min(255);
        let mut packet = Vec::with_capacity(length);
        for _ in 0..length {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            packet.push(state as u8);
        }
        if index % 7 == 0 && packet.len() >= 3 {
            packet[2] = (packet.len() - 3) as u8;
        }
        let now = index * 10_000;
        let _ = adapter.command(now, &packet);
        while adapter
            .next_time()
            .is_some_and(|ready| ready <= now + 6_000_000)
        {
            let _ = adapter.take_event(now + 6_000_000);
        }
    }
}

#[test]
fn vendor_success_is_limited_to_fcxx() {
    let mut adapter = Adapter::new(DEFAULT_ADDRESS);
    for opcode in [0xFD00, 0xFFFF] {
        assert_eq!(
            adapter.command(0, &command_packet(opcode, &[3])),
            vec![Notice::UnknownOpcode(opcode)],
        );
        assert_eq!(
            take(&mut adapter, 100),
            [0x0E, 4, 1, opcode as u8, (opcode >> 8) as u8, 1],
        );
    }
}
