//! Real Remotes on a thread of their own (spec 03f section 6): a Remote's own accessory answers
//! the guest at the pace of the Bluetooth connection, which the window loop's uneven passes
//! would slow down. The window loop and the guest only exchange finished values with it.

use super::remotes::RealRemotes;
use alchemii_wii::remote::{Accessory, ExtensionKind, Input};
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Time between passes while the guest uses a Remote's own accessory, while a Remote is
/// connected, and while none is.
const PASS: [Duration; 3] = [
    Duration::from_millis(1),
    Duration::from_millis(2),
    Duration::from_millis(20),
];

enum Command {
    Output(usize, u8, bool),
    Trace(bool),
    OwnAccessories([bool; 4]),
}

/// What the Remotes looked like after the thread's last pass.
#[derive(Clone, Default)]
struct Seen {
    inputs: [Option<Input>; 4],
    topology: [Option<(ExtensionKind, bool)>; 4],
    data_reports: [u64; 4],
    accessories: [Option<Accessory>; 4],
}

#[derive(Default)]
struct Shared {
    seen: Seen,
    logs: Vec<String>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Threaded {
    commands: Option<mpsc::Sender<Command>>,
    shared: Arc<Mutex<Shared>>,
    seen: Seen,
    own_accessories: [bool; 4],
    thread: Option<JoinHandle<()>>,
}

impl Threaded {
    /// Runs what `open` returns on a new thread; its error is this call's.
    pub fn start<R: RealRemotes>(
        open: impl FnOnce() -> Result<R, String> + Send + 'static,
    ) -> Result<Self, String> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (commands, receiver) = mpsc::channel();
        let (opened, result) = mpsc::channel();
        let output = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("real-remotes".into())
            .spawn(move || {
                let real = open();
                let _ = opened.send(real.as_ref().map(|_| ()).map_err(Clone::clone));
                if let Ok(real) = real {
                    run(real, &receiver, &output);
                }
            })
            .map_err(|error| format!("could not start the Wii Remote thread: {error}"))?;
        result
            .recv()
            .map_err(|_| "the Wii Remote thread stopped".to_owned())??;
        Ok(Self {
            commands: Some(commands),
            shared,
            seen: Seen::default(),
            own_accessories: [false; 4],
            thread: Some(thread),
        })
    }

    fn send(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }
}

fn run(mut real: impl RealRemotes, commands: &mpsc::Receiver<Command>, shared: &Mutex<Shared>) {
    let started = Instant::now();
    loop {
        // Everything the session asked for is done before the thread ends.
        let ended = loop {
            match commands.try_recv() {
                Ok(Command::Output(slot, leds, rumble)) => {
                    real.set_guest_output(slot, leds, rumble)
                }
                Ok(Command::Trace(on)) => real.set_trace(on),
                Ok(Command::OwnAccessories(own)) => real.set_own_accessories(own),
                Err(error) => break error == mpsc::TryRecvError::Disconnected,
            }
        };
        if ended {
            return;
        }
        real.poll(started.elapsed().as_millis() as u64);
        let seen = Seen {
            inputs: real.inputs(),
            topology: real.topology(),
            data_reports: real.data_reports(),
            accessories: real.accessories(),
        };
        let pass = if seen.accessories.iter().any(Option::is_some) {
            PASS[0]
        } else if seen.inputs.iter().any(Option::is_some) {
            PASS[1]
        } else {
            PASS[2]
        };
        let logs = real.drain_logs();
        {
            let mut shared = lock(shared);
            shared.seen = seen;
            shared.logs.extend(logs);
        }
        std::thread::sleep(pass);
    }
}

impl Drop for Threaded {
    fn drop(&mut self) {
        self.commands = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl RealRemotes for Threaded {
    fn poll(&mut self, _now_ms: u64) {
        self.seen = lock(&self.shared).seen.clone();
    }
    fn drain_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut lock(&self.shared).logs)
    }
    fn inputs(&self) -> [Option<Input>; 4] {
        self.seen.inputs
    }
    fn topology(&self) -> [Option<(ExtensionKind, bool)>; 4] {
        self.seen.topology
    }
    fn data_reports(&self) -> [u64; 4] {
        self.seen.data_reports
    }
    fn set_trace(&mut self, trace: bool) {
        self.send(Command::Trace(trace));
    }
    fn set_guest_output(&mut self, slot: usize, leds: u8, rumble: bool) {
        self.send(Command::Output(slot, leds, rumble));
    }
    fn set_own_accessories(&mut self, own: [bool; 4]) {
        if self.own_accessories != own {
            self.own_accessories = own;
            self.send(Command::OwnAccessories(own));
        }
    }
    fn accessories(&self) -> [Option<Accessory>; 4] {
        self.seen.accessories.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts passes and repeats what it is told.
    #[derive(Default)]
    struct Echo {
        own: [bool; 4],
        logs: Vec<String>,
    }

    impl RealRemotes for Echo {
        fn poll(&mut self, _: u64) {}
        fn drain_logs(&mut self) -> Vec<String> {
            std::mem::take(&mut self.logs)
        }
        fn inputs(&self) -> [Option<Input>; 4] {
            self.own.map(|own| own.then(Input::default))
        }
        fn topology(&self) -> [Option<(ExtensionKind, bool)>; 4] {
            [None; 4]
        }
        fn data_reports(&self) -> [u64; 4] {
            [0; 4]
        }
        fn set_trace(&mut self, _: bool) {}
        fn set_guest_output(&mut self, slot: usize, leds: u8, rumble: bool) {
            self.logs.push(format!("{slot} {leds} {rumble}"));
        }
        fn set_own_accessories(&mut self, own: [bool; 4]) {
            self.own = own;
        }
        fn accessories(&self) -> [Option<Accessory>; 4] {
            self.own.map(|own| own.then(Accessory::new))
        }
    }

    #[test]
    fn commands_reach_the_thread_and_its_values_come_back() {
        let mut remotes = Threaded::start(|| Ok(Echo::default())).unwrap();
        remotes.set_own_accessories([false, true, false, false]);
        remotes.set_guest_output(1, 2, true);
        let mut logs = Vec::new();
        for _ in 0..1_000 {
            remotes.poll(0);
            logs.extend(remotes.drain_logs());
            if remotes.accessories()[1].is_some() && !logs.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(remotes.accessories()[1].is_some());
        assert_eq!(remotes.driver_slots(), [false, true, false, false]);
        assert_eq!(logs, ["1 2 true"]);
    }

    #[test]
    fn a_failed_start_is_reported() {
        let failed = Threaded::start(|| Err::<Echo, _>("no HID".to_owned()));
        assert_eq!(failed.err().as_deref(), Some("no HID"));
    }
}
