mod common;

use common::{Event, Log, Mem, bp, cp};
use alchemii_gx::{Decoder, Memory};

fn long_stream() -> (Vec<u8>, Mem) {
    let mut stream = Vec::new();
    stream.extend_from_slice(&[0x00, 0x44, 0x48]);
    stream.extend_from_slice(&bp(0xFE, 0x00FF00));
    stream.extend_from_slice(&bp(0x40, 0x12AB56));
    stream.extend_from_slice(&cp(0x50, 1 << 9));
    stream.extend_from_slice(&cp(0x70, 0));
    stream.extend_from_slice(&[0xB8, 0, 2, 10, 20, 30, 40]);
    stream.extend_from_slice(&[0x10, 0, 0, 0x10, 0x08, 0x12, 0x34, 0x56, 0x78]);
    stream.extend_from_slice(&[0x20, 0, 1, 0x00, 0x03]);
    stream.extend_from_slice(&[0x40, 0, 0, 1, 0, 0, 0, 0, 0x20]);
    stream.extend_from_slice(&[0xFF, 0x00]);

    let mut memory = Mem::new(0x2000);
    memory.put(4, &[0xAB, 0xCD, 0xEF, 0x01]);
    let mut list = [0; 32];
    list[..5].copy_from_slice(&bp(0x41, 0x654321));
    memory.put(0x100, &list);
    (stream, memory)
}

fn run_pieces(stream: &[u8], memory: &dyn Memory, pieces: &[usize]) -> (Decoder, Log) {
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    let mut at = 0;
    for &size in pieces {
        decoder.feed(&stream[at..at + size], memory, &mut log);
        at += size;
    }
    assert_eq!(at, stream.len());
    (decoder, log)
}

#[test]
fn every_single_split_and_single_byte_feeding_are_identical() {
    let (stream, memory) = long_stream();
    let (reference_decoder, reference_log) = run_pieces(&stream, &memory, &[stream.len()]);
    assert_eq!(reference_decoder.pending(), 0);
    assert!(reference_log.events.len() > 5);

    for split in 0..=stream.len() {
        let (decoder, log) = run_pieces(&stream, &memory, &[split, stream.len() - split]);
        assert_eq!(decoder, reference_decoder, "split at {split}");
        assert_eq!(log.events, reference_log.events, "split at {split}");
    }
    for size in 1..=stream.len() {
        let pieces: Vec<_> = stream.chunks(size).map(<[u8]>::len).collect();
        let (decoder, log) = run_pieces(&stream, &memory, &pieces);
        assert_eq!(decoder, reference_decoder, "piece size {size}");
        assert_eq!(log.events, reference_log.events, "piece size {size}");
    }
}

#[test]
fn clone_round_trip_in_the_middle_of_a_command() {
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    let memory = Mem::new(0);
    decoder.feed(&cp(0x50, 1 << 9), &memory, &mut log);
    decoder.feed(&[0xB8, 0, 2, 10, 20], &memory, &mut log);
    assert_eq!(decoder.pending(), 5);
    assert!(log.events.is_empty());
    let saved = decoder.clone();
    assert_eq!(saved, decoder);

    let mut restored_log = Log::default();
    decoder.feed(&[30, 40], &memory, &mut log);
    let mut restored = saved;
    restored.feed(&[30, 40], &memory, &mut restored_log);
    assert_eq!(restored, decoder);
    assert_eq!(restored_log.events, log.events);
    let Event::Draw(_, vertices, _) = &log.events[0] else {
        panic!("missing draw")
    };
    assert_eq!(vertices[0].position, [10.0, 20.0, 0.0]);
    assert_eq!(vertices[1].position, [30.0, 40.0, 0.0]);
}

#[test]
fn deterministic_random_input_finishes_without_panicking() {
    let mut random = 0x4D59_5DF4_D0F3_3173u64;
    let mut bytes = vec![0; 8192];
    for byte in &mut bytes {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        *byte = random as u8;
    }
    let memory = Mem::new(0x2000);
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    for chunk in bytes.chunks(37) {
        decoder.feed(chunk, &memory, &mut log);
    }
    assert!(decoder.pending() < 3 + 65_535 * 129);
    assert_eq!(
        decoder.counts().errors as usize,
        log.events
            .iter()
            .filter(|event| matches!(event, Event::Problem(_)))
            .count()
    );
}
