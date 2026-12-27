//! Pipelines compiled on threads of their own.
//!
//! The first draw with a new state needs its shader: tens of milliseconds each on Metal when
//! the system's shader cache does not have it, and scenes bring several at once. Three kinds
//! of work go to these threads, the first kind first:
//!
//! 1. The variants of the general pipeline (`general.rs`), which draw any state meanwhile.
//! 2. What a draw asked for and is drawn with the general pipeline until it is ready.
//! 3. The states an earlier run used, and then the rarer variants of the general pipeline. A shell keeps that list
//!    ([`crate::Renderer::take_pipeline_descriptions`]) and hands it back at the next start
//!    ([`crate::Renderer::compile_ahead`]).
//!
//! A renderer that has to wait never waits for more than the one pipeline it needs: one still
//! queued it takes out and compiles itself, and only for one being compiled at that moment
//! does it wait.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        mpsc::{Receiver, Sender, channel},
    },
    thread,
};

use alchemii_gfx::{Backend, Shader};

use crate::{
    ShaderKey,
    pipeline::{Fixed, Pipeline},
};

/// A pipeline, and whether it is for passes with the depth buffer.
pub(crate) type Job = (Pipeline, bool);

/// What every pipeline of a renderer shares.
#[derive(Clone, Copy)]
pub(crate) struct Target {
    pub samples: u32,
    pub replacements: bool,
}

pub(crate) struct Exact {
    pub job: Job,
    pub key: ShaderKey,
    pub shader: Shader,
    pub pipeline: alchemii_gfx::Pipeline,
}

pub(crate) enum Made {
    General(Fixed, alchemii_gfx::Pipeline),
    Exact(Exact),
}

#[derive(Default)]
struct Queue {
    general: VecDeque<Fixed>,
    wanted: VecDeque<Job>,
    listed: VecDeque<Job>,
    general_later: VecDeque<Fixed>,
    /// The exact pipelines being compiled now.
    current: Vec<Job>,
    /// Everything ever queued for a draw, so each is asked for once.
    asked: HashSet<Job>,
    asked_general: HashSet<Fixed>,
    closing: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    work: Condvar,
    target: Target,
    shaders: Mutex<HashMap<ShaderKey, Arc<OnceLock<Shader>>>>,
    general: OnceLock<Shader>,
}

pub(crate) struct Ahead {
    shared: Arc<Shared>,
    made: Receiver<Made>,
    threads: Vec<thread::JoinHandle<()>>,
    again: Box<dyn Fn() -> Self>,
}

/// What the renderer does about a pipeline it needs and does not have.
pub(crate) enum Missing {
    /// Nobody is compiling it.
    Compile,
    /// Its turn has come: the next results include it.
    Coming,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Threads that leave a small machine's other cores to the game.
fn threads() -> usize {
    thread::available_parallelism().map_or(1, |cores| (cores.get() / 4).clamp(1, 3))
}

impl Ahead {
    pub fn start<B: Backend + Send>(gfx: &B, target: Target) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            work: Condvar::new(),
            target,
            shaders: Mutex::default(),
            general: OnceLock::new(),
        });
        let (send, made) = channel();
        let threads = (0..threads())
            .filter_map(|_| {
                let (gfx, shared, send) = (gfx.clone(), Arc::clone(&shared), send.clone());
                thread::Builder::new()
                    .name("alchemii shaders".into())
                    .spawn(move || run(&gfx, &shared, &send))
                    .ok()
            })
            .collect();
        let gfx = gfx.clone();
        Self {
            shared,
            made,
            threads,
            again: Box::new(move || Self::start(&gfx, target)),
        }
    }

    /// A new compiler for the same renderer, with nothing queued.
    pub fn restart(&self) -> Self {
        (self.again)()
    }

    /// Queues states an earlier run used, behind everything else.
    pub fn list(&self, jobs: impl IntoIterator<Item = Job>) {
        lock(&self.shared.queue).listed.extend(jobs);
        self.shared.work.notify_all();
    }

    /// Queues a pipeline a draw could use now. Returns whether this is the first time.
    pub fn want(&self, job: &Job) -> bool {
        let mut queue = lock(&self.shared.queue);
        if !queue.asked.insert(job.clone()) {
            return false;
        }
        if !queue.current.contains(job) {
            queue.listed.retain(|listed| listed != job);
            queue.wanted.push_back(job.clone());
            self.shared.work.notify_one();
        }
        true
    }

    /// Queues a variant of the general pipeline, once, ahead of everything else.
    pub fn want_general(&self, fixed: Fixed) {
        let mut queue = lock(&self.shared.queue);
        let waiting = queue.general_later.len();
        queue.general_later.retain(|later| *later != fixed);
        if queue.asked_general.insert(fixed) || queue.general_later.len() != waiting {
            queue.general.push_back(fixed);
            self.shared.work.notify_one();
        }
    }

    /// Queues a variant of the general pipeline, once, behind everything else.
    pub fn want_general_later(&self, fixed: Fixed) {
        let mut queue = lock(&self.shared.queue);
        if queue.asked_general.insert(fixed) {
            queue.general_later.push_back(fixed);
            self.shared.work.notify_one();
        }
    }

    /// The pipelines finished since the last call.
    pub fn finished(&self) -> impl Iterator<Item = Made> + '_ {
        self.made.try_iter()
    }

    /// The next finished pipeline, waiting for it. `None` once the threads have ended.
    pub fn next(&self) -> Option<Made> {
        self.made.recv().ok()
    }

    /// Takes over a pipeline the renderer needs now.
    pub fn need(&self, job: &Job) -> Missing {
        let mut queue = lock(&self.shared.queue);
        if queue.current.contains(job) {
            return Missing::Coming;
        }
        queue.wanted.retain(|wanted| wanted != job);
        queue.listed.retain(|listed| listed != job);
        Missing::Compile
    }

    /// The general shader, for the renderer to let go of once the threads have ended.
    pub fn general_shader(&self) -> Option<Shader> {
        self.shared.general.get().copied()
    }

    /// Ends the threads. What they finished can still be taken.
    pub fn stop(&mut self) {
        lock(&self.shared.queue).closing = true;
        self.shared.work.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Next {
    General(Fixed),
    Exact(Job),
}

/// The next piece of work, waiting for it. `None` when the renderer is going away.
fn next(shared: &Shared) -> Option<Next> {
    let mut queue = lock(&shared.queue);
    loop {
        if queue.closing {
            return None;
        }
        if let Some(fixed) = queue.general.pop_front() {
            return Some(Next::General(fixed));
        }
        if let Some(job) = queue
            .wanted
            .pop_front()
            .or_else(|| queue.listed.pop_front())
        {
            queue.current.push(job.clone());
            return Some(Next::Exact(job));
        }
        if let Some(fixed) = queue.general_later.pop_front() {
            return Some(Next::General(fixed));
        }
        queue = shared
            .work
            .wait(queue)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

fn run<B: Backend>(gfx: &B, shared: &Shared, send: &Sender<Made>) {
    let Target {
        samples,
        replacements,
    } = shared.target;
    while let Some(work) = next(shared) {
        let job = match work {
            Next::General(fixed) => {
                let shader = *shared
                    .general
                    .get_or_init(|| crate::source::general(gfx, samples > 1));
                let pipeline = gfx.create_pipeline(&fixed.desc(shader, samples, None, false));
                if send.send(Made::General(fixed, pipeline)).is_err() {
                    return;
                }
                continue;
            }
            Next::Exact(job) => job,
        };
        let (pipeline, depth_buffer) = &job;
        let (key, output, anisotropy) = pipeline.shader();
        let key = (key.clone(), output, anisotropy);
        let module = Arc::clone(lock(&shared.shaders).entry(key.clone()).or_default());
        let shader = *module.get_or_init(|| pipeline.module(gfx, samples > 1, replacements));
        let compiled = pipeline.compile(gfx, shader, samples, *depth_buffer, replacements);
        // Sent before the job is over, so a renderer that finds nobody compiling it finds it
        // among the results.
        let sent = send.send(Made::Exact(Exact {
            job: job.clone(),
            key,
            shader,
            pipeline: compiled,
        }));
        lock(&shared.queue)
            .current
            .retain(|current| *current != job);
        if sent.is_err() {
            return;
        }
    }
}
