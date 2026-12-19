//! A long-lived thread for Shell windows that outlive the call that opened
//! them.
//!
//! The property sheet keeps using the COM apartment of the thread that asked
//! for it, so that thread must stay alive and keep handling messages for as
//! long as the sheet is open. Worker threads come and go, so every request
//! of this kind runs on one dedicated thread that lasts until the program
//! exits and sleeps when idle.

use std::{
    io,
    sync::{
        Mutex,
        mpsc::{self, Sender},
    },
};

use ::windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
        TranslateMessage, WM_APP,
    },
};

use super::com::ComApartment;

type Job = Box<dyn FnOnce() + Send>;

struct ShellThread {
    jobs: Sender<Job>,
    thread_id: u32,
}

static SHELL_THREAD: Mutex<Option<ShellThread>> = Mutex::new(None);

/// Run `job` on the shell thread, starting it on first use, and wait for the
/// result. The job must return quickly; windows it opens stay alive.
pub(super) fn run_on_shell_thread<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    let (result_sender, result_receiver) = mpsc::channel();
    {
        let mut shell_thread = SHELL_THREAD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if shell_thread.is_none() {
            *shell_thread = Some(start()?);
        }
        let running = shell_thread.as_ref().expect("started above");
        running
            .jobs
            .send(Box::new(move || {
                let _ = result_sender.send(job());
            }))
            .map_err(|_| io::Error::other("The Shell thread has stopped"))?;
        // Wakes the message loop, which is waiting for input.
        unsafe { PostThreadMessageW(running.thread_id, WM_APP, WPARAM(0), LPARAM(0)) }
            .map_err(io::Error::other)?;
    }
    result_receiver
        .recv()
        .map_err(|_| io::Error::other("The Shell thread stopped before it answered"))
}

fn start() -> io::Result<ShellThread> {
    let (jobs, queue) = mpsc::channel::<Job>();
    let (ready_sender, ready_receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("folio-shell".into())
        .spawn(move || {
            let _apartment = ComApartment::enter();
            let mut message = MSG::default();
            // Peeking creates this thread's message queue, which must exist
            // before anyone posts a message to it.
            let _ = unsafe { PeekMessageW(&mut message, None, WM_APP, WM_APP, PM_NOREMOVE) };
            let _ = ready_sender.send(unsafe { GetCurrentThreadId() });
            while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
                if message.message == WM_APP {
                    while let Ok(job) = queue.try_recv() {
                        job();
                    }
                } else {
                    unsafe {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        })?;
    let thread_id = ready_receiver
        .recv()
        .map_err(|_| io::Error::other("The Shell thread could not start"))?;
    Ok(ShellThread { jobs, thread_id })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_run_on_one_thread_that_outlives_the_callers() {
        let first = std::thread::spawn(|| run_on_shell_thread(|| std::thread::current().id()))
            .join()
            .unwrap()
            .unwrap();
        let second = std::thread::spawn(|| run_on_shell_thread(|| std::thread::current().id()))
            .join()
            .unwrap()
            .unwrap();
        assert_eq!(first, second);
        assert_ne!(first, std::thread::current().id());
    }
}
