mod common;
use common::*;
use alchemii_dsp::Core;

fn core_with_operands(word: u16, status: u16) -> Core {
    let mut core = program(&[word, 3]);
    core.set_accumulator(0, 0x2_0000);
    core.set_accumulator(1, 0x1_0000);
    ax(&mut core, 0, 3, 2);
    ax(&mut core, 1, 0xFFFD, 4);
    core.set_status(status);
    core
}

#[test]
fn flag_setters_preserve_every_unlisted_status_bit() {
    let ordinary = [
        (0x0200, 0x20), // ADDI
        (0x0220, 0x20), // XORI
        (0x0240, 0x20), // ANDI
        (0x0260, 0x20), // ORI
        (0x0280, 0x28), // CMPI
        (0x0403, 0x20), // ADDIS
        (0x0603, 0x28), // CMPIS
        (0x3080, 0x20), // XORC
        (0x3280, 0x38), // NOT
        (0x3000, 0x20), // XORR
        (0x3400, 0x20), // ANDR
        (0x3480, 0x20), // LSRNRX
        (0x3800, 0x20), // ORR
        (0x3880, 0x20), // ASRNRX
        (0x3C00, 0x24), // ANDC
        (0x3C80, 0x20), // LSRNR
        (0x3E00, 0x20), // ORC
        (0x3E80, 0x20), // ASRNR
        (0x4000, 0x20), // ADDR
        (0x4800, 0x20), // ADDAX
        (0x4C00, 0x20), // ADD
        (0x4E00, 0x20), // ADDP
        (0x5000, 0x25), // SUBR
        (0x5800, 0x28), // SUBAX
        (0x5C00, 0x21), // SUB
        (0x5E00, 0x21), // SUBP
        (0x6000, 0x20), // MOVR
        (0x6800, 0x20), // MOVAX
        (0x6C00, 0x20), // MOV
        (0x6E00, 0x24), // MOVP
        (0x7000, 0x20), // ADDAXL
        (0x7400, 0x20), // INCM
        (0x7600, 0x20), // INC
        (0x7800, 0x21), // DECM
        (0x7A00, 0x21), // DEC
        (0x7C00, 0x28), // NEG
        (0x7E00, 0x24), // MOVNP
        (0x8200, 0x21), // CMP
        (0x8500, 0x24), // TSTPROD
        (0x8600, 0x20), // TSTAXH
        (0x8100, 0x24), // CLR
        (0x9100, 0x20), // ASR16
        (0x9200, 0x24), // MULMVZ
        (0x9400, 0x20), // MULAC
        (0x9600, 0x24), // MULMV
        (0xA100, 0x20), // ABS
        (0xB100, 0x20), // TST
        (0xA200, 0x24), // MULXMVZ
        (0xA400, 0x20), // MULXAC
        (0xA600, 0x24), // MULXMV
        (0xC100, 0x28), // CMPAXH
        (0xC200, 0x24), // MULCMVZ
        (0xC400, 0x20), // MULCAC
        (0xC600, 0x24), // MULCMV
        (0xF800, 0x20), // ADDPAXZ
        (0xFC00, 0x20), // CLRL
        (0xFE00, 0x24), // MOVPZ
        (0x02CA, 0x20), // LSRN
        (0x02CB, 0x20), // ASRN
        (0x1401, 0x20), // LSL
        (0x147F, 0x20), // LSR
        (0x1481, 0x20), // ASL
        (0x14FF, 0x20), // ASR
        (0xF000, 0x30), // LSL16
        (0xF400, 0x20), // LSR16
    ];
    for initial in [0, 0xFFC0] {
        for (word, result_flags) in ordinary {
            let mut core = core_with_operands(word, initial);
            let before = core.status();
            core.step(&mut TestBus::new());
            assert_eq!(
                core.status(),
                (before & 0xFFC0) | result_flags,
                "{word:04X} initial={initial:04X}"
            );
        }
        for word in [0x02A0, 0x02C0] {
            let mut core = core_with_operands(word, initial);
            let before = core.status();
            core.step(&mut TestBus::new());
            assert_eq!(
                core.status(),
                before & 0xFFBF,
                "{word:04X} initial={initial:04X}"
            );
        }
    }
}

#[test]
fn register_shifts_with_zero_low_six_bits_do_nothing() {
    for word in [0x02CA, 0x02CB, 0x3C80, 0x3E80, 0x3480, 0x3880] {
        let mut core = core_with_operands(word, 0);
        core.set_accumulator(1, 0x40_0000);
        ax(&mut core, 0, 0x40, 0x1234);
        core.step(&mut TestBus::new());
        assert_eq!(core.accumulator(0), 0x2_0000, "{word:04X}");
        assert_eq!(flags(&core), 0x20, "{word:04X}");
    }
}

#[test]
fn clr_preserves_su_sxm_am_eie_ie_and_every_other_unlisted_bit() {
    let mut core = program(&[0x8100]);
    core.set_status(0xFFC0);
    core.step(&mut TestBus::new());
    assert_eq!(core.status(), 0xFEE4);
}

#[test]
fn addaxl_uses_an_unsigned_low_half() {
    let mut core = program(&[0x7000]);
    core.set_accumulator(0, 0x2_0000);
    ax(&mut core, 0, 0x1234, 0xFFFF);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 0x2_FFFF);
    assert_eq!(flags(&core), 0x20);
}
