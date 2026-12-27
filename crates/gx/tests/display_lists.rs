mod common;

use common::{Event, Log, Mem, bp};
use alchemii_gx::{Decoder, Problem};

fn call(address: u32, length: u32) -> [u8; 9] {
    let mut command = [0x40, 0, 0, 0, 0, 0, 0, 0, 0];
    command[1..5].copy_from_slice(&address.to_be_bytes());
    command[5..9].copy_from_slice(&length.to_be_bytes());
    command
}

#[test]
fn display_list_reports_before_contents_and_counts_them() {
    let mut memory = Mem::new(0x1000);
    let mut list = [0; 32];
    list[..5].copy_from_slice(&bp(0x40, 0x123456));
    list[5] = 0x48;
    memory.put(0x120, &list);
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    decoder.feed(&call(0xE000_013F, 0x7F), &memory, &mut log);

    assert_eq!(log.events.len(), 2);
    assert_eq!(log.events[0], Event::List(0x120, 0x60));
    assert!(matches!(log.events[1], Event::Bp(0x40, 0x123456, _)));
    assert_eq!(decoder.state().bp(0x40), 0x123456);
    assert_eq!(decoder.counts().display_lists, 1);
    assert_eq!(decoder.counts().bp_loads, 1);
    assert_eq!(decoder.counts().cache_invalidates, 1);
    assert_eq!(decoder.counts().nops, 90);
}

#[test]
fn nested_display_list_is_diagnosed_and_not_run() {
    let mut memory = Mem::new(0x1000);
    let mut outer = [0; 32];
    outer[..9].copy_from_slice(&call(0x200, 32));
    memory.put(0x100, &outer);
    let mut inner = [0; 32];
    inner[..5].copy_from_slice(&bp(0x40, 0xABCDEF));
    memory.put(0x200, &inner);
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    decoder.feed(&call(0x100, 32), &memory, &mut log);

    assert_eq!(
        log.events,
        [
            Event::List(0x100, 32),
            Event::Problem(Problem::NestedDisplayList { address: 0x200 }),
        ]
    );
    assert_eq!(decoder.state().bp(0x40), 0);
    assert_eq!(decoder.counts().display_lists, 1);
    assert_eq!(decoder.counts().bp_loads, 0);
    assert_eq!(decoder.counts().errors, 1);
}

#[test]
fn truncated_display_list_drops_partial_command_only() {
    let mut memory = Mem::new(0x1000);
    let mut list = [0; 32];
    list[31] = 0x08;
    memory.put(0x100, &list);
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    decoder.feed(&call(0x100, 32), &memory, &mut log);
    assert_eq!(
        log.events,
        [
            Event::List(0x100, 32),
            Event::Problem(Problem::TruncatedDisplayList { address: 0x100 }),
        ]
    );
    assert_eq!(decoder.counts().nops, 31);
    assert_eq!(decoder.pending(), 0);

    decoder.feed(&[0x08, 0x30], &memory, &mut log);
    assert_eq!(decoder.pending(), 2);
}

#[test]
fn unreadable_and_zero_length_display_lists() {
    let memory = Mem::new(0x1000);
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    decoder.feed(&call(0xFF0, 64), &memory, &mut log);
    assert_eq!(
        log.events,
        [
            Event::List(0xFE0, 64),
            Event::Problem(Problem::UnreadableMemory {
                address: 0xFE0,
                length: 64
            }),
        ]
    );

    let mut log = Log::default();
    decoder.feed(&call(0xFFFF_FFFF, 31), &memory, &mut log);
    assert_eq!(log.events, [Event::List(0x1FFF_FFE0, 0)]);
    assert_eq!(decoder.counts().display_lists, 2);
    assert_eq!(decoder.counts().errors, 1);
}

#[test]
fn unknown_command_in_list_uses_call_end_position() {
    let mut memory = Mem::new(0x1000);
    let mut list = [0; 32];
    list[0] = 0xFF;
    memory.put(0x100, &list);
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    decoder.feed(&call(0x100, 32), &memory, &mut log);
    assert_eq!(log.events[0], Event::List(0x100, 32));
    assert_eq!(
        log.events[1],
        Event::Problem(Problem::UnknownCommand {
            byte: 0xFF,
            position: 9
        })
    );
    assert_eq!(decoder.counts().nops, 31);
}

#[test]
fn display_list_command_can_cross_read_pieces() {
    let mut memory = Mem::new(0x3000);
    let mut list = vec![0; 8192];
    list[4094..4100].copy_from_slice(&[0x08, 0x30, 0, 0, 0, 0x2A]);
    memory.put(0x100, &list);
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    decoder.feed(&call(0x100, 8192), &memory, &mut log);
    assert_eq!(decoder.state().cp(0x30), 0x2A);
    assert_eq!(log.events, [Event::List(0x100, 8192)]);
    assert_eq!(decoder.counts().cp_loads, 1);
    assert_eq!(decoder.counts().nops, 8186);
}

#[test]
fn cached_list_matches_cold_list_across_fifo_splits() {
    let mut memory = Mem::new(0x1000);
    let mut list = [0; 64];
    list[..6].copy_from_slice(&common::cp(0x50, 1 << 9));
    list[6..15].copy_from_slice(&[0x10, 0, 0, 0, 4, 0x12, 0x34, 0x56, 0x78]);
    list[15..20].copy_from_slice(&[0xB8, 0, 1, 10, 20]);
    list[20..25].copy_from_slice(&bp(0x48, 0x1234));
    list[25..34].copy_from_slice(&call(0x200, 32));
    list[34] = 0xFF;
    list[63] = 0x08;
    memory.put(0x100, &list);

    let mut decoder = Decoder::new();
    common::setup(&mut decoder, &[common::cp(0x50, 1 << 9)]);
    let command = call(0x100, 64);
    decoder.feed(&command, &memory, &mut Log::default());

    let mut cold = decoder.clone();
    let mut cold_log = Log::default();
    cold.feed(&command, &memory, &mut cold_log);

    let mut warm_log = Log::default();
    for byte in command {
        decoder.feed(&[byte], &memory, &mut warm_log);
    }
    assert_eq!(decoder, cold);
    assert_eq!(warm_log.events, cold_log.events);
    assert_eq!(warm_log.draws()[0][0].position, [10.0, 20.0, 0.0]);
    assert_eq!(decoder.state().xf(4), 0x12345678);
    assert_eq!(
        warm_log.events[3..],
        [
            Event::Problem(Problem::NestedDisplayList { address: 0x200 }),
            Event::Problem(Problem::UnknownCommand {
                byte: 0xFF,
                position: 24
            }),
            Event::Problem(Problem::TruncatedDisplayList { address: 0x100 }),
        ]
    );
}

#[test]
fn cached_list_observes_code_vertex_format_and_live_array_changes() {
    use common::cp;

    let mut memory = Mem::new(0x1000);
    memory.put(0x200, &[10, 20, 30, 40]);
    memory.put(0x300, &[0x12, 0x34, 0x56, 0x78]);

    let mut list = [0; 32];
    list[..5].copy_from_slice(&[0x20, 0, 0, 0, 4]);
    list[5..11].copy_from_slice(&[0xB8, 0, 1, 0, 0x44, 0x48]);
    memory.put(0x100, &list);
    let command = call(0x100, 32);
    let mut decoder = Decoder::new();
    common::setup(
        &mut decoder,
        &[
            cp(0x50, 2 << 9),
            cp(0xA0, 0x200),
            cp(0xB0, 2),
            cp(0xAC, 0x300),
        ],
    );

    let replay = |decoder: &mut Decoder, memory: &Mem| {
        let mut cold = decoder.clone();
        let mut cold_log = Log::default();
        cold.feed(&command, memory, &mut cold_log);
        let mut warm_log = Log::default();
        decoder.feed(&command, memory, &mut warm_log);
        assert_eq!(*decoder, cold);
        assert_eq!(warm_log.events, cold_log.events);
        warm_log.draws()[0][0]
    };

    assert_eq!(replay(&mut decoder, &memory).position, [10.0, 20.0, 0.0]);

    memory.put(0x200, &[50, 60]);
    memory.put(0x300, &[0xAB, 0xCD, 0xEF, 0x01]);
    common::setup(&mut decoder, &[cp(0x30, 7)]);
    let vertex = replay(&mut decoder, &memory);
    assert_eq!(vertex.position, [50.0, 60.0, 0.0]);
    assert_eq!(vertex.position_matrix, 7);
    assert_eq!(decoder.state().xf(4), 0xABCDEF01);

    memory.put(0x108, &[1]);
    assert_eq!(replay(&mut decoder, &memory).position, [30.0, 40.0, 0.0]);

    common::setup(&mut decoder, &[cp(0x57, 1 << 9)]);
    assert_eq!(replay(&mut decoder, &memory).position, [1.0, 68.0, 0.0]);

    common::setup(&mut decoder, &[cp(0x70, 1)]);
    assert_eq!(replay(&mut decoder, &memory).position, [1.0, 68.0, 72.0]);
    assert_eq!(decoder.counts().ignored_44, 3);
    assert_eq!(decoder.counts().cache_invalidates, 4);
}

#[test]
fn cached_list_rereads_chunks_after_earlier_commands_write_ram() {
    use alchemii_gx::{Memory, Primitive, Sink, State, Vertex};
    use std::cell::{Cell, RefCell};

    struct SharedMem {
        ram: RefCell<Mem>,
        matches: Cell<usize>,
    }

    impl Memory for SharedMem {
        fn read(&self, address: u32, out: &mut [u8]) -> bool {
            self.ram.borrow().read(address, out)
        }

        fn read_changed(&self, address: u32, out: &mut [u8], cached: &[u8]) -> Option<bool> {
            let ram = self.ram.borrow();
            let start = address as usize;
            let bytes = ram.bytes.get(start..start + out.len())?;
            if bytes == cached {
                self.matches.set(self.matches.get() + 1);
                return Some(false);
            }
            out.copy_from_slice(bytes);
            Some(true)
        }
    }

    struct WritingSink<'a> {
        memory: &'a SharedMem,
        log: Log,
        update: bool,
    }

    impl Sink for WritingSink<'_> {
        fn bp_write(&mut self, state: &State, register: u8, value: u32) {
            self.log.bp_write(state, register, value);
            if self.update {
                // The current chunk has already been read. Change the CP register
                // byte there and the CP value in the next, unread chunk.
                self.memory
                    .ram
                    .borrow_mut()
                    .put(0x10FF, &[0x40, 0, 0, 0, 42]);
            }
        }

        fn draw(&mut self, state: &State, primitive: Primitive, vertices: &[Vertex]) {
            self.log.draw(state, primitive, vertices);
        }

        fn display_list(&mut self, address: u32, length: u32) {
            self.log.display_list(address, length);
        }

        fn problem(&mut self, problem: Problem) {
            self.log.problem(problem);
        }
    }

    let mut memory = Mem::new(0x2000);
    memory.put(0x100, &bp(0x52, 1));
    memory.put(0x10FE, &common::cp(0x30, 1));
    memory.put(0x1104, &[0xB8, 0, 1]);
    let memory = SharedMem {
        ram: RefCell::new(memory),
        matches: Cell::new(0),
    };
    let mut sink = WritingSink {
        memory: &memory,
        log: Log::default(),
        update: false,
    };
    let command = call(0x100, 8192 - 0x100);
    let mut decoder = Decoder::new();
    decoder.feed(&command, &memory, &mut sink);
    assert_eq!(sink.log.draws()[0][0].position_matrix, 1);

    sink.update = true;
    sink.log.events.clear();
    decoder.feed(&command, &memory, &mut sink);
    assert_eq!(sink.log.draws()[0][0].position_matrix, 42);
    assert_eq!(memory.matches.get(), 1);
    assert_eq!(decoder.state().cp(0x40), 0);
    assert_eq!(decoder.counts().errors, 0);

    sink.update = false;
    sink.log.events.clear();
    decoder.feed(&command, &memory, &mut sink);
    assert_eq!(decoder.state().cp(0x40), 42);
    assert_eq!(decoder.counts().errors, 0);
}

#[test]
fn cached_truncated_draw_is_reparsed_when_vat_changes() {
    let mut list = [0; 32];
    list[27..].copy_from_slice(&[0xBD, 0, 1, 10, 20]);
    let mut memory = Mem::new(0x1000);
    memory.put(0x100, &list);

    let mut decoder = Decoder::new();
    common::setup(
        &mut decoder,
        &[common::cp(0x50, 1 << 9), common::cp(0x75, 1)],
    );
    let mut log = Log::default();
    let command = call(0x100, 32);
    decoder.feed(&command, &memory, &mut log);
    decoder.feed(&command, &memory, &mut log);
    assert_eq!(log.draws().len(), 0);
    assert_eq!(decoder.counts().errors, 2);

    common::setup(&mut decoder, &[common::cp(0x75, 0)]);
    decoder.feed(&command, &memory, &mut log);
    assert_eq!(log.draws()[0][0].position, [10.0, 20.0, 0.0]);
    assert_eq!(decoder.counts().errors, 2);
}

#[test]
fn cached_draw_reloads_vcd_high_and_tex4_vat_fields() {
    use common::cp;

    let mut list = [0; 32];
    list[..7].copy_from_slice(&[0xBC, 0, 1, 8, 16, 0, 0]);
    let mut memory = Mem::new(0x1000);
    memory.put(0x100, &list);
    let command = call(0x100, 32);
    let mut decoder = Decoder::new();
    common::setup(&mut decoder, &[cp(0x74, 1 << 30)]);
    let mut log = Log::default();
    for (writes, expected) in [
        (vec![], [0.0, 0.0]),
        (vec![cp(0x67, 1 << 8)], [8.0, 0.0]),
        (vec![cp(0x84, (1 << 31) | (1 << 27))], [8.0, 16.0]),
        (vec![cp(0x94, 2)], [2.0, 4.0]),
    ] {
        common::setup(&mut decoder, &writes);
        decoder.feed(&command, &memory, &mut log);
        decoder.feed(&command, &memory, &mut log);
        let draws = log.draws();
        assert_eq!(draws[draws.len() - 2][0].textures[4], expected);
        assert_eq!(draws[draws.len() - 1][0].textures[4], expected);
    }
}

#[test]
fn modified_list_records_the_initial_vat_for_newly_used_formats() {
    let mut memory = Mem::new(0x1000);
    let mut decoder = Decoder::new();
    common::setup(&mut decoder, &[common::cp(0x50, 1 << 9)]);
    let command = call(0x100, 32);
    decoder.feed(&command, &memory, &mut Log::default());

    common::setup(&mut decoder, &[common::cp(0x75, 1)]);
    memory.put(0x11A, &[0xBD, 0, 1, 10, 20, 30]);
    let mut log = Log::default();
    decoder.feed(&command, &memory, &mut log);
    assert_eq!(log.draws()[0][0].position, [10.0, 20.0, 30.0]);

    common::setup(&mut decoder, &[common::cp(0x75, 0)]);
    let mut log = Log::default();
    decoder.feed(&command, &memory, &mut log);
    assert_eq!(log.draws()[0][0].position, [10.0, 20.0, 0.0]);
    assert_eq!(
        log.events[2],
        Event::Problem(Problem::UnknownCommand {
            byte: 30,
            position: 45
        })
    );
}

/// Draws in a list that was run before and is unchanged go to the sink in runs.
#[test]
fn unchanged_lists_draw_the_same_in_runs() {
    use common::cp;
    use alchemii_gx::{
        DirectVertices, Memory, Primitive, Sink, State, VertexArrays, VertexMemory, split_run,
    };

    /// Lends its bytes as MEM1 unless told not to.
    struct Lent(Mem, bool);
    impl Memory for Lent {
        fn read(&self, address: u32, out: &mut [u8]) -> bool {
            self.0.read(address, out)
        }
        fn with_vertex_memory(
            &self,
            _: VertexArrays<'_>,
            decode: &mut dyn FnMut(VertexMemory<'_>),
        ) {
            if self.1 {
                decode(VertexMemory::new(&self.0.bytes, &[]));
            }
        }
    }

    #[derive(Default)]
    struct Borrowing {
        log: Log,
        runs: Vec<usize>,
    }
    impl Sink for Borrowing {
        fn borrows_direct_vertices(&self) -> bool {
            true
        }
        fn draw(&mut self, _: &State, _: Primitive, _: &[alchemii_gx::Vertex]) {
            unreachable!("vertices are borrowed")
        }
        fn draw_direct(
            &mut self,
            state: &State,
            primitive: Primitive,
            format: u8,
            count: usize,
            bytes: &[u8],
        ) {
            let mut vertices = Vec::new();
            assert!(DirectVertices::decode_fifo(
                state,
                format,
                count,
                bytes,
                &mut vertices
            ));
            self.log.draw(state, primitive, &vertices);
        }
        fn draw_direct_run(
            &mut self,
            state: &State,
            primitive: Primitive,
            format: u8,
            counts: &[u16],
            bytes: &[u8],
        ) {
            self.runs.push(counts.len());
            for (count, bytes) in split_run(counts, bytes) {
                self.draw_direct(state, primitive, format, count, bytes);
            }
        }
        fn bp_write(&mut self, state: &State, register: u8, value: u32) {
            self.log.bp_write(state, register, value);
        }
        fn display_list(&mut self, address: u32, length: u32) {
            self.log.display_list(address, length);
        }
        fn problem(&mut self, problem: Problem) {
            self.log.problem(problem);
        }
    }

    // Positions are two bytes each: in the command, or in an array it has an index into.
    for (vcd, lends, skipped, expected) in [
        (1 << 9, true, 1, vec![3, 2, 2]),
        (2 << 9, true, 1, vec![3, 2, 2]),
        // Index 255 names no vertex, so its run is drawn one by one.
        (2 << 9, true, 255, vec![2, 2]),
        (2 << 9, false, 1, vec![]),
    ] {
        let draw = |opcode: u8, positions: &[u8]| {
            let mut command = vec![opcode, 0, positions.len() as u8];
            for &position in positions {
                command.push(position);
                if vcd == 1 << 9 {
                    command.push(position + 100);
                }
            }
            command
        };
        let list = [
            draw(0x98, &[0, skipped, 2]),
            draw(0x98, &[3, 4, 5, 6]),
            draw(0x98, &[7, 8, 9]),
            // Another primitive, and another format.
            draw(0xB8, &[1]),
            draw(0xB8, &[2, 3]),
            bp(0x40, 7).to_vec(),
            draw(0xB8, &[4]),
            draw(0xB8, &[]),
            draw(0xB8, &[5]),
            draw(0xB8, &[6]),
        ]
        .concat();
        let mut memory = Mem::new(0x1000);
        for index in 0..255 {
            memory.put(0x800 + index, &[(index * 3) as u8]);
        }
        memory.put(0x100, &list);
        let memory = Lent(memory, lends);
        let mut decoder = Decoder::new();
        let mut sink = Borrowing::default();
        for command in [cp(0x50, vcd), cp(0xA0, 0x800), cp(0xB0, 1)] {
            decoder.feed(&command, &memory, &mut sink);
        }
        let command = call(0x100, 0x60);
        decoder.feed(&command, &memory, &mut sink);
        assert!(sink.runs.is_empty());
        let first = std::mem::take(&mut sink.log.events);
        let counts = decoder.counts();
        assert_eq!(counts.draws, 9);
        // The BP register is the same after the list, so the second time matches entirely.
        sink.log.events.clear();
        decoder.feed(&command, &memory, &mut sink);
        let second = std::mem::take(&mut sink.log.events);
        decoder.feed(&command, &memory, &mut sink);
        assert_eq!(sink.log.events, second);
        let vertices = |events: &[Event]| {
            events
                .iter()
                .map(|event| match event {
                    Event::Draw(primitive, vertices, _) => Some((*primitive, vertices.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(vertices(&first), vertices(&second));
        assert_eq!(sink.runs, [expected.clone(), expected].concat());
        assert_eq!(decoder.counts().draws, 3 * counts.draws);
        assert_eq!(decoder.counts().vertices, 3 * counts.vertices);
    }
}

/// A run whose vertices cannot have changed is drawn again from what the sink kept.
#[test]
fn kept_runs_are_drawn_again_until_their_arrays_change() {
    use common::cp;
    use alchemii_gx::{Memory, Primitive, Sink, State, VertexArrays, VertexMemory};
    use std::cell::RefCell;

    /// MEM1, with the address of each write in order.
    struct Followed(RefCell<Mem>, RefCell<Vec<u32>>);
    impl Followed {
        fn put(&self, address: u32, byte: u8) {
            self.0.borrow_mut().put(address, &[byte]);
            self.1.borrow_mut().push(address);
        }
    }
    impl Memory for Followed {
        fn read(&self, address: u32, out: &mut [u8]) -> bool {
            self.0.borrow().read(address, out)
        }
        fn with_vertex_memory(
            &self,
            _: VertexArrays<'_>,
            decode: &mut dyn FnMut(VertexMemory<'_>),
        ) {
            decode(VertexMemory::new(&self.0.borrow().bytes, &[]));
        }
        fn watch(&self, _: &[(u32, u32)]) -> Option<u64> {
            Some(self.1.borrow().len() as u64)
        }
        fn unchanged(&self, ranges: &[(u32, u32)], stamp: u64) -> bool {
            !self.1.borrow()[stamp as usize..].iter().any(|write| {
                ranges
                    .iter()
                    .any(|&(first, length)| (first..first + length).contains(write))
            })
        }
    }

    type Vertices = (u8, Vec<u16>, Vec<u8>);
    /// Keeps the runs whose numbers are not below `first`, and lists all that is drawn.
    #[derive(Default)]
    struct Keeping {
        kept: Vec<Vertices>,
        first: u64,
        drawn: Vec<Vertices>,
        again: usize,
    }
    impl Sink for Keeping {
        fn borrows_direct_vertices(&self) -> bool {
            true
        }
        fn keeps_runs(&self) -> bool {
            true
        }
        fn draw(&mut self, _: &State, _: Primitive, _: &[alchemii_gx::Vertex]) {
            unreachable!("vertices are borrowed")
        }
        fn draw_direct(&mut self, _: &State, _: Primitive, format: u8, count: usize, bytes: &[u8]) {
            self.drawn
                .push((format, vec![count as u16], bytes.to_vec()));
        }
        fn draw_direct_run(
            &mut self,
            _: &State,
            _: Primitive,
            format: u8,
            counts: &[u16],
            bytes: &[u8],
        ) {
            self.drawn.push((format, counts.to_vec(), bytes.to_vec()));
        }
        fn draw_new_run(
            &mut self,
            state: &State,
            primitive: Primitive,
            format: u8,
            counts: &[u16],
            bytes: &[u8],
        ) -> Option<u64> {
            self.draw_direct_run(state, primitive, format, counts, bytes);
            self.kept.push(self.drawn.last().expect("a draw").clone());
            Some(self.kept.len() as u64 - 1)
        }
        fn draw_kept_run(
            &mut self,
            _: &State,
            _: Primitive,
            format: u8,
            vertices: usize,
            id: u64,
        ) -> bool {
            if id < self.first {
                return false;
            }
            let run = self.kept[id as usize].clone();
            assert_eq!(run.0, format);
            assert_eq!(
                run.1.iter().map(|&n| usize::from(n)).sum::<usize>(),
                vertices
            );
            self.drawn.push(run);
            self.again += 1;
            true
        }
        fn bp_write(&mut self, _: &State, _: u8, _: u32) {}
        fn display_list(&mut self, _: u32, _: u32) {}
        fn problem(&mut self, problem: Problem) {
            panic!("{problem:?}");
        }
    }

    // Positions of two bytes, at indices 10 to 14 of an array.
    let mut list = vec![0x98, 0, 3, 10, 11, 12, 0x98, 0, 3, 12, 13, 14];
    list.resize(0x20, 0);
    let mut ram = Mem::new(0x1000);
    ram.put(0x100, &list);
    for index in 0..64 {
        ram.put(0x800 + index, &[index as u8]);
        ram.put(0xA00 + index, &[100 + index as u8]);
    }
    let memory = Followed(RefCell::new(ram), RefCell::default());
    let mut decoder = Decoder::new();
    let mut sink = Keeping::default();
    for command in [cp(0x50, 2 << 9), cp(0xA0, 0x800), cp(0xB0, 2)] {
        decoder.feed(&command, &memory, &mut sink);
    }
    // One call of the list; returns what it drew and whether that was what the sink kept.
    let run = |decoder: &mut Decoder, sink: &mut Keeping| {
        let again = sink.again;
        decoder.feed(&call(0x100, 0x20), &memory, sink);
        let drawn = std::mem::take(&mut sink.drawn);
        let bytes = drawn
            .iter()
            .flat_map(|draw| draw.2.clone())
            .collect::<Vec<_>>();
        (bytes, sink.again - again)
    };
    let positions = |base: u8| -> Vec<u8> {
        [20, 22, 24, 24, 26, 28]
            .into_iter()
            .flat_map(|at| [base + at, base + at + 1])
            .collect()
    };
    // Parsed, then found as a run and kept.
    assert_eq!(run(&mut decoder, &mut sink), (positions(0), 0));
    assert_eq!(run(&mut decoder, &mut sink), (positions(0), 0));
    assert_eq!(sink.kept.len(), 1);
    assert_eq!(run(&mut decoder, &mut sink), (positions(0), 1));

    // Writes just outside the bytes read change nothing; one to the last of them does.
    memory.put(0x800 + 19, 7);
    memory.put(0x800 + 30, 7);
    assert_eq!(run(&mut decoder, &mut sink), (positions(0), 1));
    memory.put(0x800 + 29, 200);
    let mut changed = positions(0);
    *changed.last_mut().expect("a byte") = 200;
    assert_eq!(run(&mut decoder, &mut sink), (changed.clone(), 0));
    assert_eq!(run(&mut decoder, &mut sink), (changed.clone(), 1));

    // Another array, and back.
    decoder.feed(&cp(0xA0, 0xA00), &memory, &mut sink);
    assert_eq!(run(&mut decoder, &mut sink), (positions(100), 0));
    assert_eq!(run(&mut decoder, &mut sink), (positions(100), 1));
    decoder.feed(&cp(0xA0, 0x800), &memory, &mut sink);
    assert_eq!(run(&mut decoder, &mut sink), (changed.clone(), 0));
    // Another stride.
    decoder.feed(&cp(0xB0, 0), &memory, &mut sink);
    assert_eq!(run(&mut decoder, &mut sink), ([0, 1].repeat(6), 0));
    decoder.feed(&cp(0xB0, 2), &memory, &mut sink);
    assert_eq!(run(&mut decoder, &mut sink), (changed.clone(), 0));
    assert_eq!(run(&mut decoder, &mut sink), (changed.clone(), 1));

    // The sink let the run go: its vertices are sent, and kept, again.
    sink.first = sink.kept.len() as u64;
    assert_eq!(run(&mut decoder, &mut sink), (changed.clone(), 0));
    assert_eq!(run(&mut decoder, &mut sink), (changed.clone(), 1));

    // An array written before every call is soon not followed any more, and still right.
    for value in 0..10 {
        memory.put(0x800 + 29, value);
        *changed.last_mut().expect("a byte") = value;
        assert_eq!(run(&mut decoder, &mut sink), (changed.clone(), 0));
    }
    let kept = sink.kept.len();
    assert_eq!(run(&mut decoder, &mut sink), (changed.clone(), 0));
    assert_eq!(sink.kept.len(), kept);
    let counts = decoder.counts();
    assert_eq!(counts.vertices, 3 * counts.draws);
}
