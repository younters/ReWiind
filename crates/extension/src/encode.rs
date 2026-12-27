use crate::{Input, Tables};

pub(crate) const ZERO_KEY_TABLES: Tables = ([0x97; 8], [0x97; 8]);

pub(crate) const NUNCHUK_CAL: [u8; 16] = [
    0x80, 0x80, 0x80, 0x00, 0xB2, 0xB2, 0xB2, 0x00, 0xE4, 0x1C, 0x80, 0xE4, 0x1C, 0x80, 0xEB, 0x40,
];

pub(crate) const CLASSIC_CAL: [u8; 16] = [
    0xE6, 0x1A, 0x80, 0xE6, 0x1A, 0x80, 0xE6, 0x1A, 0x80, 0xE6, 0x1A, 0x80, 0x00, 0x00, 0x55, 0xAA,
];

pub(crate) const MOTION_CAL: [u8; 32] = build_motion_cal();

const fn crc32(bytes: &[u8]) -> u32 {
    let (mut crc, mut i) = (0xFFFF_FFFFu32, 0);
    while i < bytes.len() {
        crc ^= bytes[i] as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        i += 1;
    }
    !crc
}

const fn build_motion_cal() -> [u8; 32] {
    // Reference readings are four times 8063 ± 3635 (fast) or 8063 ± 3717
    // (slow). Positive yaw and pitch lower the reading, and roll raises it.
    const JOINED: [u8; 28] = [
        0x7D, 0xFC, 0x7D, 0xFC, 0x7D, 0xFC, 0x45, 0x30, 0xB6, 0xC8, 0x45, 0x30, 200, 1, 0x7D, 0xFC,
        0x7D, 0xFC, 0x7D, 0xFC, 0x43, 0xE8, 0xB8, 0x10, 0x43, 0xE8, 45, 2,
    ];
    let crc = crc32(&JOINED);
    let [c0, c1, c2, c3] = crc.to_be_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 14 {
        out[i] = JOINED[i];
        out[16 + i] = JOINED[14 + i];
        i += 1;
    }
    out[14] = c0;
    out[15] = c1;
    out[30] = c2;
    out[31] = c3;
    out
}

fn clamp_u16(val: f64, hi: u16) -> u16 {
    val.clamp(0.0, f64::from(hi)) as u16
}

fn nunchuk_raw(input: &Input) -> (u8, u8, u16, u16, u16) {
    let stick = |v: f32| clamp_u16(128.0 + (f64::from(v) * 100.0).round(), 255) as u8;
    let accel = |g: f32| clamp_u16((512.0 + 200.0 * f64::from(g)).round(), 1023);
    (
        stick(input.stick[0]),
        stick(input.stick[1]),
        accel(input.acceleration[0]),
        accel(input.acceleration[1]),
        accel(input.acceleration[2]),
    )
}

fn classic_stick(v: f32) -> u16 {
    clamp_u16(512.0 + (f64::from(v) * 408.0).round(), 1023)
}

fn classic_trigger(v: f32) -> u8 {
    clamp_u16((f64::from(v) * 255.0).round(), 255) as u8
}

fn classic_buttons(buttons: u16) -> (u8, u8) {
    (!((buttons >> 8) as u8) | 0x01, !(buttons as u8))
}

pub(crate) fn nunchuk(input: &Input) -> [u8; 6] {
    let (sx, sy, ax, ay, az) = nunchuk_raw(input);
    let b5 = (((az & 3) as u8) << 6)
        | (((ay & 3) as u8) << 4)
        | (((ax & 3) as u8) << 2)
        | ((!input.nunchuk_buttons) & 0x03);
    [
        sx,
        sy,
        (ax >> 2) as u8,
        (ay >> 2) as u8,
        (az >> 2) as u8,
        b5,
    ]
}

pub(crate) fn classic_format1(input: &Input) -> [u8; 6] {
    let lx6 = (classic_stick(input.left[0]) >> 4) as u8;
    let ly6 = (classic_stick(input.left[1]) >> 4) as u8;
    let rx5 = (classic_stick(input.right[0]) >> 5) as u8;
    let ry5 = (classic_stick(input.right[1]) >> 5) as u8;
    let lt5 = classic_trigger(input.triggers[0]) >> 3;
    let rt5 = classic_trigger(input.triggers[1]) >> 3;
    let (b4, b5) = classic_buttons(input.classic_buttons);
    [
        ((rx5 & 0x18) << 3) | (lx6 & 0x3F),
        (((rx5 >> 1) & 0x03) << 6) | (ly6 & 0x3F),
        ((rx5 & 0x01) << 7) | (((lt5 >> 3) & 0x03) << 5) | (ry5 & 0x1F),
        ((lt5 & 0x07) << 5) | (rt5 & 0x1F),
        b4,
        b5,
    ]
}

pub(crate) fn classic_format2(input: &Input) -> [u8; 9] {
    let (lx, ly) = (classic_stick(input.left[0]), classic_stick(input.left[1]));
    let (rx, ry) = (classic_stick(input.right[0]), classic_stick(input.right[1]));
    let (lt, rt) = (
        classic_trigger(input.triggers[0]),
        classic_trigger(input.triggers[1]),
    );
    let (b4, b5) = classic_buttons(input.classic_buttons);
    let low = (((ry & 3) as u8) << 6)
        | (((ly & 3) as u8) << 4)
        | (((rx & 3) as u8) << 2)
        | ((lx & 3) as u8);
    [
        (lx >> 2) as u8,
        (rx >> 2) as u8,
        (ly >> 2) as u8,
        (ry >> 2) as u8,
        low,
        lt,
        rt,
        b4,
        b5,
    ]
}

pub(crate) fn classic_format3(input: &Input) -> [u8; 8] {
    let f2 = classic_format2(input);
    [f2[0], f2[1], f2[2], f2[3], f2[5], f2[6], f2[7], f2[8]]
}

fn motion_axis(rate: f32, polarity: f64) -> (u16, bool) {
    let r = f64::from(rate);
    let slow = r.abs() <= 440.0;
    let scaled = if slow {
        r * 13.768
    } else {
        r * 13.768 * 440.0 / 2000.0
    };
    (clamp_u16(8063.0 + polarity * scaled.round(), 16_383), slow)
}

pub(crate) fn motion_plus(input: &Input, ext_connected: bool) -> [u8; 6] {
    let (yaw, ys) = motion_axis(input.rates[0], -1.0);
    let (roll, rs) = motion_axis(input.rates[1], 1.0);
    let (pitch, ps) = motion_axis(input.rates[2], -1.0);
    [
        yaw as u8,
        roll as u8,
        pitch as u8,
        (((yaw >> 8) as u8) << 2) | (u8::from(ys) << 1) | u8::from(ps),
        (((roll >> 8) as u8) << 2) | (u8::from(rs) << 1) | u8::from(ext_connected),
        (((pitch >> 8) as u8) << 2) | 0x02,
    ]
}

pub(crate) fn nunchuk_passthrough(input: &Input, ext_connected: bool) -> [u8; 6] {
    let (sx, sy, ax, ay, az) = nunchuk_raw(input);
    let b4 = (((az >> 2) as u8) & 0xFE) | u8::from(ext_connected);
    let b5 = ((((az >> 1) & 0x03) as u8) << 6)
        | ((((ay >> 1) & 0x01) as u8) << 5)
        | ((((ax >> 1) & 0x01) as u8) << 4)
        | (((!input.nunchuk_buttons) & 0x03) << 2);
    [sx, sy, (ax >> 2) as u8, (ay >> 2) as u8, b4, b5]
}

pub(crate) fn classic_passthrough(input: &Input, ext_connected: bool) -> [u8; 6] {
    let f1 = classic_format1(input);
    [
        (f1[0] & 0xFE) | (f1[5] & 0x01),
        (f1[1] & 0xFE) | ((f1[5] >> 1) & 0x01),
        f1[2],
        f1[3],
        (f1[4] & 0xFE) | u8::from(ext_connected),
        f1[5] & 0xFC,
    ]
}

pub(crate) fn transform_byte(plain: u8, offset: usize, tables: &Tables) -> u8 {
    let idx = offset & 7;
    plain.wrapping_sub(tables.1[idx]) ^ tables.0[idx]
}
