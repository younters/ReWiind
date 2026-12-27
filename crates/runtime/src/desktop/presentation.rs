//! Desktop surface policy and the window's clock (spec 04c §5).

use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Vsync {
    #[default]
    Default,
    On,
    Off,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum FramePacing {
    #[default]
    Default,
    Guest,
    Immediate,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Options {
    pub vsync: Vsync,
    pub pacing: FramePacing,
}

impl Options {
    pub fn validate(self) -> Result<(), String> {
        if self.pacing == FramePacing::Immediate && self.vsync == Vsync::On {
            return Err("--frame-pacing immediate conflicts with --vsync on".into());
        }
        Ok(())
    }

    pub fn check_target(self, window: bool) -> Result<(), String> {
        if !window && (self.vsync != Vsync::Default || self.pacing != FramePacing::Default) {
            return Err("--vsync and --frame-pacing overrides require a desktop window".into());
        }
        Ok(())
    }
}

#[cfg(feature = "window-shell")]
mod window {
    use super::{FramePacing, Options, Vsync};
    use crate::Frame;
    use std::{
        collections::VecDeque,
        time::{Duration, Instant},
    };

    impl Options {
        /// Whether the surface syncs to the display. The default is on (FIFO on Vulkan).
        pub fn vsync_on(self) -> bool {
            match (self.vsync, self.pacing) {
                (Vsync::Default, FramePacing::Immediate) | (Vsync::Off, _) => false,
                (Vsync::Default | Vsync::On, _) => true,
            }
        }
    }

    const REANCHOR: Duration = Duration::from_millis(100);
    // Retry a temporary surface error even if no further field arrives.
    const SURFACE_RETRY: Duration = Duration::from_millis(2);

    #[derive(Clone, Copy)]
    pub(crate) struct FieldTime {
        number: u64,
        pub cycle: u64,
        period: u64,
    }

    impl From<&Frame> for FieldTime {
        fn from(frame: &Frame) -> Self {
            Self {
                number: frame.number,
                cycle: frame.time,
                period: frame.field_cycles,
            }
        }
    }

    struct Field<T> {
        cycle: u64,
        picture: T,
    }

    /// Queues ready window pictures. Deadlines and retries never wait in the guest loop.
    pub(crate) struct Pacer<T> {
        mode: FramePacing,
        hz: u64,
        origin: Option<(u64, Instant)>,
        preceding: Option<FieldTime>,
        ready: VecDeque<Field<T>>,
    }

    impl<T> Pacer<T> {
        pub(crate) fn new(mode: FramePacing, hz: u32) -> Option<Self> {
            (mode != FramePacing::Default).then(|| Self::window(mode, hz))
        }

        pub(crate) fn window(mode: FramePacing, hz: u32) -> Self {
            Self {
                mode,
                hz: u64::from(hz),
                origin: None,
                preceding: None,
                ready: VecDeque::new(),
            }
        }

        pub fn reset(&mut self) {
            self.origin = None;
            self.preceding = None;
            self.ready.clear();
        }

        fn elapsed(&self, cycles: u64) -> Duration {
            Duration::new(
                cycles / self.hz,
                (cycles % self.hz * 1_000_000_000 / self.hz) as u32,
            )
        }

        pub fn push(&mut self, now: Instant, frame: FieldTime, picture: T) {
            if self.preceding.is_some_and(
                |FieldTime {
                     number,
                     cycle,
                     period,
                 }| {
                    frame.number < number
                        || frame.cycle < cycle
                        || self.elapsed(frame.cycle.saturating_sub(cycle.saturating_add(period)))
                            > REANCHOR
                },
            ) {
                self.reset();
            }
            if self
                .preceding
                .is_some_and(|last| last.number == frame.number)
            {
                return;
            }
            self.preceding = Some(frame);
            if self.mode != FramePacing::Guest {
                self.ready.clear();
            }
            self.origin.get_or_insert((frame.cycle, now));
            self.ready.push_back(Field {
                cycle: frame.cycle,
                picture,
            });
        }

        /// Submit the newest ready due picture and return the next time to service the surface.
        /// The sink returns the actual time of a successful submission.
        pub fn submit<E>(
            &mut self,
            now: Instant,
            mut sink: impl FnMut(&T) -> Result<Option<Instant>, E>,
        ) -> Result<Option<Instant>, E> {
            let Some((base_cycle, base_wall)) = self.origin else {
                return Ok(None);
            };
            let deadline =
                |field: &Field<T>| base_wall + self.elapsed(field.cycle.saturating_sub(base_cycle));
            let due = if self.mode != FramePacing::Guest {
                self.ready.len()
            } else {
                self.ready
                    .iter()
                    .take_while(|field| deadline(field) <= now)
                    .count()
            };
            if due != 0 {
                self.ready.drain(..due - 1);
                let field = self.ready.front().expect("a due field is ready");
                let scheduled = base_wall + self.elapsed(field.cycle.saturating_sub(base_cycle));
                let Some(accepted) = sink(&field.picture)? else {
                    return Ok(Some(now + SURFACE_RETRY));
                };
                if self.mode == FramePacing::Guest
                    && accepted.saturating_duration_since(scheduled) > REANCHOR
                {
                    self.origin = Some((field.cycle, accepted));
                }
                self.ready.pop_front();
            }
            let (base_cycle, base_wall) = self.origin.expect("the origin is set");
            Ok(self
                .ready
                .front()
                .map(|field| base_wall + self.elapsed(field.cycle.saturating_sub(base_cycle))))
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        fn field(number: u64, period: u64) -> FieldTime {
            FieldTime {
                number,
                cycle: number * period,
                period,
            }
        }

        #[test]
        fn guest_deadlines_follow_one_origin_at_pal_and_ntsc_rates() {
            // An integer clock that represents both field periods exactly.
            let hz = 60_000;
            for period in [1200, 1001] {
                let start = Instant::now();
                let mut pacer = Pacer::new(FramePacing::Guest, hz).unwrap();
                let mut shown = Vec::new();
                for i in 0..250 {
                    let due =
                        start + Duration::from_nanos(i * period * 1_000_000_000 / u64::from(hz));
                    let late = due + Duration::from_millis(1 + i % 3);
                    pacer.push(start, field(i, period), i);
                    if i != 0 {
                        assert_eq!(
                            pacer.submit(due - Duration::from_nanos(1), |_| {
                                panic!("a future field must wait")
                            }),
                            Ok::<_, ()>(Some(due))
                        );
                    }
                    assert_eq!(
                        pacer.submit(late, |picture| {
                            shown.push(*picture);
                            Ok::<_, ()>(Some(late))
                        }),
                        Ok(None)
                    );
                }
                assert_eq!(shown, (0..250).collect::<Vec<_>>());
            }
        }

        #[test]
        fn guest_drops_due_burst_and_reanchors_after_surface_stall_and_pause() {
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            let mut pacer = Pacer::new(FramePacing::Guest, 1000).unwrap();
            for i in 0..=3 {
                pacer.push(start, field(i, 20), i);
            }
            let accept = |ms, expected| {
                move |picture: &u64| {
                    assert_eq!(*picture, expected);
                    Ok::<_, ()>(Some(at(ms)))
                }
            };
            assert_eq!(pacer.submit(at(49), accept(49, 2)), Ok(Some(at(60))));
            assert_eq!(
                pacer.submit(at(70), |_| Ok::<_, ()>(None)),
                Ok(Some(at(72)))
            );
            assert_eq!(pacer.submit(at(72), accept(185, 3)), Ok(None));
            pacer.push(at(185), field(4, 20), 4);
            assert_eq!(
                pacer.submit(at(204), |_| panic!("not due")),
                Ok::<_, ()>(Some(at(205)))
            );
            assert_eq!(pacer.submit(at(205), accept(205, 4)), Ok(None));
            pacer.reset();
            pacer.push(at(700), field(5, 20), 5);
            assert_eq!(pacer.submit(at(700), accept(700, 5)), Ok(None));
            // A backward timestamp/field number starts a new timeline as well.
            pacer.push(at(750), field(0, 20), 0);
            assert_eq!(pacer.submit(at(750), accept(750, 0)), Ok(None));
        }

        #[test]
        fn window_timing_preserves_guest_streams_and_the_exact_report() {
            use crate::hw::{DSP, SI, VI};
            use crate::ppc::{Access, State, Store};
            use crate::{
                AudioBlock, Config, Controller, HardwareConfig, Host, Machine, NullBus, Profile,
                Stop,
            };
            use std::{cell::RefCell, collections::VecDeque, rc::Rc};

            #[derive(Default, serde::Serialize)]
            struct Trace {
                fields: Vec<Frame>,
                audio: Vec<AudioBlock>,
                polls: Vec<(usize, u64, u64)>,
            }

            struct Display {
                trace: Rc<RefCell<Trace>>,
                pacer: Option<Pacer<u64>>,
                origin: Instant,
            }

            impl Host for Display {
                fn present(&mut self, frame: Frame) {
                    if let Some(pacer) = &mut self.pacer {
                        let count = frame.number;
                        let now = self.origin
                            + Duration::from_millis(match count {
                                0 => 0,
                                1..=3 => 10,
                                4 => 140,
                                _ => 150 + 20 * count,
                            });
                        if count == 5 {
                            pacer.reset();
                        }
                        pacer.push(now, FieldTime::from(&frame), count);
                        pacer
                            .submit(now, |picture| {
                                assert!(*picture <= count);
                                Ok::<_, ()>((count >= 4).then_some(now))
                            })
                            .unwrap();
                    }
                    self.trace.borrow_mut().fields.push(frame);
                }

                fn controller(&mut self, port: usize, field: u64, time: u64) -> Option<Controller> {
                    self.trace.borrow_mut().polls.push((port, field, time));
                    Some(Controller::default())
                }

                fn audio(&mut self, block: AudioBlock) {
                    self.trace.borrow_mut().audio.push(block);
                }
            }

            for (hlw, active, equalization, blank, pal, half_lines) in [
                (429u32, 240, 6, [0x0003_0018, 0x0002_0019], 0, 525),
                (432u32, 287, 5, [0x0001_0023, 0x0000_0024], 0x100, 625),
            ] {
                let run = |mode, detect_aspect| {
                    let mut config = Config::new(Profile::GameCube);
                    config.cycles_per_instruction = 100_000;
                    let trace = Rc::new(RefCell::new(Trace::default()));
                    let mut m = Machine::new(config, NullBus);
                    m.attach_gamecube(
                        HardwareConfig::default(),
                        Vec::new(),
                        None,
                        Display {
                            trace: trace.clone(),
                            pacer: Pacer::new(mode, config.core_hz),
                            origin: Instant::now(),
                        },
                    );
                    m.enable_report(false);
                    if detect_aspect {
                        m.detect_display_aspect();
                    }
                    m.cpu.pc = 0x4000;
                    m.write_physical(0x4000, &0x4800_0000u32.to_be_bytes())
                        .unwrap();

                    let mut store = |address, width, value: u32| {
                        m.store(Store {
                            access: Access { address, width },
                            value: value.into(),
                        })
                        .unwrap();
                    };
                    for (address, width, value) in [
                        (SI, 4, 0x0040_0300),
                        (SI + 0x30, 4, 2 << 16 | 3 << 8 | 0xc0),
                        (SI + 0x34, 4, 0x0800_0000),
                        (DSP + 0x32, 2, 0x6000),
                        (DSP + 0x36, 2, 0x8001),
                        (VI + 4, 4, hlw),
                        (VI + 0xc, 4, blank[0]),
                        (VI + 0x10, 4, blank[1]),
                        (VI + 0x1c, 4, 0x8000),
                        (VI + 0x24, 4, 0xc000),
                        (VI + 0x48, 2, 0x0101),
                        (VI, 4, (((active << 4) | equalization) << 16) | pal | 3),
                    ] {
                        store(address, width, value);
                    }
                    for (address, value) in [(0x8000, 64), (0xc000, 125)] {
                        m.write_physical(address, &[value, 128].repeat(16 * active as usize))
                            .unwrap();
                    }
                    assert_eq!(m.run(u64::from(8 * half_lines * hlw * 36)), Stop::Budget);
                    let trace = trace.borrow();
                    assert_eq!(trace.fields.len(), 8);
                    assert_ne!(trace.fields[0].rgb, trace.fields[1].rgb);
                    assert!(!trace.audio.is_empty());
                    assert!(!trace.polls.is_empty());
                    let recent = VecDeque::new();
                    let report = m.run_report(&recent, trace.fields.len() as u64, None);
                    serde_json::to_vec(&(&*trace, report)).unwrap()
                };
                let baseline = run(FramePacing::Default, false);
                assert_eq!(baseline, run(FramePacing::Default, true));
                assert_eq!(baseline, run(FramePacing::Guest, false));
                assert_eq!(baseline, run(FramePacing::Immediate, false));
            }
        }

        #[test]
        fn immediate_submits_latest_ready_field_once_even_after_surface_refusals() {
            let start = Instant::now();
            let mut pacer = Pacer::new(FramePacing::Immediate, 1000).unwrap();
            pacer.push(start, field(0, 20), 0);
            assert_eq!(
                pacer.submit(start, |_| Ok::<_, ()>(None)),
                Ok(Some(start + SURFACE_RETRY))
            );
            pacer.push(start, field(1, 20), 1);
            pacer.push(start, field(2, 20), 2);
            assert_eq!(
                pacer.submit(start, |picture| {
                    assert_eq!(*picture, 2);
                    Ok::<_, ()>(Some(start))
                }),
                Ok(None)
            );
            pacer.push(start, field(2, 20), 2);
            assert_eq!(
                pacer.submit(start, |_| panic!("duplicate submission")),
                Ok::<_, ()>(None)
            );
        }
    }
}

#[cfg(feature = "window-shell")]
pub(super) use window::{FieldTime, Pacer};
