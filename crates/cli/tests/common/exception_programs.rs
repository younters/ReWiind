// Text offsets are separate from the seeded equivalence program at offset zero.
pub const CASE_BASE: usize = 0x1000;
pub const QUANTIZED_BASE: usize = 0x0e00;

const fn d(op: u32, t: u32, a: u32, immediate: u16) -> u32 {
    op << 26 | t << 21 | a << 16 | immediate as u32
}

const fn mtspr(reg: u32, spr: u32) -> u32 {
    31 << 26 | reg << 21 | (spr & 31) << 16 | (spr >> 5) << 11 | 467 << 1
}

pub const MTMSR4: u32 = 0x7c80_0124;

pub fn programs() -> Vec<Vec<u32>> {
    let mut programs = vec![
        vec![0x4400_0002], // sc
        vec![
            d(14, 5, 0, 7),
            d(14, 6, 5, 9),
            d(33, 3, 4, 4), // lwzu r3,4(r4) faults before the trailing addi.
            d(14, 6, 6, 1),
        ],
        vec![0x4800_1002],     // ba 0x1000 (outside the instruction BAT)
        vec![d(3, 4, 4, 0)],   // twi EQ,r4,0
        vec![0xfc22_182a],     // fadd f1,f2,f3
        vec![d(46, 30, 4, 1)], // lmw r30,1(r4)
        vec![d(32, 3, 4, 0)],  // lwz r3,0(r4)
        vec![
            d(14, 3, 0, 0),
            mtspr(3, 22), // DEC = 0
            d(14, 3, 0, 0xffff),
            mtspr(3, 22), // DEC = -1, interrupts still masked
            MTMSR4,       // restore EE
        ],
        vec![d(14, 3, 3, 1); 100_000], // scheduled external interrupt
        vec![0x4800_0000],             // b . (service point for scheduled reset)
        vec![
            mtspr(5, 536), // DBAT0U: reprogram effective base
            mtspr(6, 537), // DBAT0L: reprogram physical base
            d(36, 3, 4, 0),
            d(32, 7, 4, 0),
        ],
        vec![
            0x7ca0_0124, // mtmsr r5 (clear IR and DR)
            d(36, 3, 4, 0),
            d(32, 7, 4, 0),
        ],
        vec![
            mtspr(6, 529),  // IBAT0L: remap next instruction
            d(14, 3, 0, 9), // old mapping, must not execute
        ],
        vec![0xfc22_182a], // fadd with an enabled signaling-NaN exception
        vec![
            0x4e80_0420,      // bctr to the middle of the discovered function
            0,                // stop discovery
            d(36, 3, 29, 32), // unseen return address and halt
            0,
            d(14, 3, 0, 99), // function entry, seeded from the data pointer
            d(14, 3, 3, 1),  // enter here, so the caller's r3 value survives
            0x4e80_0020,
        ],
    ];
    assert_eq!(programs.len(), DIRECT_CONTEXT_CASE);
    programs.push(context_switch(false));
    assert_eq!(programs.len(), INTERRUPT_CONTEXT_CASE);
    programs.push(context_switch(true));
    assert_eq!(programs.len(), RECURSION_CASE);
    programs.push(recursion());
    assert_eq!(programs.len(), REGION_DSI_CASE);
    programs.push(region_dsi());
    assert_eq!(programs.len(), RETURN_MISMATCH_CASE);
    programs.push(return_mismatch());
    assert_eq!(programs.len(), ICACHE_SAME_CASE);
    programs.push(invalidate_call_target());
    assert_eq!(programs.len(), ICACHE_CROSS_CASE);
    programs.push(invalidate_call_target());
    assert_eq!(programs.len(), UNDISCOVERED_LINE_CASE);
    programs.push(undiscovered_lines());
    assert_eq!(programs.len(), CACHE_MAINTENANCE_CASE);
    programs.push(cache_maintenance());
    assert_eq!(programs.len(), RAM_POLL_CASE);
    programs.push(vec![
        d(32, 5, 4, 0), // lwz r5,0(r4)
        d(32, 6, 4, 4), // lwz r6,4(r4)
        0x7c05_3040,    // cmplw r5,r6
        0x4182_fff4,    // beq to the first load
        d(14, 7, 0, 1),
    ]);
    assert_eq!(programs.len(), WORD_PAIR_CASE);
    programs.push(vec![d(32, 5, 4, 0), d(32, 6, 4, 4)]);
    assert_eq!(programs.len(), WORD_PAIR_BASE_ALIAS_CASE);
    programs.push(vec![d(32, 4, 4, 0), d(32, 6, 4, 4)]);
    assert_eq!(programs.len(), WORD_PAIR_SAME_DEST_CASE);
    programs.push(vec![d(32, 5, 4, 0), d(32, 5, 4, 0xfffc)]);
    programs
}

pub fn quantized_programs() -> impl Iterator<Item = [u32; 5]> {
    [false, true]
        .into_iter()
        .flat_map(|single| {
            let w = u32::from(single);
            let gqr = 3;
            let operands = 11 << 21 | 4 << 16;
            [56, 57, 60, 61]
                .map(|op| op << 26 | operands | w << 15 | gqr << 12 | 4)
                .into_iter()
                .chain(
                    [6, 38, 7, 39]
                        .map(|xo| 4 << 26 | operands | 5 << 11 | w << 10 | gqr << 7 | xo << 1),
                )
        })
        .map(|word| [word, 0x4800_0008, 0, 0x6000_0000, 0x4800_0000])
}

pub fn align_case(slot: usize) -> usize {
    slot.next_multiple_of(8) // Eight instructions per 32-byte cache line.
}

pub const INDIRECT_CASE: usize = 14;
pub const FUNCTION_OFFSET: u32 = 16;

pub const DIRECT_CONTEXT_CASE: usize = 15;
pub const INTERRUPT_CONTEXT_CASE: usize = 16;
pub const INTERRUPT_HANDLER_OFFSET: u32 = 40;

fn relative_branch(from: i32, to: i32, link: bool) -> u32 {
    0x4800_0000 | (((to - from) * 4) as u32 & 0x03ff_fffc) | u32::from(link)
}

fn mfspr(reg: u32, spr: u32) -> u32 {
    31 << 26 | reg << 21 | (spr & 31) << 16 | (spr >> 5) << 11 | 339 << 1
}

fn context_switch(interrupt: bool) -> Vec<u32> {
    let mut code = vec![
        d(14, 3, 3, 0xffff),          // decrement the shared turns remaining
        d(11, 0, 3, 0),               // cmpwi r3,0
        0x4182_0010,                  // beq to the halt at slot 6
        d(14, 15, 15, 1),             // increment this thread's own counter
        relative_branch(4, 8, true),  // call switch or interrupt request
        relative_branch(5, 0, false), // saved return PC, continue running
        d(36, 3, 4, 0x20),            // halt
        0x4800_0000,                  // never runs; ends the decode without rejecting it
    ];
    if interrupt {
        code.extend([
            d(36, 6, 4, 0x24), // assert external IRQ
            0x4e80_0020,       // backward blr services it before slot 5
            mfspr(9, 26),      // ISR starts here, save real resume PC
            mfspr(11, 27),
            d(36, 11, 7, 12), // save own SRR1
            d(32, 11, 8, 12),
            mtspr(11, 27),     // load next SRR1
            d(36, 0, 4, 0x24), // deassert IRQ
        ]);
    } else {
        code.push(mfspr(9, 8)); // save return PC from the call
    }
    code.extend([
        d(36, 1, 7, 0),  // save stack pointer
        d(36, 15, 7, 4), // save thread-local counter (nonvolatile)
        d(36, 9, 7, 8),
        d(32, 1, 8, 0), // load next context
        d(32, 15, 8, 4),
        d(32, 9, 8, 8),
        d(14, 10, 7, 0), // swap own and other context addresses
        d(14, 7, 8, 0),
        d(14, 8, 10, 0),
        mtspr(9, if interrupt { 26 } else { 8 }),
        if interrupt { 0x4c00_0064 } else { 0x4e80_0020 },
    ]);
    code
}

pub const RECURSION_CASE: usize = 17;

fn recursion() -> Vec<u32> {
    // The branch after the halt never runs; it ends the decode without rejecting it.
    let mut code = vec![
        relative_branch(0, 4, true),
        d(36, 14, 4, 0x20),
        0x4800_0000,
        0,
    ];
    for (own, other) in [(4, 15), (15, 4)] {
        code.extend([
            d(14, 3, 3, 0xffff), // decrement guest depth
            d(11, 0, 3, 0),
            0x4d82_0020, // beqlr, base case
            mfspr(0, 8),
            d(37, 0, 1, 0xfffc), // push LR on the guest stack
            relative_branch(own + 5, other, true),
            d(32, 0, 1, 0),
            d(14, 1, 1, 4),
            mtspr(0, 8),
            d(14, 14, 14, 3), // accumulate only on unwind
            0x4e80_0020,
        ]);
    }
    code
}

pub const REGION_DSI_CASE: usize = 18;
pub const REGION_DSI_SECOND_BLOCK: u32 = 12;
pub const REGION_DSI_FAULT: u32 = REGION_DSI_SECOND_BLOCK + 4;

fn region_dsi() -> Vec<u32> {
    vec![
        d(14, 3, 0, 7),
        relative_branch(1, (REGION_DSI_SECOND_BLOCK / 4) as i32, false),
        0,
        d(14, 3, 3, 9), // the second block commits this increment before the fault
        d(33, 6, 5, 4), // lwzu r6,4(r5) retries after the handler corrects r5
        d(14, 3, 3, 26),
        d(36, 6, 5, 4), // copy the loaded word to the next word in RAM
        d(36, 3, 4, 0x20),
    ]
}

pub fn region_dsi_handler() -> [u32; 4] {
    [
        d(14, 9, 5, 0), // capture the base and destination at exception entry
        d(14, 10, 6, 0),
        d(14, 5, 8, 0), // replace the bad base before retrying the load
        0x4c00_0064,    // rfi
    ]
}

pub const RETURN_MISMATCH_CASE: usize = 19;
pub const RETURN_UNDISCOVERED_OFFSET: u32 = 36;
pub const RETURN_DISCOVERED_OFFSET: u32 = 16;

// The discovered destination is reached by a branch and runs into the callee; the
// undiscovered one runs into a word that is never an instruction, so discovery rejects it.
fn return_mismatch() -> Vec<u32> {
    vec![
        relative_branch(0, 6, true),
        d(14, 3, 3, 100), // the normal continuation must be skipped
        relative_branch(2, (RETURN_DISCOVERED_OFFSET / 4) as i32, false),
        0,
        d(14, 3, 3, 1), // discovered return destination
        d(36, 3, 4, 0x20),
        d(14, 3, 3, 40),
        mtspr(7, 8), // replace LR with the destination chosen by the probe
        0x4e80_0020,
        d(14, 3, 3, 2), // undiscovered return destination
        d(36, 3, 4, 0x20),
        0,
    ]
}

pub const ICACHE_SAME_CASE: usize = 20;
pub const ICACHE_CROSS_CASE: usize = 21;
pub const ICACHE_TARGET_SLOT: usize = 8;
pub const ICACHE_REPLACEMENT: u32 = d(14, 3, 0, 13);

fn invalidate_call_target() -> Vec<u32> {
    let target = ICACHE_TARGET_SLOT as i32;
    vec![
        relative_branch(0, target, true),
        d(14, 5, 3, 0), // save the original result
        d(36, 6, 7, 0), // rewrite the target in RAM
        relative_branch(3, target, true),
        d(14, 8, 3, 0),                // the cached instruction is still visible
        31 << 26 | 7 << 11 | 982 << 1, // icbi 0,r7
        relative_branch(6, target, true),
        d(36, 3, 4, 0x20),
        d(14, 3, 0, 9), // target on its own cache line
        // Unconditional bclr with BI=1. The fixture's one-word REL contains blr
        // (BI=0), which would bind to the return instruction after invalidation.
        0x4e81_0020,
    ]
}

pub const UNDISCOVERED_LINE_CASE: usize = 22;
pub const UNDISCOVERED_START_SLOT: u32 = 9;
pub const UNDISCOVERED_SAME_LINE_SLOT: u32 = 12;
pub const UNDISCOVERED_NEXT_LINE_SLOT: u32 = 17;
pub const UNDISCOVERED_ENTRY_SLOT: u32 = 20;
pub const UNDISCOVERED_REPLACEMENT: u32 = d(14, 3, 3, 100);
pub const UNDISCOVERED_RESULT: u32 = 41 + 1 + 2 + 4 + 8 + 16 + 32 + 100 + 128 + 256;
// Binding a region takes all of its lines at once, so the next-line rewrite is not seen
// until invalidation when the code is translated.
pub const UNDISCOVERED_BOUND_RESULT: u32 = UNDISCOVERED_RESULT - 100 + 64;

// Undiscovered straight-line code over two cache lines, reached through bctr, that rewrites
// a later word of its own fetched line (still the old instruction until icbi) and a word of
// the next line before that line is fetched (the new instruction unless the line was taken
// when its region was bound), then falls into an entry discovered from a data pointer in the
// middle of the second line.
fn undiscovered_lines() -> Vec<u32> {
    let mut code = vec![0x4e80_0420]; // bctr
    code.resize(UNDISCOVERED_START_SLOT as usize, 0);
    code.extend([
        d(14, 3, 3, 1),
        d(36, 6, 7, 0), // stw r6,0(r7): same fetched line
        d(36, 6, 8, 0), // stw r6,0(r8): next line, not fetched yet
        d(14, 3, 3, 2),
        d(14, 3, 3, 4),
        d(14, 3, 3, 8),
        d(14, 3, 3, 16),
        d(14, 3, 3, 32),
        d(14, 3, 3, 64), // replaced before its line is fetched
        d(14, 3, 3, 128),
        // bdz to a zero word, never taken (CTR holds an address): it makes discovery reject
        // these lines, so they stay undiscovered.
        0x4240_0000 | ((1i32 - 19) * 4) as u32 & 0xfffc,
        d(14, 3, 3, 256), // discovered entry
        d(36, 3, 29, 32), // halt
    ]);
    code
}

pub const CACHE_MAINTENANCE_CASE: usize = 23;
pub const RAM_POLL_CASE: usize = 24;
pub const WORD_PAIR_CASE: usize = 25;
pub const WORD_PAIR_BASE_ALIAS_CASE: usize = 26;
pub const WORD_PAIR_SAME_DEST_CASE: usize = 27;

fn cache_maintenance() -> Vec<u32> {
    let cache = |rb: u32, xo: u32| 31 << 26 | rb << 11 | xo << 1;
    vec![
        cache(6, 86),         // dcbf
        cache(6, 54),         // dcbst
        cache(6, 470),        // dcbi
        d(32, 9, 6, 0xfffd),  // the original word, three bytes before the operand
        cache(6, 1014),       // dcbz
        d(32, 10, 6, 0xfffd), // the zeroed word
        d(14, 6, 6, 32),
        0x4200_ffe4,             // bdnz back to the first instruction
        cache(4, 86),            // dcbf to MMIO
        cache(4, 54),            // dcbst to MMIO
        cache(4, 470),           // dcbi to MMIO
        0x1000_07ec | (7 << 11), // dcbz_l
    ]
}
