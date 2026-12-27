#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_runtime::{
    Config, HardwareConfig, Host, INTERFACE_VERSION, Machine, NullBus, Profile, ReadRequest,
    Region, RuntimeTable, Stop,
    hw::{
        AI, DI, DSP, EXI, FIFO, IPC, IPC_MIRROR, IpcCall, IpcResponse, IpcService, MI, PI, SI, VI,
    },
    ppc::{Access, Fault, MSR_EE, Op, State, Store, evaluate},
    wii,
};
use std::{cell::RefCell, rc::Rc};

const ENABLES: u32 = 0x30;
const FLAG: u32 = 1 << 30;
const LINE: u32 = 1 << 14;
const MAIN: u32 = 0x4000;
const HANDLER: u32 = 0x500;
const ACK_STATUS: u32 = 0x4040;
const BLOCKS: [u32; 4] = [0x1000_1000, 0x1000_1040, 0x1000_1080, 0x1000_10c0];

#[derive(Clone, Default)]
struct Log(
    Rc<RefCell<Vec<String>>>,
    Rc<RefCell<Option<alchemii_wii::remote::Input>>>,
    Option<std::sync::Arc<dyn alchemii_runtime::hw::Radio>>,
);

impl Host for Log {
    fn radio(&self) -> Option<std::sync::Arc<dyn alchemii_runtime::hw::Radio>> {
        self.2.clone()
    }
    fn remote(&mut self, index: usize, _: u64, _: u64) -> Option<alchemii_wii::remote::Input> {
        if index == 0 { *self.1.borrow() } else { None }
    }

    fn log(&mut self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}

fn get(m: &mut Machine, address: u32, width: u8) -> u32 {
    m.load(Access { address, width }).unwrap() as u32
}

fn set(m: &mut Machine, address: u32, width: u8, value: u32) {
    m.store(Store {
        access: Access { address, width },
        value: value.into(),
    })
    .unwrap();
}

fn machine(log: impl Host + 'static) -> Machine {
    let mut m = Machine::new(
        Config {
            core_hz: 1_000_000,
            ..Config::new(Profile::Wii)
        },
        NullBus,
    );
    m.attach_gamecube(HardwareConfig::default(), vec![], Some(4096), log);
    m
}

const MAIN_WORDS: [u32; 3] = [0x90a4_0000, 0x90c4_0004, 0x4800_0000];
const HANDLER_WORDS: [u32; 4] = [0x8144_0004, 0x914b_0000, 0x9144_0004, 0x4c00_0064];

fn program(m: &mut Machine) {
    m.cpu.pc = MAIN + 8;
    m.cpu.gpr[4] = IPC;
    m.cpu.gpr[11] = ACK_STATUS;
    m.cpu.msr = MSR_EE;
    set(m, PI + 4, 4, LINE);
    set(m, IPC_MIRROR + 0x34, 4, FLAG);
    let mut regions = Vec::new();
    for (section, (start, words)) in [
        (MAIN, MAIN_WORDS.as_slice()),
        (HANDLER, HANDLER_WORDS.as_slice()),
    ]
    .into_iter()
    .enumerate()
    {
        let original: Vec<_> = words.iter().flat_map(|word| word.to_be_bytes()).collect();
        m.write_physical(start, &original).unwrap();
        let base = 2 + 8 * section as u32;
        let entries: Vec<_> = (base..base + words.len() as u32)
            .flat_map(u32::to_be_bytes)
            .collect();
        regions.push(Region {
            module: 0,
            section: section as u8,
            address: Some(start),
            original: Vec::leak(original),
            entries: Vec::leak(entries),
            relocations: &[],
            unresolved_offset: None,
            run: translated,
        });
    }
    m.install(Box::leak(Box::new(RuntimeTable {
        version: INTERFACE_VERSION,
        regions: Vec::leak(regions),
    })))
    .unwrap();
}

// Static translations for the two small guest code regions. The fallback path executes
// the PowerPC encodings above.
fn translated(m: &mut Machine, id: u32, deadline: u64) {
    let (word, step): (u32, fn(&mut Machine) -> alchemii_runtime::ppc::Result<()>) = match id {
        2 => (MAIN_WORDS[0], |m| store(m, 5, 4, 0)),
        3 => (MAIN_WORDS[1], |m| store(m, 6, 4, 4)),
        4 => (MAIN_WORDS[2], |_| Ok(())),
        10 => (HANDLER_WORDS[0], |m| {
            m.cpu.gpr[10] = m.load(Access {
                address: m.cpu.gpr[4] + 4,
                width: 4,
            })? as u32;
            m.cpu.pc += 4;
            Ok(())
        }),
        11 => (HANDLER_WORDS[1], |m| store(m, 10, 11, 0)),
        12 => (HANDLER_WORDS[2], |m| store(m, 10, 4, 4)),
        13 => (HANDLER_WORDS[3], |m| evaluate(m, &Op::ReturnFromInterrupt)),
        _ => unreachable!(),
    };
    m.compiled_instruction(deadline, word, step);
}

fn store(
    m: &mut Machine,
    source: usize,
    base: usize,
    offset: u32,
) -> alchemii_runtime::ppc::Result<()> {
    m.store(Store {
        access: Access {
            address: m.cpu.gpr[base] + offset,
            width: 4,
        },
        value: m.cpu.gpr[source].into(),
    })?;
    m.cpu.pc += 4;
    Ok(())
}

fn at(m: &mut Machine, time: u64) {
    assert_eq!(m.run(time - m.time), Stop::Budget);
    assert_eq!(m.time, time);
}

fn irq(m: &mut Machine, time: u64, status: u32, resume: u32) {
    at(m, time);
    assert_eq!(m.cpu.pc, HANDLER);
    assert!(matches!(m.last_exception, Some(e) if e.kind == Fault::External && e.time == time));
    assert_eq!(get(m, IPC + 0x30, 4), FLAG);
    assert_eq!(get(m, PI, 4) & LINE, LINE);
    at(m, time + 4);
    assert_eq!(get(m, ACK_STATUS, 4), ENABLES | status);
    assert_eq!(get(m, IPC + 0x30, 4), 0);
    assert_eq!(get(m, PI, 4) & LINE, 0);
    assert_eq!(m.cpu.pc, resume);
}

fn request(m: &mut Machine, slot: usize, words: [u32; 8]) {
    let mut data: Vec<_> = words.into_iter().flat_map(u32::to_be_bytes).collect();
    data.resize(64, 0xab);
    m.write_physical(BLOCKS[slot], &data).unwrap();
}

fn submit(m: &mut Machine, slot: usize) -> u64 {
    let time = m.time;
    m.cpu.pc = MAIN;
    m.cpu.gpr[5] = BLOCKS[slot];
    m.cpu.gpr[6] = ENABLES | 1;
    at(m, time + 2);
    assert_eq!(get(m, IPC_MIRROR + 4, 4), ENABLES | 1);
    irq(m, time + 41, 2, MAIN + 8);
    time + 41
}

fn reply(m: &mut Machine, time: u64, slot: usize, command: u32, result: i32) {
    irq(m, time, 4, MAIN + 8);
    let address = BLOCKS[slot];
    assert_eq!(get(m, IPC + 8, 4), address);
    assert_eq!(get(m, address, 4), 8);
    assert_eq!(get(m, address + 4, 4) as i32, result);
    assert_eq!(get(m, address + 8, 4), command);
    assert_eq!(&m.ram(address, 64).unwrap()[32..], &[0xab; 32]);
}

fn relaunch(m: &mut Machine) -> u64 {
    let time = m.time;
    m.cpu.pc = MAIN + 4;
    m.cpu.gpr[6] = ENABLES | 8;
    time + 1
}

#[test]
fn wii_device_aliases_and_controller_interrupt() {
    let log = Log::default();
    let mut m = machine(log.clone());
    for (address, width, value) in [
        (VI + 4, 4, 0x1a5),
        (PI + 0xc, 4, 0x20),
        (MI + 0x10, 2, 0x12),
        (DSP, 2, 0xbeef),
        (DI + 8, 4, 0xa800_0000),
        (SI, 4, 0x0040_0300),
        (EXI + 0x10, 4, 0xaabb_ccdd),
        (AI + 4, 4, 0x5678),
    ] {
        let wii = address + if address >= DI { 0x0100_0000 } else { 0 };
        set(&mut m, wii, width, value);
        let expected = if address == DSP {
            value & 0x7fff
        } else {
            value
        };
        assert_eq!(get(&mut m, wii, width), expected);
        assert_eq!(get(&mut m, address, width), expected);
    }
    assert_eq!(get(&mut m, IPC_MIRROR + 0x214, 4), 0x11);
    set(&mut m, IPC + 0xc0, 4, 0x1234);
    assert_eq!(get(&mut m, IPC_MIRROR + 0xc0, 4), 0x1234);
    set(&mut m, IPC + 0x200, 4, 1);
    assert_eq!(get(&mut m, IPC_MIRROR + 0x200, 4), 1);
    assert_eq!(log.0.borrow().len(), 1);
    for width in [1, 2, 4, 8] {
        set(&mut m, FIFO, width, 0x1234);
    }
    assert_eq!(m.fifo_bytes(), 15);
    assert!(m.diagnostics.is_empty());

    program(&mut m);
    set(&mut m, IPC + 0x34, 4, 0);
    set(&mut m, IPC + 4, 4, ENABLES | 1);
    at(&mut m, 40);
    assert_eq!(get(&mut m, IPC + 0x30, 4), FLAG);
    assert_eq!(get(&mut m, PI, 4) & LINE, 0);
    set(&mut m, IPC + 0x34, 4, FLAG);
    assert_eq!(get(&mut m, PI, 4) & LINE, LINE);
    set(&mut m, PI, 4, LINE);
    set(&mut m, IPC + 0x30, 4, FLAG);
    assert_eq!(get(&mut m, PI, 4) & LINE, LINE);
    set(&mut m, IPC + 4, 4, ENABLES | 2);
    assert_eq!(get(&mut m, PI, 4) & LINE, 0);
}

#[test]
fn wii_guest_interrupts_open_control_and_vectors() {
    let log = Log::default();
    let mut m = machine(log.clone());
    program(&mut m);
    m.write_physical(0x1000_2000, b"/dev/missing\0").unwrap();
    m.write_physical(
        0x1000_3000,
        &[0, 0, 0x10, 0, 0, 0, 0, 7, 0, 0, 0x20, 0, 0, 0, 0, 9],
    )
    .unwrap();
    request(&mut m, 0, [1, 0, 0, 0x1000_2000, 3, 0, 0, 0]);
    let ack = submit(&mut m, 0);
    reply(&mut m, ack + 100, 0, 1, -6);
    let done = relaunch(&mut m);
    at(&mut m, done);
    request(&mut m, 1, [6, 0, 7, 11, 0x1000, 3, 0x2000, 5]);
    let ack = submit(&mut m, 1);
    reply(&mut m, ack + 100, 1, 6, -4);
    let done = relaunch(&mut m);
    at(&mut m, done);
    request(&mut m, 2, [7, 0, 7, 17, 1, 1, 0x1000_3000, 0]);
    let ack = submit(&mut m, 2);
    reply(&mut m, ack + 100, 2, 7, -4);

    assert_eq!(
        *log.0.borrow(),
        [
            "ipc time=141 open path=\"/dev/missing\" mode=3 result=-6",
            "ipc time=287 command=6 fd=7 request=11 input=3 output=5 result=-4",
            "ipc time=433 command=7 fd=7 request=17 inputs=1 outputs=1 input_bytes=7 output_bytes=9 result=-4",
        ]
    );
    for (slot, args) in [
        [0x1000_2000, 3, 0, 0, 0],
        [11, 0x1000, 3, 0x2000, 5],
        [17, 1, 1, 0x1000_3000, 0],
    ]
    .into_iter()
    .enumerate()
    {
        let words: Vec<_> = args.into_iter().flat_map(u32::to_be_bytes).collect();
        assert_eq!(m.ram(BLOCKS[slot] + 12, 20).unwrap(), words);
    }
}

struct TestService;
impl IpcService for TestService {
    fn request(&self, call: IpcCall<'_>) -> IpcResponse {
        match call {
            IpcCall::Open { mode: 3 } => IpcResponse::Immediate(0),
            IpcCall::Control { number: 1, .. } => IpcResponse::Delayed {
                microseconds: 500,
                result: 11,
            },
            IpcCall::Control { number: 2, .. } => IpcResponse::Immediate(22),
            IpcCall::VectoredControl {
                number: 3,
                inputs,
                outputs,
            } => {
                assert_eq!(inputs.iter().count(), 0);
                let mut out = outputs.iter();
                let buffer = out.next().unwrap();
                assert_eq!(out.len(), 0);
                IpcResponse::DiscRead {
                    request: ReadRequest {
                        offset: 16,
                        address: buffer.address,
                        size: buffer.length,
                    },
                    success: 33,
                    failure: -4,
                }
            }
            _ => IpcResponse::Immediate(-4),
        }
    }
}

fn service_machine(log: Log) -> Machine {
    let mut m = machine(log);
    m.register_ipc_service("/dev/test".into(), TestService);
    program(&mut m);
    m
}

fn service_scenario(fallback: bool, restore: bool) -> Vec<String> {
    let log = Log::default();
    let mut m = service_machine(log.clone());
    m.force_fallback(fallback);
    m.write_physical(0x2000, b"/dev/test\0").unwrap();
    m.write_physical(0x2100, &[0x10, 0, 0x40, 0, 0, 0, 0, 4])
        .unwrap();
    request(&mut m, 0, [1, 0, 0, 0x2000, 3, 0, 0, 0]);
    let ack = submit(&mut m, 0);
    reply(&mut m, ack + 100, 0, 1, 0);
    let done = relaunch(&mut m);
    at(&mut m, done);

    request(&mut m, 1, [6, 0, 0, 1, 0, 0, 0, 0]);
    let delayed = submit(&mut m, 1) + 500;
    request(&mut m, 2, [6, 0, 0, 2, 0, 0, 0, 0]);
    let immediate = submit(&mut m, 2) + 100;
    request(&mut m, 3, [7, 0, 0, 3, 0, 1, 0x2100, 0]);
    let host = submit(&mut m, 3) + 100;
    reply(&mut m, immediate, 2, 6, 22);
    let wait = m.run(delayed - m.time);
    assert_eq!(
        wait,
        Stop::Waiting(ReadRequest {
            offset: 16,
            address: 0x1000_4000,
            size: 4
        })
    );
    assert_eq!(m.time, host);
    assert_eq!(m.run(1), wait);
    if restore {
        let state = m.save_state().unwrap();
        drop(m);
        m = service_machine(log.clone());
        m.restore_state(&state).unwrap();
        assert_eq!(m.run(1), wait);
    }
    m.complete_read(Ok(b"test")).unwrap();
    assert_eq!(m.ram(0x1000_4000, 4), Some(b"test".as_slice()));
    at(&mut m, delayed);
    assert_eq!(get(&mut m, IPC + 8, 4), BLOCKS[2]);
    assert_eq!(get(&mut m, BLOCKS[3], 4), 7);
    assert_eq!(get(&mut m, BLOCKS[1], 4), 6);
    let when = relaunch(&mut m);
    reply(&mut m, when, 3, 7, 33);
    let later = m.time + 10;
    at(&mut m, later);
    assert_eq!(get(&mut m, IPC + 8, 4), BLOCKS[3]);
    let when = relaunch(&mut m);
    reply(&mut m, when, 1, 6, 11);
    assert_eq!(m.translated == 0, fallback);
    assert_eq!(m.fallback == 0, !fallback);
    log.0.take()
}

#[test]
fn wii_services_complete_in_order_across_execution_paths_and_save_restore() {
    let baseline = service_scenario(false, false);
    assert_eq!(
        baseline,
        [
            "ipc time=141 open path=\"/dev/test\" mode=3 result=0",
            "ipc time=332 command=6 fd=0 request=2 input=0 output=0 result=22",
            "ipc time=377 command=7 fd=0 request=3 inputs=0 outputs=1 input_bytes=0 output_bytes=4 result=33",
            "ipc time=687 command=6 fd=0 request=1 input=0 output=0 result=11",
        ]
    );
    assert_eq!(service_scenario(true, false), baseline);
    assert_eq!(service_scenario(false, true), baseline);
}

#[test]
fn wii_transport_latches_pointer_and_checks_request_memory_at_acknowledgement() {
    let log = Log::default();
    let mut m = machine(log.clone());
    program(&mut m);
    m.cpu.msr = 0;
    let control = IPC + 4;
    let invalid = 0x0180_0000 - 32;

    set(&mut m, IPC, 2, 0xffff);
    assert_eq!(get(&mut m, IPC, 4), 0);
    assert_eq!(get(&mut m, IPC_MIRROR + 0x215, 4), 0);

    set(&mut m, IPC, 4, BLOCKS[0]);
    set(&mut m, control, 4, 1);
    set(&mut m, IPC_MIRROR, 4, BLOCKS[1]);
    set(&mut m, control, 4, 1);
    request(&mut m, 0, [1, 0, 0, 0x2000, 3, 0, 0, 0]);
    request(&mut m, 1, [1, 0x1234, 0, 0x2000, 3, 0, 0, 0]);
    m.write_physical(0x2000, &[0xfe, 0]).unwrap();

    at(&mut m, 140);
    assert_eq!(get(&mut m, IPC + 8, 4), BLOCKS[0]);
    assert_eq!(get(&mut m, BLOCKS[0] + 4, 4) as i32, -4);
    assert_eq!(get(&mut m, BLOCKS[1] + 4, 4), 0x1234);

    for (index, address) in [BLOCKS[2], invalid].into_iter().enumerate() {
        let previous_reply = get(&mut m, IPC + 8, 4);
        let time = m.time;
        set(&mut m, control, 4, 2 | 4); // clear both status bits
        request(&mut m, 2, [7, 0, 5, 17, 1, 1, invalid + 24, 0]);
        m.write_physical(invalid, &[0xcd; 32]).unwrap();
        set(&mut m, IPC, 4, address);
        set(&mut m, control, 4, 1);
        at(&mut m, time + 140);
        assert_eq!(get(&mut m, IPC + 8, 4), previous_reply);
        set(&mut m, control, 4, 8);
        at(&mut m, time + 141);
        assert_eq!(get(&mut m, IPC + 8, 4), address);
        if index == 0 {
            assert_eq!(get(&mut m, address + 4, 4) as i32, -4);
        } else {
            assert_eq!(m.ram(invalid, 32).unwrap(), &[0xcd; 32]);
        }
    }
    assert_eq!(
        *log.0.borrow(),
        [
            "ipc time=140 open path=<invalid> mode=3 result=-4",
            "ipc time=280 command=7 fd=5 request=17 inputs=1 outputs=1 result=-4",
            "ipc time=421 invalid request block result=-4",
        ]
    );
}

#[path = "wii/bluetooth.rs"]
mod bluetooth;
#[path = "wii/menu.rs"]
mod menu;
#[path = "wii/services.rs"]
mod services;
