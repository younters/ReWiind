#![cfg_attr(test, allow(clippy::unwrap_used))]

use std::f64::consts::PI;

use alchemii_audio::{Config, Stream};

const RATE_32K: u32 = 32_000;
const RATE_48K: u32 = 48_000;

fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn fill_frames(stream: &mut Stream, frames: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; frames * 2];
    stream.fill(&mut out);
    out
}

fn sine_pairs(rate: u32, freq_hz: f64, amp: f64, start_idx: u64, count: usize) -> Vec<[i16; 2]> {
    let mut pairs = Vec::with_capacity(count);
    let omega = 2.0 * PI * freq_hz / f64::from(rate);
    for i in 0..count {
        let phase = omega * (start_idx + i as u64) as f64;
        let l = (phase.sin() * amp).round() as i16;
        let r = (phase.cos() * amp).round() as i16;
        pairs.push([l, r]);
    }
    pairs
}

fn count_rising_zero_crossings(samples: &[f32], channel: usize) -> (usize, usize, usize) {
    let frames = samples.len() / 2;
    let mut count = 0usize;
    let mut first = 0usize;
    let mut last = 0usize;
    let mut prev = samples[channel];
    for f in 1..frames {
        let curr = samples[f * 2 + channel];
        if prev <= 0.0 && curr > 0.0 {
            if count == 0 {
                first = f;
            }
            last = f;
            count += 1;
        }
        prev = curr;
    }
    (count, first, last)
}

#[test]
fn config_default_and_stream_new_bounds() {
    assert_eq!(
        Config::default(),
        Config {
            host_rate: 48_000,
            latency_ms: 60,
        }
    );

    assert!(
        Stream::new(Config {
            host_rate: 0,
            latency_ms: 60,
        })
        .is_none()
    );
    assert!(
        Stream::new(Config {
            host_rate: 768_001,
            latency_ms: 60,
        })
        .is_none()
    );
    assert!(
        Stream::new(Config {
            host_rate: u32::MAX,
            latency_ms: 60,
        })
        .is_none()
    );

    for rate in [1, 44_100, 48_000, 96_000, 768_000] {
        let s = Stream::new(Config {
            host_rate: rate,
            latency_ms: 60,
        })
        .expect("valid host rate");
        let st = s.stats();
        assert_eq!(st.pushed, 0);
        assert_eq!(st.produced, 0);
        assert_eq!(st.dropped, 0);
        assert_eq!(st.underruns, 0);
        assert_eq!(st.buffered_ms, 0.0);
        assert_eq!(st.correction, 0.0);
    }

    // Latency below 20 ms clamps to 20 ms (960 pairs at 48 kHz).
    for low_ms in [0, 1, 19, 20] {
        let mut s = Stream::new(Config {
            host_rate: 48_000,
            latency_ms: low_ms,
        })
        .unwrap();
        s.push(RATE_48K, &vec![[16_384, 16_384]; 959]);
        let out = fill_frames(&mut s, 4);
        assert!(out.iter().all(|&x| x == 0.0));
        s.push(RATE_48K, &[[16_384, 16_384]]);
        let out = fill_frames(&mut s, 2);
        // Frame 0 is fade-in 0/240 = 0.0, frame 1 is 1/240 * 0.5 > 0.0.
        assert_eq!(out[0], 0.0);
        assert!(out[2] > 0.0);
    }

    // Latency above 300 ms clamps to 300 ms (14,400 pairs at 48 kHz).
    for high_ms in [300, 301, 1000, u32::MAX] {
        let mut s = Stream::new(Config {
            host_rate: 48_000,
            latency_ms: high_ms,
        })
        .unwrap();
        s.push(RATE_48K, &vec![[16_384, 16_384]; 14_399]);
        let out = fill_frames(&mut s, 4);
        assert!(out.iter().all(|&x| x == 0.0));
        s.push(RATE_48K, &[[16_384, 16_384]]);
        let out = fill_frames(&mut s, 2);
        assert_eq!(out[0], 0.0);
        assert!(out[2] > 0.0);
    }
}

#[test]
fn target_and_restart_thresholds_exact() {
    // 1. Default 60 ms at 48 kHz: 2879 silent, 2880 starts.
    let mut s = Stream::new(Config::default()).unwrap();
    s.push(RATE_48K, &vec![[16_384, -16_384]; 2_879]);
    let out = fill_frames(&mut s, 10);
    assert!(out.iter().all(|&x| x.to_bits() == 0.0f32.to_bits()));
    assert_eq!(s.stats().buffered_ms, 2_879.0 / 48.0);

    s.push(RATE_48K, &[[16_384, -16_384]]);
    assert_eq!(s.stats().buffered_ms, 60.0);
    let out = fill_frames(&mut s, 2);
    assert_eq!(out[0], 0.0);
    assert!(approx_eq(out[2], 0.5 / 240.0, 1e-6));
    assert!(approx_eq(out[3], -0.5 / 240.0, 1e-6));

    // 2. 60 ms at 32 kHz: 1919 silent, 1920 starts.
    let mut s32 = Stream::new(Config::default()).unwrap();
    s32.push(RATE_32K, &vec![[16_384, 16_384]; 1_919]);
    let out = fill_frames(&mut s32, 5);
    assert!(out.iter().all(|&x| x == 0.0));
    s32.push(RATE_32K, &[[16_384, 16_384]]);
    assert_eq!(s32.stats().buffered_ms, 60.0);
    let out = fill_frames(&mut s32, 2);
    assert_eq!(out[0], 0.0);
    assert!(out[2] > 0.0);

    // 3. Mixed 32 kHz (30 ms = 960 pairs) + 48 kHz (30 ms = 1440 pairs).
    let mut smix = Stream::new(Config::default()).unwrap();
    smix.push(RATE_32K, &vec![[16_384, 16_384]; 960]);
    smix.push(RATE_48K, &vec![[16_384, 16_384]; 1_439]);
    let out = fill_frames(&mut smix, 5);
    assert!(out.iter().all(|&x| x == 0.0));
    smix.push(RATE_48K, &[[16_384, 16_384]]);
    assert_eq!(smix.stats().buffered_ms, 60.0);
    let out = fill_frames(&mut smix, 2);
    assert!(out[2] > 0.0);

    // 4. Restart threshold after underrun, accounting for leftover pairs in buffer.
    let mut sr = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 20,
    })
    .unwrap();
    sr.push(RATE_48K, &vec![[16_384, 16_384]; 960]);
    // Consume until underrun happens.
    let mut hit_underrun = false;
    for _ in 0..1_200 {
        let _ = fill_frames(&mut sr, 1);
        if sr.stats().underruns == 1 {
            hit_underrun = true;
            break;
        }
    }
    assert!(hit_underrun);
    // Finish the remaining 239 frames of the 240-frame fade-out, plus 5 silent frames.
    let _ = fill_frames(&mut sr, 244);
    let leftover_pairs = (sr.stats().buffered_ms * 48.0).round() as usize;
    assert!(leftover_pairs < 3);

    // Push 1 pair short of 960 (20 ms): must stay silent.
    let need = 960 - leftover_pairs;
    sr.push(RATE_48K, &vec![[16_384, 16_384]; need - 1]);
    let out = fill_frames(&mut sr, 4);
    assert!(out.iter().all(|&x| x == 0.0));

    // Push the final pair to reach 20 ms exactly: must start playing immediately.
    sr.push(RATE_48K, &[[16_384, 16_384]]);
    assert_eq!(sr.stats().buffered_ms, 20.0);
    let out = fill_frames(&mut sr, 2);
    assert_eq!(out[0], 0.0);
    assert!(approx_eq(out[2], 0.5 / 240.0, 1e-6));

    // 5. Pushing enough data DURING fade-out must NOT start playing until fade-out finishes.
    let mut sf = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 20,
    })
    .unwrap();
    sf.push(RATE_48K, &vec![[16_384, 16_384]; 960]);
    loop {
        let _ = fill_frames(&mut sf, 1);
        if sf.stats().underruns == 1 {
            break;
        }
    }
    // Frame 0 of fade-out was just emitted. Push 40 ms right now (well above 20 ms target).
    sf.push(RATE_48K, &vec![[8_192, 8_192]; 1_920]);
    let before_ticks_ms = sf.stats().buffered_ms;
    // Remaining 239 frames of fade-out must continue fading out 0.5 -> 0 without consuming buffer.
    let fade_rest = fill_frames(&mut sf, 239);
    assert_eq!(sf.stats().buffered_ms, before_ticks_ms);
    for i in 0..239 {
        let expected = 0.5 * (239 - i) as f32 / 240.0;
        assert!(
            approx_eq(fade_rest[i * 2], expected, 1e-5),
            "fade frame {}: got {}, expected {}",
            i + 1,
            fade_rest[i * 2],
            expected
        );
    }
    // Next frame starts playing with fade-in: frame 0 is 0.0, frame 1 is > 0.0 and buffer shrinks.
    let restart = fill_frames(&mut sf, 2);
    assert_eq!(restart[0], 0.0);
    assert!(restart[2] > 0.0);
    assert!(sf.stats().buffered_ms < before_ticks_ms);
}

#[test]
fn fade_shapes_frame_by_frame() {
    // 48,000 Hz -> 5 ms = 240 frames exactly.
    let mut s = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 20,
    })
    .unwrap();
    s.push(RATE_48K, &vec![[16_384, -8_192]; 960]);

    // Fade-in: frames 0..240 are (i / 240) * [0.5, -0.25], frame 240 is [0.5, -0.25].
    let out = fill_frames(&mut s, 250);
    for i in 0..240 {
        let factor = i as f32 / 240.0;
        assert!(
            approx_eq(out[i * 2], 0.5 * factor, 1e-6),
            "48k fade-in L frame {i}: {}",
            out[i * 2]
        );
        assert!(
            approx_eq(out[i * 2 + 1], -0.25 * factor, 1e-6),
            "48k fade-in R frame {i}: {}",
            out[i * 2 + 1]
        );
    }
    for i in 240..250 {
        assert_eq!(out[i * 2], 0.5);
        assert_eq!(out[i * 2 + 1], -0.25);
    }

    // Drain until underrun triggers; first underrun frame is factor 240/240 = 1.0.
    let first_underrun_frame = loop {
        let f = fill_frames(&mut s, 1);
        if s.stats().underruns == 1 {
            break [f[0], f[1]];
        }
    };
    assert_eq!(first_underrun_frame, [0.5, -0.25]);

    // Remaining 239 fade-out frames plus 10 silent frames.
    let tail = fill_frames(&mut s, 249);
    for i in 0..239 {
        let factor = (239 - i) as f32 / 240.0;
        assert!(
            approx_eq(tail[i * 2], 0.5 * factor, 1e-6),
            "48k fade-out L frame {}: {}",
            i + 1,
            tail[i * 2]
        );
        assert!(
            approx_eq(tail[i * 2 + 1], -0.25 * factor, 1e-6),
            "48k fade-out R frame {}: {}",
            i + 1,
            tail[i * 2 + 1]
        );
    }
    for i in 239..249 {
        assert_eq!(tail[i * 2].to_bits(), 0.0f32.to_bits());
        assert_eq!(tail[i * 2 + 1].to_bits(), 0.0f32.to_bits());
    }

    // 44,100 Hz -> ceil(44,100 * 5 / 1000) = ceil(220.5) = 221 frames.
    let mut s44 = Stream::new(Config {
        host_rate: 44_100,
        latency_ms: 20,
    })
    .unwrap();
    s44.push(RATE_48K, &vec![[16_384, 16_384]; 960]);
    let out44 = fill_frames(&mut s44, 225);
    for i in 0..221 {
        let expected = 0.5 * i as f32 / 221.0;
        assert!(
            approx_eq(out44[i * 2], expected, 1e-6),
            "44.1k fade-in frame {i}: got {}, expected {expected}",
            out44[i * 2]
        );
    }
    assert_eq!(out44[221 * 2], 0.5);

    // Drain 44.1 kHz stream to underrun and verify 221-frame fade-out.
    loop {
        let f = fill_frames(&mut s44, 1);
        if s44.stats().underruns == 1 {
            assert_eq!(f[0], 0.5);
            break;
        }
    }
    let tail44 = fill_frames(&mut s44, 225);
    for i in 0..220 {
        let expected = 0.5 * (220 - i) as f32 / 221.0;
        assert!(
            approx_eq(tail44[i * 2], expected, 1e-6),
            "44.1k fade-out frame {}: got {}, expected {expected}",
            i + 1,
            tail44[i * 2]
        );
    }
    for i in 220..225 {
        assert_eq!(tail44[i * 2].to_bits(), 0.0f32.to_bits());
    }
}

#[test]
fn capacity_and_dropped_counts_exact() {
    // 1. Invalid rates ignored and counted in dropped.
    let mut s = Stream::new(Config::default()).unwrap();
    s.push(0, &[[100, 100]; 5]);
    s.push(44_100, &[[100, 100]; 7]);
    s.push(96_000, &[[100, 100]; 3]);
    s.push(RATE_48K, &[]);
    assert_eq!(s.stats().pushed, 0);
    assert_eq!(s.stats().dropped, 15);
    assert_eq!(s.stats().buffered_ms, 0.0);

    // 2. Exact 500 ms at 48 kHz = 24,000 pairs, then +10 drops 10.
    let mut s48 = Stream::new(Config::default()).unwrap();
    s48.push(RATE_48K, &vec![[1_000, 1_000]; 24_000]);
    assert_eq!(s48.stats().pushed, 24_000);
    assert_eq!(s48.stats().dropped, 0);
    assert_eq!(s48.stats().buffered_ms, 500.0);

    s48.push(RATE_48K, &[[2_000, 2_000]; 10]);
    assert_eq!(s48.stats().pushed, 24_010);
    assert_eq!(s48.stats().dropped, 10);
    assert_eq!(s48.stats().buffered_ms, 500.0);

    // 3. Mixed 32 kHz (16,000 pairs = 48,000 ticks) + 1 pair at 48 kHz (2 ticks):
    // drops 1 oldest 32 kHz pair (3 ticks), leaving 47,999 ticks = 47,999 / 96 ms.
    let mut sm1 = Stream::new(Config::default()).unwrap();
    sm1.push(RATE_32K, &vec![[100, 100]; 16_000]);
    assert_eq!(sm1.stats().dropped, 0);
    assert_eq!(sm1.stats().buffered_ms, 500.0);
    sm1.push(RATE_48K, &[[200, 200]]);
    assert_eq!(sm1.stats().pushed, 16_001);
    assert_eq!(sm1.stats().dropped, 1);
    assert_eq!(sm1.stats().buffered_ms, 47_999.0 / 96.0);

    // 4. Mixed 48 kHz (24,000 pairs = 48,000 ticks) + 1 pair at 32 kHz (3 ticks):
    // must drop 2 oldest 48 kHz pairs (4 ticks), leaving 47,999 ticks.
    let mut sm2 = Stream::new(Config::default()).unwrap();
    sm2.push(RATE_48K, &vec![[100, 100]; 24_000]);
    sm2.push(RATE_32K, &[[200, 200]]);
    assert_eq!(sm2.stats().pushed, 24_001);
    assert_eq!(sm2.stats().dropped, 2);
    assert_eq!(sm2.stats().buffered_ms, 47_999.0 / 96.0);

    // 5. Push itself longer than 500 ms drops existing buffer + excess from beginning of push.
    let mut sover = Stream::new(Config::default()).unwrap();
    sover.push(RATE_48K, &vec![[1_000, 1_000]; 100]);
    let mut big = vec![[4_096, 4_096]; 1_000]; // will be dropped from beginning
    big.extend(vec![[16_384, -16_384]; 24_000]); // kept
    sover.push(RATE_48K, &big);
    assert_eq!(sover.stats().pushed, 25_100);
    assert_eq!(sover.stats().dropped, 1_100);
    assert_eq!(sover.stats().buffered_ms, 500.0);
    // Verify kept tail is what plays (amplitude 0.5 / -0.5 after 240-frame fade-in).
    let out = fill_frames(&mut sover, 250);
    assert_eq!(out[245 * 2], 0.5);
    assert_eq!(out[245 * 2 + 1], -0.5);

    // 6. Overflow while playing moves read position to new oldest pair and starts a 5 ms fade-in.
    let mut splay = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 20,
    })
    .unwrap();
    splay.push(RATE_48K, &vec![[8_192, 8_192]; 2_000]);
    let before = fill_frames(&mut splay, 300);
    assert_eq!(before[299 * 2], 0.25);

    // Push 24,000 pairs of 0.5 -> drops all remaining old pairs (1,700) and starts 5 ms fade-in!
    splay.push(RATE_48K, &vec![[16_384, 16_384]; 24_000]);
    assert_eq!(splay.stats().dropped, 1_700);
    assert_eq!(splay.stats().buffered_ms, 500.0);
    let after = fill_frames(&mut splay, 245);
    for i in 0..240 {
        let expected = 0.5 * i as f32 / 240.0;
        assert!(
            approx_eq(after[i * 2], expected, 1e-6),
            "overflow fade-in frame {i}: got {}, expected {expected}",
            after[i * 2]
        );
    }
    assert_eq!(after[240 * 2], 0.5);
}

#[test]
fn rate_change_accounting_and_audio_transition() {
    // Verify exact buffered_ms accounting across interleaved 32 kHz and 48 kHz pushes.
    let mut s = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 60,
    })
    .unwrap();
    s.push(RATE_32K, &vec![[0, 0]; 320]); // 10 ms = 960 ticks
    assert_eq!(s.stats().buffered_ms, 10.0);
    s.push(RATE_48K, &vec![[0, 0]; 960]); // 20 ms = 1920 ticks
    assert_eq!(s.stats().buffered_ms, 30.0);
    s.push(RATE_32K, &vec![[0, 0]; 160]); // 5 ms = 480 ticks
    assert_eq!(s.stats().buffered_ms, 35.0);

    // Switch guest rate mid-stream on a 440 Hz sine: 2 s at 32 kHz -> 2 s at 48 kHz -> 2 s at 32 kHz.
    let mut sr = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 60,
    })
    .unwrap();
    let freq = 440.0;
    let amp = 16_384.0;
    let mut out_all = Vec::new();
    let mut time_s = 0.0f64;

    // Pre-fill 60 ms at 32 kHz.
    let push_sine_segment = |stream: &mut Stream, rate: u32, pairs: usize, t_s: &mut f64| {
        let dt = 1.0 / f64::from(rate);
        let mut buf = Vec::with_capacity(pairs);
        for _ in 0..pairs {
            let v = (2.0 * PI * freq * *t_s).sin() * amp;
            let s = v.round() as i16;
            buf.push([s, s]);
            *t_s += dt;
        }
        stream.push(rate, &buf);
    };

    push_sine_segment(&mut sr, RATE_32K, 1_920, &mut time_s); // 60 ms at 32 kHz
    // Drain 5 ms first so the 10 ms push/fill sawtooth starts centered at [55, 65] ms around 60 ms.
    out_all.extend(fill_frames(&mut sr, 240));

    // Run 6 seconds in 10 ms chunks: 2 s @ 32k, 2 s @ 48k, 2 s @ 32k.
    let mut last_after_push = 0.0f64;
    let mut last_after_fill = 0.0f64;
    for chunk in 0..600 {
        let rate = if (200..400).contains(&chunk) {
            RATE_48K
        } else {
            RATE_32K
        };
        let n_pairs = (rate / 100) as usize; // exact 10 ms
        push_sine_segment(&mut sr, rate, n_pairs, &mut time_s);
        last_after_push = sr.stats().buffered_ms;
        out_all.extend(fill_frames(&mut sr, 480)); // exact 10 ms at 48 kHz
        last_after_fill = sr.stats().buffered_ms;
    }

    assert_eq!(sr.stats().dropped, 0);
    assert_eq!(sr.stats().underruns, 0);
    // 10 ms push/fill sawtooth centers around the 60 ms target (~[55, 65] ms).
    let midpoint = 0.5 * (last_after_push + last_after_fill);
    assert!(
        (midpoint - 60.0).abs() < 1.0,
        "midpoint {midpoint} not centered near 60 ms"
    );

    // Check frequency in each of the 3 segments (skipping transition margins).
    for (seg_idx, (start_f, end_f)) in [
        (24_000usize, 88_000usize),
        (120_000, 184_000),
        (216_000, 280_000),
    ]
    .into_iter()
    .enumerate()
    {
        let slice = &out_all[start_f * 2..end_f * 2];
        let (crossings, first, last) = count_rising_zero_crossings(slice, 0);
        let measured = (crossings - 1) as f64 * 48_000.0 / (last - first) as f64;
        let rel_err = (measured - freq).abs() / freq;
        assert!(
            rel_err < 0.001,
            "segment {seg_idx}: measured {measured:.3} Hz (err {:.4}%)",
            rel_err * 100.0
        );
    }

    // Check continuity across the entire 6 s after initial 5 ms fade-in.
    let analytic_max_step = 2.0 * PI * freq * 0.5 / 48_000.0 * 1.005;
    let mut max_step = 0.0f32;
    for f in 241..(out_all.len() / 2) {
        let step = (out_all[f * 2] - out_all[(f - 1) * 2]).abs();
        if step > max_step {
            max_step = step;
        }
    }
    assert!(
        f64::from(max_step) <= analytic_max_step + 0.005,
        "rate-change max step {max_step} exceeded bound {}",
        analytic_max_step + 0.005
    );
}

#[test]
fn constant_and_sine_all_rate_pairs() {
    let guest_rates = [RATE_32K, RATE_48K];
    let host_rates = [44_100u32, 48_000, 96_000];

    // 1. Constant levels across all 6 rate pairs.
    for &gr in &guest_rates {
        for &hr in &host_rates {
            let mut s = Stream::new(Config {
                host_rate: hr,
                latency_ms: 20,
            })
            .unwrap();
            let pairs = vec![[i16::MIN, i16::MAX]; (gr / 10) as usize]; // 100 ms
            s.push(gr, &pairs);
            let fade_frames = (u64::from(hr) * 5).div_ceil(1000) as usize;
            let total_frames = fade_frames + 500;
            let out = fill_frames(&mut s, total_frames);
            let expected_r = 32_767.0f32 / 32_768.0;
            for f in fade_frames..total_frames {
                assert_eq!(out[f * 2], -1.0, "gr={gr} hr={hr} frame={f} L");
                assert!(
                    approx_eq(out[f * 2 + 1], expected_r, 1e-6),
                    "gr={gr} hr={hr} frame={f} R: got {}, expected {expected_r}",
                    out[f * 2 + 1]
                );
            }
        }
    }

    // 2. 10-second 440 Hz sine across all 6 rate pairs: frequency within 0.1% and continuity.
    let freq = 440.0f64;
    let amp = 16_384.0f64;
    let amp_norm = amp / 32_768.0;

    for &gr in &guest_rates {
        for &hr in &host_rates {
            let mut s = Stream::new(Config {
                host_rate: hr,
                latency_ms: 60,
            })
            .unwrap();
            // Pre-fill exact 60 ms.
            let prefill = (gr as usize * 60) / 1000;
            let mut pushed_idx = 0u64;
            s.push(gr, &sine_pairs(gr, freq, amp, pushed_idx, prefill));
            pushed_idx += prefill as u64;

            // 10 seconds in 10 ms steps (1,000 chunks).
            let host_chunk = (hr / 100) as usize; // exact for 44_100 (441), 48_000 (480), 96_000 (960)
            let guest_chunk = (gr / 100) as usize; // exact for 32_000 (320), 48_000 (480)
            let fade_frames = (u64::from(hr) * 5).div_ceil(1000) as usize;

            let mut out = vec![0.0f32; host_chunk * 2];
            let mut prev_l = 0.0f32;
            let mut have_prev = false;
            let mut max_step = 0.0f32;
            let mut peak = 0.0f32;
            let mut crossings = 0usize;
            let mut first_cross = 0usize;
            let mut last_cross = 0usize;
            let mut frame_idx = 0usize;

            for _ in 0..1_000 {
                s.push(gr, &sine_pairs(gr, freq, amp, pushed_idx, guest_chunk));
                pushed_idx += guest_chunk as u64;
                s.fill(&mut out);

                for f in 0..host_chunk {
                    let l = out[f * 2];
                    if frame_idx >= fade_frames {
                        let a = l.abs();
                        if a > peak {
                            peak = a;
                        }
                        if have_prev {
                            let step = (l - prev_l).abs();
                            if step > max_step {
                                max_step = step;
                            }
                            if prev_l <= 0.0 && l > 0.0 {
                                if crossings == 0 {
                                    first_cross = frame_idx;
                                }
                                last_cross = frame_idx;
                                crossings += 1;
                            }
                        }
                        prev_l = l;
                        have_prev = true;
                    }
                    frame_idx += 1;
                }
            }

            assert_eq!(s.stats().dropped, 0, "gr={gr} hr={hr}");
            assert_eq!(s.stats().underruns, 0, "gr={gr} hr={hr}");

            let measured_freq =
                (crossings - 1) as f64 * f64::from(hr) / (last_cross - first_cross) as f64;
            let rel_err = (measured_freq - freq).abs() / freq;
            assert!(
                rel_err < 0.001,
                "gr={gr} hr={hr}: measured {measured_freq:.4} Hz, err {:.5}%",
                rel_err * 100.0
            );
            assert!(
                (f64::from(peak) - amp_norm).abs() < 0.005,
                "gr={gr} hr={hr}: peak {peak} vs {amp_norm}"
            );

            let analytic_step = 2.0 * PI * freq * amp_norm / f64::from(hr) * 1.005;
            assert!(
                f64::from(max_step) <= analytic_step + 0.002,
                "gr={gr} hr={hr}: max step {max_step} > analytic {analytic_step} + 0.002"
            );
        }
    }
}

#[test]
fn callback_sizes_identical_output() {
    let sizes = [1usize, 2, 3, 64, 511, 4_096];
    let total_frames = 12_000usize;

    // Pre-generate a rich input signal with a rate switch and enough data to avoid underrun.
    let part1 = sine_pairs(RATE_32K, 330.0, 20_000.0, 0, 5_000);
    let part2 = sine_pairs(RATE_48K, 550.0, 18_000.0, 0, 10_000);

    let run_with_chunk = |chunk_frames: usize| -> Vec<u32> {
        let mut s = Stream::new(Config {
            host_rate: 44_100,
            latency_ms: 60,
        })
        .unwrap();
        s.push(RATE_32K, &part1);
        s.push(RATE_48K, &part2);

        let mut all = Vec::with_capacity(total_frames * 2);
        let mut done = 0;
        let mut buf = vec![0.0f32; chunk_frames * 2];
        while done < total_frames {
            let n = (total_frames - done).min(chunk_frames);
            s.fill(&mut buf[..n * 2]);
            all.extend(buf[..n * 2].iter().map(|x| x.to_bits()));
            done += n;
        }
        all
    };

    let reference = run_with_chunk(sizes[0]);
    for &sz in &sizes[1..] {
        let got = run_with_chunk(sz);
        assert_eq!(got, reference, "callback size {sz} differed from size 1");
    }
}

#[test]
fn correction_sign_limit_slew_and_underrun_persistence() {
    // 1. Positive correction when overfilled, clamped to +0.005, slew <= 0.000005 per frame.
    let mut s_hi = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 60,
    })
    .unwrap();
    let chunk = vec![[1_000, 1_000]; 480];
    s_hi.push(RATE_48K, &vec![[1_000, 1_000]; 24_000]); // 500 ms (error = +7.33)
    let mut prev_corr = 0.0f64;
    let mut frame_buf = [0.0f32; 2];

    for step_idx in 0..100_000 {
        if step_idx % 480 == 0 {
            s_hi.push(RATE_48K, &chunk);
        }
        s_hi.fill(&mut frame_buf);
        let corr = s_hi.stats().correction;
        assert!(corr >= 0.0, "expected non-negative correction, got {corr}");
        assert!(corr <= 0.005, "correction exceeded +0.005: {corr}");
        assert!(
            (corr - prev_corr).abs() <= 0.000_005 + 1e-15,
            "slew violated: {prev_corr} -> {corr}"
        );
        prev_corr = corr;
    }
    assert!(
        (prev_corr - 0.005).abs() < 1e-9,
        "expected saturation at +0.005, got {prev_corr}"
    );

    // 2. Negative correction when underfilled, clamped to -0.005, slew <= 0.000005 per frame.
    let mut s_lo = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 300,
    })
    .unwrap();
    // Start at 300 ms, then feed slowly so buffer stays well below 300 ms without underrunning.
    s_lo.push(RATE_48K, &vec![[1_000, 1_000]; 14_400]); // 300 ms
    let _ = fill_frames(&mut s_lo, 13_000); // drop down to ~29 ms (error ≈ -0.90)
    prev_corr = s_lo.stats().correction;
    for _ in 0..200_000 {
        // Keep ~1000 pairs buffered (~20.8 ms vs 300 ms target -> error ≈ -0.93 -> target_corr = -0.005).
        if s_lo.stats().buffered_ms < 20.0 {
            s_lo.push(RATE_48K, &[[1_000, 1_000]; 100]);
        }
        s_lo.fill(&mut frame_buf);
        let corr = s_lo.stats().correction;
        assert!(corr >= -0.005, "correction below -0.005: {corr}");
        assert!(
            (corr - prev_corr).abs() <= 0.000_005 + 1e-15,
            "slew violated: {prev_corr} -> {corr}"
        );
        prev_corr = corr;
    }
    assert!(
        (prev_corr - (-0.005)).abs() < 1e-6,
        "expected saturation near -0.005, got {prev_corr}"
    );

    // 3. Correction kept across underrun, smoothed_error reset on restart, slew still respected.
    // Drain s_lo to underrun.
    while s_lo.stats().underruns == 0 {
        s_lo.fill(&mut frame_buf);
    }
    let corr_at_underrun = s_lo.stats().correction;
    assert!(corr_at_underrun < -0.004);
    // Fade-out + silence must not modify correction.
    let _ = fill_frames(&mut s_lo, 1_000);
    assert_eq!(s_lo.stats().correction, corr_at_underrun);

    // Restart at exact target (300 ms = 14,400 pairs): smoothed_error resets to 0,
    // so target_corr = 0 and correction slews toward 0 by exactly +0.000005 on frame 0!
    let leftover = (s_lo.stats().buffered_ms * 48.0).round() as usize;
    s_lo.push(RATE_48K, &vec![[1_000, 1_000]; 14_400 - leftover]);
    assert_eq!(s_lo.stats().buffered_ms, 300.0);
    s_lo.fill(&mut frame_buf);
    let corr_after_restart = s_lo.stats().correction;
    assert!(
        ((corr_after_restart - corr_at_underrun) - 0.000_005).abs() < 1e-12,
        "expected exact +0.000005 slew step on restart, got {} -> {}",
        corr_at_underrun,
        corr_after_restart
    );
}

#[test]
fn volume_ramp_frame_by_frame_and_mute_mid_ramp() {
    let mut s = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 20,
    })
    .unwrap();
    // Push 200 ms of constant [16_384, -16_384] -> [0.5, -0.5].
    s.push(RATE_48K, &vec![[16_384, -16_384]; 9_600]);

    // Finish initial 5 ms fade-in; initial gain is 1.0 immediately.
    let init = fill_frames(&mut s, 250);
    assert_eq!(init[240 * 2], 0.5);
    assert_eq!(init[240 * 2 + 1], -0.5);

    // NaN ignored; out-of-range clamped.
    s.set_volume(f32::NAN);
    let check_nan = fill_frames(&mut s, 2);
    assert_eq!(check_nan[0], 0.5);

    s.set_volume(5.0);
    let check_hi = fill_frames(&mut s, 2);
    assert_eq!(check_hi[0], 0.5);

    // Ramp volume 1.0 -> 0.0 over 10 ms = 480 frames at 48 kHz.
    s.set_volume(-1.0); // clamps to 0.0
    let down = fill_frames(&mut s, 490);
    for i in 0..480 {
        let expected_gain = (480 - 1 - i) as f32 / 480.0;
        assert!(
            approx_eq(down[i * 2], 0.5 * expected_gain, 1e-6),
            "vol down frame {i}: got {}, expected {}",
            down[i * 2],
            0.5 * expected_gain
        );
    }
    for i in 479..490 {
        assert_eq!(down[i * 2].to_bits(), 0.0f32.to_bits());
        assert_eq!(down[i * 2 + 1].to_bits(), 0.0f32.to_bits());
    }

    // Ramp volume 0.0 -> 1.0 for 120 frames (reaches gain = 120/480 = 0.25), then mute mid-ramp!
    s.set_volume(1.0);
    let up_partial = fill_frames(&mut s, 120);
    for i in 0..120 {
        let expected_gain = (i + 1) as f32 / 480.0;
        assert!(
            approx_eq(up_partial[i * 2], 0.5 * expected_gain, 1e-6),
            "vol up frame {i}: got {}, expected {}",
            up_partial[i * 2],
            0.5 * expected_gain
        );
    }

    // Mute in the middle of the ramp: gain must reverse smoothly from 120/480 down to 0 in 120 frames.
    s.set_muted(true);
    let mute_down = fill_frames(&mut s, 130);
    for i in 0..120 {
        let expected_gain = (120 - 1 - i) as f32 / 480.0;
        assert!(
            approx_eq(mute_down[i * 2], 0.5 * expected_gain, 1e-6),
            "mute mid-ramp frame {i}: got {}, expected {}",
            mute_down[i * 2],
            0.5 * expected_gain
        );
    }
    for i in 119..130 {
        assert_eq!(mute_down[i * 2].to_bits(), 0.0f32.to_bits());
    }

    // Changing volume while muted keeps exact silence; unmuting ramps to the new volume (0.5 in 240 frames).
    s.set_volume(0.5);
    let still_muted = fill_frames(&mut s, 50);
    assert!(still_muted.iter().all(|&x| x.to_bits() == 0.0f32.to_bits()));

    s.set_muted(false);
    let unmute_up = fill_frames(&mut s, 250);
    for i in 0..240 {
        let expected_gain = (i + 1) as f32 / 480.0;
        assert!(
            approx_eq(unmute_up[i * 2], 0.5 * expected_gain, 1e-6),
            "unmute frame {i}: got {}, expected {}",
            unmute_up[i * 2],
            0.5 * expected_gain
        );
    }
    for i in 239..250 {
        assert!(approx_eq(unmute_up[i * 2], 0.25, 1e-6));
    }
}

#[test]
fn odd_fill_lengths_and_no_panic_edge_cases() {
    let mut s = Stream::new(Config {
        host_rate: 48_000,
        latency_ms: 20,
    })
    .unwrap();
    s.push(RATE_48K, &vec![[16_384, -16_384]; 2_000]);

    // Empty slice.
    s.fill(&mut []);
    assert_eq!(s.stats().produced, 0);

    // Length 1: sets trailing element to 0.0, produces 0 frames.
    let mut one = [f32::NAN];
    s.fill(&mut one);
    assert_eq!(one[0].to_bits(), 0.0f32.to_bits());
    assert_eq!(s.stats().produced, 0);

    // Finish fade-in cleanly.
    let _ = fill_frames(&mut s, 240);
    assert_eq!(s.stats().produced, 240);

    // Length 3: 1 stereo frame + trailing 0.0.
    let mut three = [99.0, 99.0, -42.0];
    s.fill(&mut three);
    assert_eq!(three[0], 0.5);
    assert_eq!(three[1], -0.5);
    assert_eq!(three[2].to_bits(), 0.0f32.to_bits());
    assert_eq!(s.stats().produced, 241);

    // Length 101: 50 stereo frames + trailing 0.0.
    let mut odd = vec![f32::INFINITY; 101];
    s.fill(&mut odd);
    assert_eq!(odd[100].to_bits(), 0.0f32.to_bits());
    assert_eq!(odd[98], 0.5);
    assert_eq!(odd[99], -0.5);
    assert_eq!(s.stats().produced, 291);

    // Catmull-Rom overshoot clamping on full-scale alternating square wave.
    let mut s_clamp = Stream::new(Config {
        host_rate: 96_000,
        latency_ms: 20,
    })
    .unwrap();
    let mut square = Vec::with_capacity(2_000);
    for i in 0..2_000 {
        let v = if (i / 2) % 2 == 0 { i16::MAX } else { i16::MIN };
        square.push([v, -v.saturating_add(1)]);
    }
    s_clamp.push(RATE_48K, &square);
    let out = fill_frames(&mut s_clamp, 3_000);
    assert!(out.iter().all(|&x| (-1.0..=1.0).contains(&x)));

    // Extreme host rates: 1 Hz and 768,000 Hz must never panic.
    let mut s_min = Stream::new(Config {
        host_rate: 1,
        latency_ms: 20,
    })
    .unwrap();
    s_min.push(RATE_48K, &vec![[10_000, -10_000]; 1_000]);
    let out_min = fill_frames(&mut s_min, 10);
    assert!(out_min.iter().all(|&x| (-1.0..=1.0).contains(&x)));

    let mut s_max = Stream::new(Config {
        host_rate: 768_000,
        latency_ms: 20,
    })
    .unwrap();
    s_max.push(RATE_32K, &vec![[10_000, -10_000]; 700]);
    let out_max = fill_frames(&mut s_max, 5_000);
    assert!(out_max.iter().all(|&x| (-1.0..=1.0).contains(&x)));
}

#[test]
fn bursts_5ms_16_7ms_50ms() {
    // Test bursts of 5 ms (240 pairs), 16.7 ms (~801.6 pairs), and 50 ms (2400 pairs) at 48 kHz,
    // delivered at the exact real-time average rate while the host drains in 5 ms callbacks.
    let cases: [(&str, f64, u32); 3] = [
        ("5 ms", 5.0, 60),
        ("16.7 ms", 16.7, 60),
        ("50 ms", 50.0, 60),
    ];

    for (label, burst_ms, latency_ms) in cases {
        let mut s = Stream::new(Config {
            host_rate: 48_000,
            latency_ms,
        })
        .unwrap();
        let prefill = (48_000 * latency_ms as usize) / 1000;
        let mut idx = 0u64;
        s.push(
            RATE_48K,
            &sine_pairs(RATE_48K, 440.0, 16_384.0, idx, prefill),
        );
        idx += prefill as u64;

        let pairs_per_burst = 48.0 * burst_ms;
        let total_bursts = (10_000.0 / burst_ms).round() as usize; // 10 seconds
        let mut push_accum = 0.0f64;
        let mut fill_accum = 0.0f64;
        let mut out = vec![0.0f32; 480]; // 240-frame (5 ms) host callbacks
        let mut last_high = 0.0f64;
        let mut last_low = 0.0f64;

        for _ in 0..total_bursts {
            push_accum += pairs_per_burst;
            let n_push = push_accum.floor() as usize;
            push_accum -= n_push as f64;
            s.push(
                RATE_48K,
                &sine_pairs(RATE_48K, 440.0, 16_384.0, idx, n_push),
            );
            idx += n_push as u64;
            last_high = s.stats().buffered_ms;

            fill_accum += pairs_per_burst;
            let mut to_fill = fill_accum.floor() as usize;
            fill_accum -= to_fill as f64;
            while to_fill > 0 {
                let step = to_fill.min(240);
                s.fill(&mut out[..step * 2]);
                to_fill -= step;
            }
            last_low = s.stats().buffered_ms;
        }

        let st = s.stats();
        assert_eq!(st.dropped, 0, "{label}: unexpected drops");
        assert_eq!(st.underruns, 0, "{label}: unexpected underruns");
        // Sawtooth centers symmetrically around target latency_ms: [target - burst/2, target + burst/2].
        let midpoint = 0.5 * (last_high + last_low);
        assert!(
            (midpoint - f64::from(latency_ms)).abs() < 2.0,
            "{label}: sawtooth [{last_low:.2}, {last_high:.2}] midpoint {midpoint:.2} not near {latency_ms}"
        );
    }
}

#[test]
fn determinism_bit_exact() {
    let run_scenario = || {
        let mut s = Stream::new(Config {
            host_rate: 44_100,
            latency_ms: 45,
        })
        .unwrap();
        let mut out = Vec::new();
        let mut tmp = vec![0.0f32; 513]; // odd length on purpose

        s.push(RATE_32K, &sine_pairs(RATE_32K, 261.63, 18_000.0, 0, 1_600));
        s.fill(&mut tmp);
        out.extend(tmp.iter().map(|x| x.to_bits()));

        s.set_volume(0.6);
        s.push(RATE_48K, &sine_pairs(RATE_48K, 523.25, 22_000.0, 0, 2_000));
        s.fill(&mut tmp[..400]);
        out.extend(tmp[..400].iter().map(|x| x.to_bits()));

        s.set_muted(true);
        s.fill(&mut tmp[..200]);
        out.extend(tmp[..200].iter().map(|x| x.to_bits()));

        s.set_muted(false);
        // Trigger underrun.
        let mut drain = vec![0.0f32; 8_000];
        s.fill(&mut drain);
        out.extend(drain.iter().map(|x| x.to_bits()));

        // Trigger overflow.
        s.push(RATE_48K, &sine_pairs(RATE_48K, 440.0, 12_000.0, 0, 25_000));
        s.fill(&mut tmp);
        out.extend(tmp.iter().map(|x| x.to_bits()));

        (out, s.stats())
    };

    let (out1, st1) = run_scenario();
    let (out2, st2) = run_scenario();
    assert_eq!(out1, out2);
    assert_eq!(st1, st2);

    // Also verify Stream::clone produces bit-identical continuation.
    let mut a = Stream::new(Config::default()).unwrap();
    a.push(RATE_48K, &sine_pairs(RATE_48K, 440.0, 15_000.0, 0, 4_000));
    let _ = fill_frames(&mut a, 300);
    let mut b = a.clone();
    let tail = sine_pairs(RATE_32K, 330.0, 14_000.0, 0, 2_000);
    a.push(RATE_32K, &tail);
    b.push(RATE_32K, &tail);
    let out_a: Vec<u32> = fill_frames(&mut a, 1_500)
        .into_iter()
        .map(f32::to_bits)
        .collect();
    let out_b: Vec<u32> = fill_frames(&mut b, 1_500)
        .into_iter()
        .map(f32::to_bits)
        .collect();
    assert_eq!(out_a, out_b);
    assert_eq!(a.stats(), b.stats());
}

#[test]
fn long_run_10_minutes_drift_both_signs() {
    // Spec section 3, item 2:
    // Producer 0.3% fast and 0.3% slow for 10 minutes of audio (600 s at 48 kHz = 28,800,000 frames):
    // no drops or underruns after the first two seconds, buffered time within 25% of target.
    for drift in [0.003f64, -0.003f64] {
        let mut s = Stream::new(Config::default()).unwrap(); // 48,000 Hz, 60 ms target
        let target_ms = 60.0f64;

        // Pre-fill target latency (60 ms = 2,880 pairs).
        let block = vec![[12_345, -12_345]; 2_880];
        s.push(RATE_48K, &block);

        // 10 minutes = 600 s = 60,000 blocks of 10 ms (480 host frames each).
        let host_block_frames = 480usize;
        let total_blocks = 60_000usize;
        let settle_blocks = 200usize; // first 2 seconds
        let mut out = vec![0.0f32; host_block_frames * 2];
        let push_buf = vec![[12_345, -12_345]; 512];

        let mut producer_accum = 0.0f64;
        let exact_pairs_per_block = host_block_frames as f64 * (1.0 + drift);

        let mut drops_at_2s = 0u64;
        let mut underruns_at_2s = 0u64;
        let mut min_buf_ms = f64::INFINITY;
        let mut max_buf_ms = f64::NEG_INFINITY;

        for b in 0..total_blocks {
            producer_accum += exact_pairs_per_block;
            let n_push = producer_accum.floor() as usize;
            producer_accum -= n_push as f64;
            s.push(RATE_48K, &push_buf[..n_push]);
            s.fill(&mut out);

            if b == settle_blocks {
                let st = s.stats();
                drops_at_2s = st.dropped;
                underruns_at_2s = st.underruns;
            }
            if b >= settle_blocks {
                let bm = s.stats().buffered_ms;
                if bm < min_buf_ms {
                    min_buf_ms = bm;
                }
                if bm > max_buf_ms {
                    max_buf_ms = bm;
                }
            }
        }

        let st = s.stats();
        assert_eq!(st.produced, 28_800_000);
        assert_eq!(
            st.dropped, drops_at_2s,
            "drift {drift}: drops after 2 s ({} -> {})",
            drops_at_2s, st.dropped
        );
        assert_eq!(
            st.underruns, underruns_at_2s,
            "drift {drift}: underruns after 2 s ({} -> {})",
            underruns_at_2s, st.underruns
        );
        assert!(
            min_buf_ms >= target_ms * 0.75 && max_buf_ms <= target_ms * 1.25,
            "drift {drift}: buffered_ms range [{min_buf_ms:.3}, {max_buf_ms:.3}] outside +/-25% of {target_ms}"
        );
        assert!(
            (st.correction - drift).abs() < 0.0005,
            "drift {drift}: final correction {} did not converge near {drift}",
            st.correction
        );
    }
}
