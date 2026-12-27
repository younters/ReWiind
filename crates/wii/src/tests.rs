use crate::{
    ConsoleInfo, ConsoleSettings, SettingsError, Sysconf, Value, decode_setting_txt, setting_txt,
    sysconf,
};

fn word(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn set_word(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}

fn info_with_area(area: String) -> ConsoleInfo {
    ConsoleInfo {
        area,
        model: String::new(),
        dvd: String::new(),
        mpch: String::new(),
        code: String::new(),
        serial: String::new(),
        video: String::new(),
        game: String::new(),
    }
}

fn blank_sysconf(count: u16) -> Vec<u8> {
    let mut bytes = vec![0; 0x4000];
    bytes[..4].copy_from_slice(b"SCv0");
    set_word(&mut bytes, 4, count);
    bytes[0x3FFC..].copy_from_slice(b"SCed");
    if count == 0 {
        set_word(&mut bytes, 6, 8);
    }
    bytes
}

fn one_item_at(type_code: u8, name: &[u8], data: &[u8], offset: usize) -> Vec<u8> {
    let mut bytes = blank_sysconf(1);
    set_word(&mut bytes, 6, offset as u16);
    let end = offset + 1 + name.len() + data.len();
    set_word(&mut bytes, 8, end as u16);
    bytes[offset] = (type_code << 5) | (name.len() as u8 - 1);
    bytes[offset + 1..offset + 1 + name.len()].copy_from_slice(name);
    bytes[offset + 1 + name.len()..end].copy_from_slice(data);
    bytes
}

fn one_item(type_code: u8, name: &[u8], data: &[u8]) -> Vec<u8> {
    one_item_at(type_code, name, data, 10)
}

fn assert_malformed(bytes: &[u8]) {
    assert!(matches!(
        Sysconf::parse(bytes),
        Err(SettingsError::Malformed)
    ));
}

#[test]
fn rule_1_setting_text_has_the_eight_ordered_crlf_lines() {
    let encoded = setting_txt(&ConsoleInfo::default()).unwrap();
    assert_eq!(
        decode_setting_txt(&encoded).unwrap(),
        "AREA=USA\r\nMODEL=RVL-001(USA)\r\nDVD=0\r\nMPCH=0x7FFE\r\nCODE=LU\r\nSERNO=000000000\r\nVIDEO=NTSC\r\nGAME=US\r\n"
    );

    let custom = ConsoleInfo {
        area: "A".to_owned(),
        model: "B".to_owned(),
        dvd: "C".to_owned(),
        mpch: "D".to_owned(),
        code: "E".to_owned(),
        serial: "F".to_owned(),
        video: "G".to_owned(),
        game: "H".to_owned(),
    };
    assert_eq!(
        decode_setting_txt(&setting_txt(&custom).unwrap()).unwrap(),
        "AREA=A\r\nMODEL=B\r\nDVD=C\r\nMPCH=D\r\nCODE=E\r\nSERNO=F\r\nVIDEO=G\r\nGAME=H\r\n"
    );
}

#[test]
fn rule_2_values_reject_equals_and_every_non_printable_ascii_byte() {
    for invalid in ["=", "a=b", "\r", "\n", "\u{0}", "\u{1f}", "\u{7f}", "é"] {
        assert_eq!(
            setting_txt(&info_with_area(invalid.to_owned())).unwrap_err(),
            SettingsError::InvalidText
        );
    }

    let empty = setting_txt(&info_with_area(String::new())).unwrap();
    assert_eq!(
        decode_setting_txt(&empty).unwrap(),
        "AREA=\r\nMODEL=\r\nDVD=\r\nMPCH=\r\nCODE=\r\nSERNO=\r\nVIDEO=\r\nGAME=\r\n"
    );
}

#[test]
fn rule_3_text_limit_is_255_and_validation_precedes_length() {
    // Eight empty lines occupy 58 bytes, so these values produce exactly 255 and 256 bytes.
    let at_limit = info_with_area("x".repeat(197));
    let encoded = setting_txt(&at_limit).unwrap();
    assert_eq!(decode_setting_txt(&encoded).unwrap().len(), 255);

    assert_eq!(
        setting_txt(&info_with_area("x".repeat(198))).unwrap_err(),
        SettingsError::TooLong
    );
    assert_eq!(
        setting_txt(&info_with_area(format!("{}=", "x".repeat(300)))).unwrap_err(),
        SettingsError::InvalidText
    );
}

#[test]
fn rule_4_default_scramble_prefix_matches_hand_computed_bytes() {
    let encoded = setting_txt(&ConsoleInfo::default()).unwrap();
    assert_eq!(
        &encoded[..16],
        &[
            0xBB, 0xA6, 0xAC, 0x92, 0x9A, 0x1B, 0xCF, 0x78, 0x7E, 0xED, 0x83, 0xD2, 0x7F, 0x33,
            0xA1, 0xE7,
        ]
    );
}

#[test]
fn setting_file_matches_all_256_expected_bytes_in_each_region() {
    use crate::Region;
    const KEY_BYTES: [u8; 32] = [
        0xfa, 0xf4, 0xe9, 0xd3, 0xa7, 0x4e, 0x9c, 0x39, 0x73, 0xe7, 0xce, 0x9d, 0x3b, 0x76, 0xed,
        0xda, 0xb5, 0x6b, 0xd7, 0xae, 0x5d, 0xbb, 0x76, 0xed, 0xdb, 0xb7, 0x6f, 0xdf, 0xbf, 0x7f,
        0xfe, 0xfd,
    ];
    for (region, plain) in [
        (
            Region::Usa,
            "AREA=USA\r\nMODEL=RVL-001(USA)\r\nDVD=0\r\nMPCH=0x7FFE\r\nCODE=LU\r\nSERNO=000000000\r\nVIDEO=NTSC\r\nGAME=US\r\n",
        ),
        (
            Region::Eur,
            "AREA=EUR\r\nMODEL=RVL-001(EUR)\r\nDVD=0\r\nMPCH=0x7FFE\r\nCODE=LEH\r\nSERNO=000000000\r\nVIDEO=PAL\r\nGAME=EU\r\n",
        ),
        (
            Region::Jpn,
            "AREA=JPN\r\nMODEL=RVL-001(JPN)\r\nDVD=0\r\nMPCH=0x7FFE\r\nCODE=LJF\r\nSERNO=000000000\r\nVIDEO=NTSC\r\nGAME=JP\r\n",
        ),
        (
            Region::Kor,
            "AREA=KOR\r\nMODEL=RVL-001(KOR)\r\nDVD=0\r\nMPCH=0x7FFE\r\nCODE=LKM\r\nSERNO=000000000\r\nVIDEO=NTSC\r\nGAME=KR\r\n",
        ),
    ] {
        let expected: [u8; 256] = std::array::from_fn(|i| {
            plain.as_bytes().get(i).copied().unwrap_or(0) ^ KEY_BYTES[i % 32]
        });
        assert_eq!(setting_txt(&region.settings(None).0).unwrap(), expected);
    }
}

#[test]
fn rule_5_decode_requires_zero_padding_and_printable_text() {
    // Unscrambling an all-zero input yields the rotating key bytes, none of which is zero.
    assert_eq!(
        decode_setting_txt(&[0; 256]).unwrap_err(),
        SettingsError::Malformed
    );

    let mut invalid = setting_txt(&ConsoleInfo::default()).unwrap();
    invalid[0] = 0x1F ^ 0xFA;
    assert_eq!(
        decode_setting_txt(&invalid).unwrap_err(),
        SettingsError::InvalidText
    );

    invalid[0] = 0x7F ^ 0xFA;
    assert_eq!(
        decode_setting_txt(&invalid).unwrap_err(),
        SettingsError::InvalidText
    );
}

fn expected_default_values() -> Vec<(&'static str, Value)> {
    let mut country = vec![0; 0x1008];
    country[0] = 49;
    let mut product_code = vec![0; 0x4A];
    product_code[2] = 0x14;
    let nickname = vec![
        0, b'P', 0, b'o', 0, b'r', 0, b'p', 0, b'o', 0, b'i', 0, b's', 0, b'e', 0, 0, 0, 0, 0, 8,
    ];

    vec![
        ("BT.BAR", Value::Byte(0)),
        ("BT.MOT", Value::Byte(1)),
        ("BT.SPKV", Value::Byte(88)),
        ("BT.SENS", Value::Long(3)),
        ("BT.CDIF", Value::LargeArray(vec![0; 0x205])),
        ("BT.DINF", Value::LargeArray(expected_paired_remotes())),
        ("NET.CTPC", Value::Long(0)),
        ("NET.WCFG", Value::Long(0)),
        ("IPL.SND", Value::Byte(1)),
        ("IPL.SADR", Value::LargeArray(country)),
        ("IPL.SSV", Value::Byte(0)),
        ("IPL.PGS", Value::Byte(0)),
        ("IPL.PC", Value::SmallArray(product_code)),
        ("IPL.NIK", Value::SmallArray(nickname)),
        ("IPL.LNG", Value::Byte(1)),
        ("IPL.INC", Value::Long(8)),
        ("IPL.IDL", Value::SmallArray(vec![0; 2])),
        ("IPL.FRC", Value::Long(40)),
        ("IPL.EULA", Value::Bool(true)),
        ("IPL.E60", Value::Byte(1)),
        ("IPL.DH", Value::Byte(0)),
        ("IPL.CD2", Value::Bool(true)),
        ("IPL.CD", Value::Bool(true)),
        ("IPL.AR", Value::Byte(1)),
        ("IPL.CB", Value::Long(0)),
        ("MPLS.MOVIE", Value::Bool(true)),
    ]
}

#[test]
fn rule_6_writer_emits_exact_table_order_and_defaults() {
    let bytes = sysconf(&ConsoleSettings::default());
    let parsed = Sysconf::parse(&bytes).unwrap();
    let expected = expected_default_values();
    assert_eq!(parsed.len(), 26);
    assert!(!parsed.is_empty());
    assert_eq!(
        parsed.names(),
        expected.iter().map(|(name, _)| *name).collect::<Vec<_>>()
    );
    for (name, value) in &expected {
        assert_eq!(parsed.get(name), Some(value), "wrong value for {name}");
    }
    assert_eq!(parsed.get("ABSENT"), None);
}

#[test]
fn rule_6_custom_widescreen_and_country_are_written() {
    let bytes = sysconf(&ConsoleSettings {
        widescreen: false,
        progressive: true,
        country: 77,
        language: 3,
    });
    let parsed = Sysconf::parse(&bytes).unwrap();
    assert_eq!(parsed.get("IPL.AR"), Some(&Value::Byte(0)));
    assert_eq!(parsed.get("IPL.PGS"), Some(&Value::Byte(1)));
    assert_eq!(parsed.get("IPL.LNG"), Some(&Value::Byte(3)));
    let Some(Value::LargeArray(country)) = parsed.get("IPL.SADR") else {
        panic!("IPL.SADR is not a large array");
    };
    assert_eq!(country[0], 77);
    assert!(country[1..].iter().all(|byte| *byte == 0));
}

#[test]
fn rule_7_layout_and_all_item_offsets_match_hand_computation() {
    let bytes = sysconf(&ConsoleSettings::default());
    assert_eq!(bytes.len(), 0x4000);
    assert_eq!(&bytes[..4], b"SCv0");
    assert_eq!(word(&bytes, 4), 26);
    assert_eq!(&bytes[0x3FFC..], b"SCed");

    let expected_offsets = [
        60, 68, 76, 85, 97, 624, 1755, 1768, 1781, 1790, 5905, 5914, 5923, 6005, 6036, 6045, 6057,
        6068, 6080, 6090, 6099, 6107, 6116, 6124, 6132, 6143, 6155,
    ];
    for (index, expected) in expected_offsets.into_iter().enumerate() {
        assert_eq!(word(&bytes, 6 + 2 * index), expected, "offset {index}");
    }
    assert!(bytes[6155..0x3FAE].iter().all(|byte| *byte == 0));
}

#[test]
fn rule_8_item_bytes_match_hand_computed_encodings() {
    let bytes = sysconf(&ConsoleSettings::default());

    assert_eq!(
        &bytes[60..68],
        &[0x65, b'B', b'T', b'.', b'B', b'A', b'R', 0]
    );
    assert_eq!(
        &bytes[68..76],
        &[0x65, b'B', b'T', b'.', b'M', b'O', b'T', 1]
    );
    assert_eq!(
        &bytes[76..85],
        &[0x66, b'B', b'T', b'.', b'S', b'P', b'K', b'V', 88]
    );
    assert_eq!(
        &bytes[85..97],
        &[0xA6, b'B', b'T', b'.', b'S', b'E', b'N', b'S', 0, 0, 0, 3]
    );

    assert_eq!(
        &bytes[97..107],
        &[0x26, b'B', b'T', b'.', b'C', b'D', b'I', b'F', 0x02, 0x04]
    );
    assert!(bytes[107..624].iter().all(|byte| *byte == 0));

    assert_eq!(
        &bytes[1790..1801],
        &[
            0x27, b'I', b'P', b'L', b'.', b'S', b'A', b'D', b'R', 0x10, 0x07
        ]
    );
    assert_eq!(bytes[1801], 49);
    assert!(bytes[1802..5905].iter().all(|byte| *byte == 0));

    assert_eq!(
        &bytes[5923..5931],
        &[0x45, b'I', b'P', b'L', b'.', b'P', b'C', 0x49]
    );
    assert_eq!(bytes[5931], 0);
    assert_eq!(bytes[5932], 0);
    assert_eq!(bytes[5933], 0x14);
    assert!(bytes[5934..6005].iter().all(|byte| *byte == 0));

    let expected_nickname = [
        0x46, b'I', b'P', b'L', b'.', b'N', b'I', b'K', 0x15, 0, b'P', 0, b'o', 0, b'r', 0, b'p',
        0, b'o', 0, b'i', 0, b's', 0, b'e', 0, 0, 0, 0, 0, 8,
    ];
    assert_eq!(&bytes[6005..6036], &expected_nickname);
}

#[test]
fn rule_9_lookup_words_point_to_hand_computed_offset_entries() {
    let bytes = sysconf(&ConsoleSettings::default());
    let expected = [
        (0x3FB2, 56),
        (0x3FB8, 6),
        (0x3FBA, 8),
        (0x3FBC, 10),
        (0x3FBE, 12),
        (0x3FC0, 14),
        (0x3FC2, 16),
        (0x3FCC, 20),
        (0x3FD2, 18),
        (0x3FD8, 22),
        (0x3FDA, 24),
        (0x3FDC, 26),
        (0x3FDE, 28),
        (0x3FE0, 30),
        (0x3FE2, 32),
        (0x3FE4, 34),
        (0x3FE6, 36),
        (0x3FE8, 38),
        (0x3FEA, 40),
        (0x3FEC, 42),
        (0x3FEE, 44),
        (0x3FF0, 46),
        (0x3FF2, 48),
        (0x3FF4, 50),
        (0x3FF8, 52),
        (0x3FFA, 54),
    ];
    for position in (0x3FAE..0x3FFC).step_by(2) {
        let wanted = expected
            .iter()
            .find(|(lookup, _)| *lookup == position)
            .map(|(_, entry)| *entry)
            .unwrap_or(0);
        assert_eq!(word(&bytes, position), wanted, "lookup at {position:#x}");
    }
}

#[test]
fn rule_10_reader_checks_exact_size_magics_and_offset_list_space() {
    let bytes = sysconf(&ConsoleSettings::default());
    assert_malformed(&[]);
    assert_malformed(&bytes[..0x3FFF]);
    let mut too_long = bytes.clone();
    too_long.push(0);
    assert_malformed(&too_long);

    let mut bad_start = bytes.clone();
    bad_start[0] = 0;
    assert_malformed(&bad_start);
    let mut bad_end = bytes.clone();
    bad_end[0x3FFF] = 0;
    assert_malformed(&bad_end);

    let mut excessive_count = bytes;
    set_word(&mut excessive_count, 4, 0x1FD4);
    assert_malformed(&excessive_count);

    let empty = blank_sysconf(0);
    let parsed = Sysconf::parse(&empty).unwrap();
    assert_eq!(parsed.len(), 0);
    assert!(parsed.is_empty());
    assert!(parsed.names().is_empty());
}

#[test]
fn rule_11_reader_rejects_bad_order_overlap_and_end_offsets() {
    let original = sysconf(&ConsoleSettings::default());

    let mut before_list = original.clone();
    set_word(&mut before_list, 6, 59);
    assert_malformed(&before_list);

    let mut equal = original.clone();
    set_word(&mut equal, 8, 60);
    assert_malformed(&equal);

    let mut decreasing = original.clone();
    set_word(&mut decreasing, 6, 68);
    set_word(&mut decreasing, 8, 60);
    assert_malformed(&decreasing);

    let mut overlapping = original.clone();
    set_word(&mut overlapping, 8, 61);
    assert_malformed(&overlapping);

    let mut short_last = original.clone();
    set_word(&mut short_last, 58, 6154);
    assert_malformed(&short_last);

    let mut long_last = original.clone();
    set_word(&mut long_last, 58, 6156);
    assert_malformed(&long_last);

    let mut past_lookup = original;
    set_word(&mut past_lookup, 58, 0x3FAF);
    assert_malformed(&past_lookup);

    // The reader permits unused gaps before an item; only the writer must pack immediately.
    let with_gap = one_item_at(3, b"X", &[7], 12);
    assert_eq!(
        Sysconf::parse(&with_gap).unwrap().get("X"),
        Some(&Value::Byte(7))
    );

    let mut bad_empty = blank_sysconf(0);
    set_word(&mut bad_empty, 6, 9);
    assert_malformed(&bad_empty);
}

#[test]
fn rule_12_reader_rejects_type_zero_bad_names_and_duplicates() {
    assert_malformed(&one_item(0, b"X", &[]));
    for bad_name in [0, 0x20, 0x7F, 0xFF] {
        assert_malformed(&one_item(3, &[bad_name], &[0]));
    }

    let mut duplicate = blank_sysconf(2);
    set_word(&mut duplicate, 6, 12);
    set_word(&mut duplicate, 8, 16);
    set_word(&mut duplicate, 10, 19);
    duplicate[12..15].copy_from_slice(&[0x60, b'X', 1]);
    duplicate[16..19].copy_from_slice(&[0x60, b'X', 2]);
    assert_malformed(&duplicate);
}

#[test]
fn rule_12_reader_supports_each_value_encoding_and_nonzero_bools() {
    assert_eq!(
        Sysconf::parse(&one_item(1, b"A", &[0, 2, 1, 2, 3]))
            .unwrap()
            .get("A"),
        Some(&Value::LargeArray(vec![1, 2, 3]))
    );
    assert_eq!(
        Sysconf::parse(&one_item(2, b"A", &[2, 4, 5, 6]))
            .unwrap()
            .get("A"),
        Some(&Value::SmallArray(vec![4, 5, 6]))
    );
    assert_eq!(
        Sysconf::parse(&one_item(4, b"S", &[0x12, 0x34]))
            .unwrap()
            .get("S"),
        Some(&Value::Short(0x1234))
    );
    assert_eq!(
        Sysconf::parse(&one_item(5, b"L", &[0x12, 0x34, 0x56, 0x78]))
            .unwrap()
            .get("L"),
        Some(&Value::Long(0x1234_5678))
    );
    assert_eq!(
        Sysconf::parse(&one_item(6, b"Q", &[1, 2, 3, 4, 5, 6, 7, 8]))
            .unwrap()
            .get("Q"),
        Some(&Value::LongLong(0x0102_0304_0506_0708))
    );
    for (encoded, expected) in [(0, false), (1, true), (2, true), (0xFF, true)] {
        assert_eq!(
            Sysconf::parse(&one_item(7, b"B", &[encoded]))
                .unwrap()
                .get("B"),
            Some(&Value::Bool(expected))
        );
    }
}

#[test]
fn rule_13_reader_validates_every_nonzero_lookup_word() {
    let original = sysconf(&ConsoleSettings::default());
    for invalid in [1, 2, 4, 5, 7, 58, 60, 0xFFFF] {
        let mut bytes = original.clone();
        set_word(&mut bytes, 0x3FAE, invalid);
        assert_malformed(&bytes);
    }

    let mut valid = original;
    set_word(&mut valid, 0x3FAE, 6);
    assert!(Sysconf::parse(&valid).is_ok());
}

fn next_random(state: &mut u64) -> u64 {
    let mut value = *state;
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    *state = value;
    value
}

#[test]
fn parse_truncated_and_deterministically_corrupted_inputs_never_panics() {
    let original = sysconf(&ConsoleSettings::default());
    for end in 0..original.len() {
        assert_malformed(&original[..end]);
    }

    let mut state = 0x4D59_5DF4_D0F3_3173_u64;
    for _ in 0..512 {
        let mut corrupted = original.clone();
        let changes = (next_random(&mut state) % 32 + 1) as usize;
        for _ in 0..changes {
            let position = (next_random(&mut state) as usize) % corrupted.len();
            let mask = (next_random(&mut state) as u8) | 1;
            corrupted[position] ^= mask;
        }
        let _ = Sysconf::parse(&corrupted);
    }

    for length in [0, 1, 4, 6, 10, 0x3FAE, 0x3FFF, 0x4000, 0x4001, 0x8000] {
        let mut bytes = vec![0; length];
        for byte in &mut bytes {
            *byte = next_random(&mut state) as u8;
        }
        let _ = Sysconf::parse(&bytes);
    }
}

#[test]
fn settings_error_implements_display_and_standard_error() {
    fn requires_error<T: std::error::Error>() {}
    requires_error::<SettingsError>();
    assert!(!SettingsError::TooLong.to_string().is_empty());
    assert!(!SettingsError::InvalidText.to_string().is_empty());
    assert!(!SettingsError::Malformed.to_string().is_empty());
}

fn expected_paired_remotes() -> Vec<u8> {
    let mut expected = vec![4];
    for number in 0x51..=0x54 {
        expected.extend([0, 0x17, 0xab, 0x50, 0x4f, number]);
        expected.extend(b"Nintendo RVL-CNT-01");
        expected.extend([0; 45]);
    }
    expected.resize(0x461, 0);
    expected
}
