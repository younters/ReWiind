//! A single-threaded executor for the worker's waits. A woken task is queued and polled
//! after the settlement that woke it ([`alchemii_webgpu::set_after_settled`]), or at once
//! when spawned.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Wake, Waker},
};

type Task = Pin<Box<dyn Future<Output = ()>>>;

thread_local! {
    static TASKS: RefCell<Vec<Option<Task>>> = const { RefCell::new(Vec::new()) };
    static READY: RefCell<VecDeque<usize>> = const { RefCell::new(VecDeque::new()) };
    static RUNNING: Cell<bool> = const { Cell::new(false) };
}

struct TaskWaker(usize);

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        READY.with_borrow_mut(|ready| ready.push_back(self.0));
    }
}

/// Starts `task`, polling it until its first wait.
pub fn spawn(task: impl Future<Output = ()> + 'static) {
    let index = TASKS.with_borrow_mut(|tasks| {
        let index = tasks.iter().position(Option::is_none).unwrap_or_else(|| {
            tasks.push(None);
            tasks.len() - 1
        });
        tasks[index] = Some(Box::pin(task));
        index
    });
    READY.with_borrow_mut(|ready| ready.push_back(index));
    run_ready();
}

/// Polls every woken task. A task woken while this runs is polled before it returns.
pub fn run_ready() {
    if RUNNING.replace(true) {
        return;
    }
    while let Some(index) = READY.with_borrow_mut(VecDeque::pop_front) {
        // A stale wake of a finished task finds its slot empty or reused; polling a
        // reused slot's task early is harmless.
        let Some(mut task) = TASKS.with_borrow_mut(|tasks| tasks.get_mut(index)?.take()) else {
            continue;
        };
        let waker = Waker::from(Arc::new(TaskWaker(index)));
        if task
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending()
        {
            TASKS.with_borrow_mut(|tasks| tasks[index] = Some(task));
        }
    }
    RUNNING.set(false);
}
