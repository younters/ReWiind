#![allow(dead_code)]

use alchemii_gx::{Decoder, Memory, Primitive, Problem, Sink, State, Vertex};

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Draw(Primitive, Vec<Vertex>, State),
    Bp(u8, u32, State),
    List(u32, u32),
    Problem(Problem),
}

#[derive(Default)]
pub struct Log {
    pub events: Vec<Event>,
}

impl Log {
    pub fn draws(&self) -> Vec<&[Vertex]> {
        self.events
            .iter()
            .filter_map(|event| match event {
                Event::Draw(_, vertices, _) => Some(vertices.as_slice()),
                _ => None,
            })
            .collect()
    }
}

impl Sink for Log {
    fn draw(&mut self, state: &State, primitive: Primitive, vertices: &[Vertex]) {
        self.events
            .push(Event::Draw(primitive, vertices.to_vec(), state.clone()));
    }

    fn bp_write(&mut self, state: &State, register: u8, value: u32) {
        self.events.push(Event::Bp(register, value, state.clone()));
    }

    fn display_list(&mut self, address: u32, length: u32) {
        self.events.push(Event::List(address, length));
    }

    fn problem(&mut self, problem: Problem) {
        self.events.push(Event::Problem(problem));
    }
}

pub struct Mem {
    pub bytes: Vec<u8>,
}

impl Mem {
    pub fn new(size: usize) -> Self {
        Self {
            bytes: vec![0; size],
        }
    }

    pub fn put(&mut self, address: u32, bytes: &[u8]) {
        let at = address as usize;
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }
}

impl Memory for Mem {
    fn read(&self, address: u32, out: &mut [u8]) -> bool {
        let Some(at) = (address as usize).checked_add(out.len()) else {
            out.fill(0);
            return false;
        };
        if at > self.bytes.len() {
            out.fill(0);
            return false;
        }
        out.copy_from_slice(&self.bytes[address as usize..at]);
        true
    }
}

pub fn cp(register: u8, value: u32) -> [u8; 6] {
    let value = value.to_be_bytes();
    [0x08, register, value[0], value[1], value[2], value[3]]
}

pub fn bp(register: u8, value: u32) -> [u8; 5] {
    let value = value.to_be_bytes();
    [0x61, register, value[1], value[2], value[3]]
}

pub fn points(data: &[u8]) -> Vec<u8> {
    let mut command = vec![0xB8, 0, 1];
    command.extend_from_slice(data);
    command
}

pub fn setup(decoder: &mut Decoder, commands: &[[u8; 6]]) {
    let mut log = Log::default();
    for command in commands {
        decoder.feed(command, &Mem::new(0), &mut log);
    }
    assert!(log.events.is_empty());
}

pub fn one_vertex(vcd_lo: u32, vcd_hi: u32, vat_a: u32, data: &[u8], memory: &Mem) -> Vertex {
    let mut decoder = Decoder::new();
    setup(
        &mut decoder,
        &[cp(0x50, vcd_lo), cp(0x60, vcd_hi), cp(0x70, vat_a)],
    );
    let mut log = Log::default();
    decoder.feed(&points(data), memory, &mut log);
    assert_eq!(log.events.len(), 1);
    match &log.events[0] {
        Event::Draw(_, vertices, _) => {
            assert_eq!(vertices.len(), 1);
            vertices[0]
        }
        event => panic!("unexpected event: {event:?}"),
    }
}
