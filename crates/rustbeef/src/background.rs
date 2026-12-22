//! What goes on behind the window: the playback, and reading files. It must not depend on the
//! window being drawn, because a minimized one is not.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use egui::{ViewportCommand, ViewportId};
use rustbeef_core::{Controller, scan};

const UPDATE_EVERY: Duration = Duration::from_millis(100);

pub enum Job {
    Add {
        paths: Vec<PathBuf>,
        play: bool,
    },
    /// Replaces the playlist by an M3U.
    Load(PathBuf),
    Save(PathBuf),
}

pub struct Background {
    controller: Mutex<Controller>,
    problems: Mutex<Vec<String>>,
    /// Jobs that are not done yet.
    waiting: AtomicUsize,
    jobs: Mutex<Sender<Job>>,
    ctx: egui::Context,
}

impl Background {
    pub fn start(controller: Controller, ctx: egui::Context) -> Arc<Self> {
        let (jobs, todo) = channel();
        let this = Arc::new(Self {
            controller: Mutex::new(controller),
            problems: Mutex::default(),
            waiting: AtomicUsize::new(0),
            jobs: Mutex::new(jobs),
            ctx,
        });
        // The threads do not keep it alive, so everything ends with the window.
        let weak = Arc::downgrade(&this);
        std::thread::spawn(move || follow(&weak));
        let weak = Arc::downgrade(&this);
        std::thread::spawn(move || work(&weak, &todo));
        this
    }

    pub fn controller(&self) -> MutexGuard<'_, Controller> {
        lock(&self.controller)
    }

    /// Problems are kept until someone has read them.
    pub fn problems(&self) -> MutexGuard<'_, Vec<String>> {
        lock(&self.problems)
    }

    pub fn is_busy(&self) -> bool {
        self.waiting.load(Relaxed) > 0
    }

    pub fn send(&self, job: Job) {
        self.waiting.fetch_add(1, Relaxed);
        if lock(&self.jobs).send(job).is_err() {
            self.waiting.fetch_sub(1, Relaxed);
        }
    }

    /// Files from the file manager or the command line.
    pub fn open(&self, paths: Vec<PathBuf>) {
        let play = !self.controller().enqueue();
        self.send(Job::Add { paths, play });
    }

    pub fn show_window(&self) {
        self.window(ViewportCommand::Minimized(false));
        self.window(ViewportCommand::Focus);
    }

    /// Also works while the window is minimized.
    pub fn window(&self, command: ViewportCommand) {
        self.ctx.send_viewport_cmd_to(ViewportId::ROOT, command);
    }

    pub fn redraw(&self) {
        self.ctx.request_repaint();
    }

    fn report(&self, problems: impl IntoIterator<Item = String>) {
        self.problems().extend(problems);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Tells the player what comes next, saves from time to time, and redraws on changes.
fn follow(background: &Weak<Background>) {
    let mut before = None;
    while let Some(this) = background.upgrade() {
        let mut controller = this.controller();
        controller.update();
        let messages = controller.take_messages();
        let status = controller.status();
        drop(controller);
        let now = Some((status.state, status.track, messages.len()));
        this.report(messages);
        if before != now {
            before = now;
            this.ctx.request_repaint();
        }
        drop(this);
        std::thread::sleep(UPDATE_EVERY);
    }
}

/// One job after the other, in the order they came.
fn work(background: &Weak<Background>, todo: &Receiver<Job>) {
    while let Ok(job) = todo.recv() {
        let paths = match &job {
            Job::Add { paths, .. } => paths.clone(),
            Job::Load(path) => vec![path.clone()],
            Job::Save(_) => Vec::new(),
        };
        // This can take long. The window may be closed meanwhile.
        let found = scan(&paths);
        let Some(this) = background.upgrade() else {
            return;
        };
        this.report(
            found
                .problems
                .iter()
                .map(|(path, e)| format!("{}: {e}", path.display())),
        );
        match job {
            Job::Add { play, .. } => {
                let mut controller = this.controller();
                let first = controller.add_new(found.items);
                if play && let Some(first) = first {
                    controller.play(first);
                }
            }
            Job::Load(_) if found.items.is_empty() => {
                if found.problems.is_empty() {
                    this.report([format!("{}: the playlist is empty", paths[0].display())]);
                }
            }
            Job::Load(_) => {
                let mut controller = this.controller();
                controller.clear();
                controller.add(found.items, None);
            }
            Job::Save(path) => {
                let result = this.controller().save_m3u(&path);
                this.report(result.err().map(|e| format!("{}: {e}", path.display())));
            }
        }
        this.waiting.fetch_sub(1, Relaxed);
        this.ctx.request_repaint();
    }
}
