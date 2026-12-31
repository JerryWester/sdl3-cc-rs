//! Sends rumble on a thread of its own, because a write to a controller can
//! take a while. From SDL's `SDL_hidapi_rumble.c`.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::hid::HidDevice;

/// Lots of rumble must not keep reports from being read.
const PAUSE: Duration = Duration::from_millis(10);

struct Request {
    device: Arc<dyn HidDevice>,
    data: Vec<u8>,
}

#[derive(Default)]
struct State {
    requests: VecDeque<Request>,
    thread: Option<JoinHandle<()>>,
    is_stopping: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) {
        let mut state = self.lock();
        loop {
            if let Some(request) = state.requests.pop_front() {
                drop(state);
                if let Err(err) = request.device.write(&request.data) {
                    log::debug!("could not send rumble: {err}");
                }
                drop(request);
                state = self.lock();
                if !state.is_stopping {
                    drop(state);
                    thread::sleep(PAUSE);
                    state = self.lock();
                }
            } else if state.is_stopping {
                return;
            } else {
                let result = self.changed.wait(state);
                state = result.unwrap_or_else(PoisonError::into_inner);
            }
        }
    }
}

/// A queue of reports to write. Clones share it.
#[derive(Clone, Default)]
pub(crate) struct Rumbler(Arc<Shared>);

impl Rumbler {
    /// Writes `data` soon, in place of a waiting report with the same first
    /// `header` bytes.
    pub fn send(&self, device: &Arc<dyn HidDevice>, data: Vec<u8>, header: usize) {
        let mut state = self.0.lock();
        if state.is_stopping {
            return;
        }
        // A newer report of the same kind makes the waiting one pointless.
        let waiting = state.requests.iter_mut().rev();
        let mut waiting = waiting.filter(|request| Arc::ptr_eq(&request.device, device));
        if let Some(request) = waiting.next()
            && request.data.len() == data.len()
            && request.data.get(..header) == data.get(..header)
        {
            request.data = data;
            return;
        }
        state.requests.push_back(Request {
            device: device.clone(),
            data,
        });
        if state.thread.is_none() {
            let shared = self.0.clone();
            let thread = thread::Builder::new().name("gamepad rumble".into());
            match thread.spawn(move || shared.run()) {
                Ok(thread) => state.thread = Some(thread),
                Err(err) => {
                    log::warn!("no rumble, could not start its thread: {err}");
                    state.requests.clear();
                }
            }
        }
        drop(state);
        self.0.changed.notify_one();
    }

    /// Sends what is left and ends the thread.
    pub fn stop(&self) {
        let mut state = self.0.lock();
        state.is_stopping = true;
        let thread = state.thread.take();
        drop(state);
        self.0.changed.notify_one();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}
