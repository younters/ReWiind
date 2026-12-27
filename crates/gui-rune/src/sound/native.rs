//! The desktop's sound worker. It owns the output device and renders the effects, so neither
//! opening a device nor rendering ever holds up the window.

use super::{Message, Place, Sink};
use alchemii_runtime::desktop::ui_audio;
use alchemii_ui_sound::{Command, Desk, Levels, Mixer, Request};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// Silence this long gives the device up.
const IDLE: Duration = Duration::from_secs(4);
/// After a device failed to open, or went away.
const RETRY: Duration = Duration::from_secs(5);
/// The menu gets this long to draw before the effects are rendered.
const SETTLE: Duration = Duration::from_millis(400);

/// Starts the worker: at once for the menu, whose music follows; over a game only once
/// something sounds, so playing costs nothing.
pub(super) fn sink(place: Place, levels: Levels) -> Sink {
    let (send, receive) = channel();
    let mut waiting = Some(receive);
    if place == Place::Menu {
        spawn(place, levels, &mut waiting);
    }
    let waiting = std::cell::RefCell::new(waiting);
    Box::new(move |message| {
        if matches!(
            message,
            Message::Ask(Request::Play(_) | Request::Sample(..))
        ) {
            spawn(place, levels, &mut waiting.borrow_mut());
        }
        // Without a worker there is nobody to tell, and nothing to do about it.
        let _ = send.send(message);
    })
}

fn spawn(place: Place, levels: Levels, receive: &mut Option<Receiver<Message>>) {
    let Some(receive) = receive.take() else {
        return;
    };
    if let Err(error) = std::thread::Builder::new()
        .name("menu-sound".into())
        .spawn(move || {
            // Built here: an output device stays on the thread that opens it.
            let worker = Worker {
                place,
                desk: Desk::new(levels),
                output: None,
                retry: None,
                warned: false,
                last: Instant::now(),
                prepared: false,
            };
            worker.run(&receive);
        })
    {
        eprintln!("menu sounds: {error}");
    }
}

struct Output {
    commands: Sender<Command>,
    /// The menu's own device; a game's output is the game's.
    device: Option<ui_audio::Output>,
}

struct Worker {
    place: Place,
    desk: Desk,
    output: Option<Output>,
    retry: Option<Instant>,
    warned: bool,
    /// When something last sounded.
    last: Instant,
    /// Every chosen effect is rendered.
    prepared: bool,
}

impl Worker {
    fn run(mut self, receive: &Receiver<Message>) {
        let settled = Instant::now() + SETTLE;
        loop {
            let wait = if !self.prepared {
                Some(settled.saturating_duration_since(Instant::now()))
            } else if self.output.is_some() {
                Some(Duration::from_millis(500))
            } else if self.desk.active() {
                Some(RETRY)
            } else {
                None
            };
            let message = match wait {
                Some(wait) => receive.recv_timeout(wait),
                None => receive.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match message {
                Ok(Message::Ask(request)) => self.ask(request),
                Ok(Message::Rest) => self.rest(),
                Err(RecvTimeoutError::Timeout) if !self.prepared => {
                    // One at a time, so a press in between is answered at once.
                    self.prepared = !self.desk.prepare();
                }
                Err(RecvTimeoutError::Timeout) => self.tend(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.close();
    }

    fn ask(&mut self, request: Request) {
        let sounds = match request {
            Request::Play(_) => self.desk.levels().effects > 0,
            Request::Sample(..) => true,
            Request::Settings(_) => {
                self.prepared = false;
                false
            }
            Request::Scene(..) | Request::Title(_) => false,
        };
        if sounds {
            self.last = Instant::now();
            self.open();
        }
        self.tell(request);
        // Music can wait for its device; it fades in once that is open.
        if self.desk.active() {
            self.open();
        }
    }

    fn tell(&mut self, request: Request) {
        let commands = self.output.as_ref().map(|output| &output.commands);
        self.desk.handle(request, &mut |command| {
            if let Some(commands) = commands {
                let _ = commands.send(command);
            }
        });
    }

    fn open(&mut self) {
        if self.output.is_some() || self.retry.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let (commands, receive) = channel();
        let mut mixer = Mixer::default();
        let source: ui_audio::Source = Box::new(move |out| {
            while let Ok(command) = receive.try_recv() {
                mixer.apply(command);
            }
            mixer.mix(out);
        });
        let device = match self.place {
            Place::Menu => match ui_audio::open(source) {
                Ok(device) => Some(device),
                Err(error) => {
                    if !self.warned {
                        self.warned = true;
                        eprintln!("menu sounds: {error}. Continuing silently.");
                    }
                    self.retry = Some(Instant::now() + RETRY);
                    return;
                }
            },
            Place::Game => {
                ui_audio::overlay(Some(source));
                None
            }
        };
        self.desk.restart(&mut |command| {
            let _ = commands.send(command);
        });
        self.output = Some(Output { commands, device });
    }

    /// Between messages: gives up a device that is done or gone, and tries again for music.
    fn tend(&mut self) {
        let failed = self
            .output
            .as_ref()
            .and_then(|output| output.device.as_ref())
            .is_some_and(ui_audio::Output::failed);
        if failed {
            self.close();
            self.retry = Some(Instant::now() + Duration::from_secs(1));
        } else if self.desk.active() {
            self.open();
        } else if self.last.elapsed() > IDLE {
            self.close();
        }
    }

    fn rest(&mut self) {
        self.tell(Request::Scene(None, 0.03));
        if let Some(output) = &self.output {
            let _ = output.commands.send(Command::Hush);
            std::thread::sleep(Duration::from_millis(60));
        }
        self.close();
    }

    fn close(&mut self) {
        if self.output.take().is_some() && self.place == Place::Game {
            ui_audio::overlay(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_ui_sound::Cue;

    /// Over a game: nothing runs until the HOME screen sounds; then the worker mixes into the
    /// game's output and lets go afterwards. Only the overlay is used, so no device opens.
    #[test]
    fn a_game_gets_sound_only_when_asked() {
        let sink = sink(Place::Game, Levels::default());
        sink(Message::Ask(Request::Scene(None, 0.1)));
        assert!(!ui_audio::overlaid());
        sink(Message::Ask(Request::Play(Cue::HomeOpen)));
        let until = Instant::now() + Duration::from_secs(20);
        while !ui_audio::overlaid() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(ui_audio::overlaid());
        sink(Message::Rest);
        while ui_audio::overlaid() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!ui_audio::overlaid());
    }
}
