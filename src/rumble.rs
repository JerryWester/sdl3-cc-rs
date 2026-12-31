//! Sends rumble on a thread of its own, because a write to a controller can
//! take a while. From SDL's `SDL_hidapi_rumble.c`.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::hid::HidDevice;

/// Lots of rumble must not keep reports from being read.
const PAUSE: Duration = Duration::from_millis(10);

struct Request {
    device: Arc<dyn HidDevice>,
    data: Vec<u8>,
    /// The shortest time since the last report to the same device.
    interval: Duration,
}

#[derive(Default)]
struct State {
    requests: VecDeque<Request>,
    /// When the devices that need a pause can have another report.
    ready_at: Vec<(Weak<dyn HidDevice>, Instant)>,
    thread: Option<JoinHandle<()>>,
    is_stopping: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl State {
    /// How long this has to wait.
    fn pause(&self, request: &Request, now: Instant) -> Duration {
        let mut ready_at = self.ready_at.iter();
        let ready_at = ready_at
            .find(|(device, _)| std::ptr::addr_eq(device.as_ptr(), Arc::as_ptr(&request.device)));
        ready_at.map_or(Duration::ZERO, |(_, time)| {
            time.saturating_duration_since(now)
        })
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) {
        let mut state = self.lock();
        loop {
            let now = Instant::now();
            state.ready_at.retain(|(_, time)| *time > now);
            let requests = state.requests.iter();
            let pauses: Vec<_> = requests.map(|one| state.pause(one, now)).collect();
            let next = pauses.iter().position(Duration::is_zero);
            if let Some(request) = next.and_then(|index| state.requests.remove(index)) {
                if !request.interval.is_zero() {
                    let device = Arc::downgrade(&request.device);
                    state.ready_at.push((device, now + request.interval));
                }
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
            } else if let Some(pause) = pauses.into_iter().min() {
                let result = self.changed.wait_timeout(state, pause);
                state = result.unwrap_or_else(PoisonError::into_inner).0;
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
    pub fn send(
        &self,
        device: &Arc<dyn HidDevice>,
        data: Vec<u8>,
        header: usize,
        interval: Duration,
    ) {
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
            interval,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;

    #[test]
    fn some_devices_need_a_pause() {
        let slow = Arc::new(FakeDevice::default());
        let fast = Arc::new(FakeDevice::default());
        let devices: [Arc<dyn HidDevice>; 2] = [slow.clone(), fast.clone()];
        let rumbler = Rumbler::default();
        let interval = Duration::from_millis(200);
        let start = Instant::now();
        rumbler.send(&devices[0], vec![1], 1, interval);
        rumbler.send(&devices[0], vec![2], 1, interval);
        rumbler.send(&devices[1], vec![3], 1, Duration::ZERO);
        while fast.written.lock().unwrap().is_empty() {
            thread::yield_now();
        }
        // The other device doesn't wait for this one.
        if start.elapsed() < interval {
            assert_eq!(*slow.written.lock().unwrap(), [[1]]);
        }
        rumbler.stop();
        assert!(start.elapsed() >= interval);
        assert_eq!(*slow.written.lock().unwrap(), [[1], [2]]);
    }
}
