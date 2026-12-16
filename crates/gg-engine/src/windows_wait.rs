//! The main thread's wait for the render thread, on Windows.
//!
//! The wait answers what other threads send the main thread's windows meanwhile. Vulkan's
//! swapchain calls (acquire, present) may send the window's thread a message and wait for the
//! answer. A main thread that only waited could then deadlock with a render thread waiting for it.
//! The Vulkan spec's WSI chapter warns that the window's thread must keep answering
//! (<https://docs.vulkan.org/spec/latest/chapters/VK_KHR_surface/wsi.html>).
//!
//! The wait wakes at once for a sent message and for the render thread's frame. The sender sets a
//! Win32 event as it sends, and `MsgWaitForMultipleObjectsEx` waits on both. A timed wait would end
//! only on Windows' timer tick, about 16 ms unless the process asks for less.
//!
//! The answers run winit's window procedure inside the waiting frame. That is safe, because winit
//! holds back the events they make until the frame's handler returns. A script's stop also takes
//! posted messages off the queue: see [`pump`].

use std::sync::Arc;
use std::sync::mpsc::{self, RecvError, SendError, TryRecvError};
use std::{io, mem, ptr};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
#[cfg(feature = "dev")]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PM_REMOVE, PostQuitMessage, TranslateMessage, WM_PAINT, WM_QUIT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_QS_SENDMESSAGE,
    PeekMessageW, QS_SENDMESSAGE,
};

/// Like [`mpsc::sync_channel`], but [`Receiver::recv`] answers the messages other threads send the
/// receiving thread's windows as they come.
///
/// # Errors
///
/// - If Windows can't make the event the sender wakes the receiver by.
pub(crate) fn sync_channel<T>(bound: usize) -> io::Result<(SyncSender<T>, Receiver<T>)> {
    let event = Arc::new(Event::new()?);
    let (sender, receiver) = mpsc::sync_channel(bound);
    let sender = SyncSender {
        sender: Some(sender),
        event: event.clone(),
    };
    Ok((sender, Receiver { receiver, event }))
}

/// Like [`mpsc::SyncSender`], and it wakes its [`Receiver`] as it sends and as it drops.
pub(crate) struct SyncSender<T> {
    /// `None` only as it drops, so the woken receiver finds it gone.
    sender: Option<mpsc::SyncSender<T>>,
    event: Arc<Event>,
}

impl<T> SyncSender<T> {
    /// Like [`mpsc::SyncSender::send`].
    pub(crate) fn send(&self, value: T) -> Result<(), SendError<T>> {
        let sender = (self.sender.as_ref()).expect("the sender is there until it drops");
        sender.send(value)?;
        self.event.set();
        Ok(())
    }
}

impl<T> Drop for SyncSender<T> {
    fn drop(&mut self) {
        drop(self.sender.take());
        self.event.set();
    }
}

/// Like [`mpsc::Receiver`], from [`sync_channel`].
pub(crate) struct Receiver<T> {
    receiver: mpsc::Receiver<T>,
    event: Arc<Event>,
}

impl<T> Receiver<T> {
    /// Like [`mpsc::Receiver::recv`], but answers the messages other threads send the calling
    /// thread's windows as they come.
    ///
    /// Other messages wait for the event loop.
    pub(crate) fn recv(&self) -> Result<T, RecvError> {
        loop {
            match self.receiver.try_recv() {
                Ok(value) => return Ok(value),
                Err(TryRecvError::Disconnected) => return Err(RecvError),
                Err(TryRecvError::Empty) => {}
            }
            // A value sent before the wait leaves the event set, which wakes it once for nothing.
            // SAFETY: one live event's handle. `MWMO_INPUTAVAILABLE` also wakes for messages sent
            // before the wait.
            let woke = unsafe {
                MsgWaitForMultipleObjectsEx(
                    1,
                    &self.event.0,
                    INFINITE,
                    QS_SENDMESSAGE,
                    MWMO_INPUTAVAILABLE,
                )
            };
            match woke {
                WAIT_OBJECT_0 => {}
                sent if sent == WAIT_OBJECT_0 + 1 => answer_sent_messages(),
                _ => panic!(
                    "the wait on the render thread's event failed: {}",
                    io::Error::last_os_error()
                ),
            }
        }
    }
}

/// An auto-reset Win32 event: setting it wakes one wait, or the next.
struct Event(HANDLE);

impl Event {
    fn new() -> io::Result<Self> {
        // SAFETY: a plain call making an unnamed auto-reset event, not set, of default security.
        let handle = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if handle == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn set(&self) {
        // SAFETY: the handle is a live event's.
        let set = unsafe { SetEvent(self.0) };
        assert_ne!(set, 0, "a live event sets: {}", io::Error::last_os_error());
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is a live event's, and nothing uses it after this.
        let closed = unsafe { CloseHandle(self.0) };
        debug_assert_ne!(closed, 0, "a live event closes");
    }
}

/// Answers sent messages and takes nothing off the queue.
fn answer_sent_messages() {
    // SAFETY: an empty message for `PeekMessageW` to fill.
    let mut msg: MSG = unsafe { mem::zeroed() };
    // SAFETY: a plain call for any of the thread's windows. It dispatches the messages sent to
    // them and, with `PM_NOREMOVE`, leaves the queue as it was.
    unsafe { PeekMessageW(&mut msg, 0, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE) };
}

/// Answers sent messages and dispatches up to `most` posted ones, like a modal loop does.
///
/// While a script's stop waits (see `luau::Debugger`), Windows then treats the windows as
/// responsive. Windows marks a thread's windows hung after five seconds if the thread only
/// answers sent messages. winit holds back the events the dispatched messages make until the
/// frame's handler returns.
///
/// A repaint comes once nothing else is queued, and it stays queued for the event loop. winit asks
/// for another repaint because it can't draw meanwhile, so the repaint would come again at once. A
/// quit is posted again for the event loop. Only development builds debug scripts.
#[cfg(feature = "dev")]
pub(crate) fn pump(most: usize) {
    for _ in 0..most {
        // SAFETY: an empty message for `PeekMessageW` to fill.
        let mut msg: MSG = unsafe { mem::zeroed() };
        // SAFETY: a plain call for any of the thread's windows. It dispatches the messages sent to
        // them and takes the next posted one off the queue, except a repaint, which stays.
        if unsafe { PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) } == 0 || msg.message == WM_PAINT {
            return;
        }
        if msg.message == WM_QUIT {
            // SAFETY: a plain call, posting the quit again with its exit code.
            unsafe { PostQuitMessage(msg.wParam as i32) };
            return;
        }
        // SAFETY: the message `PeekMessageW` filled, dispatched to its window like a message loop
        // does.
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SMTO_BLOCK,
        SendMessageTimeoutW, WM_NULL, WNDCLASSW,
    };

    use super::*;

    #[test]
    fn a_wait_answers_messages_sent_to_the_thread_s_windows() {
        let class: Vec<u16> = "gg windows wait test\0".encode_utf16().collect();
        // SAFETY: a hidden window of this thread, of a class with Windows' default procedure. The
        // class may be registered already.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(ptr::null());
            RegisterClassW(&WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(DefWindowProcW),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance,
                hIcon: 0,
                hCursor: 0,
                hbrBackground: 0,
                lpszMenuName: ptr::null(),
                lpszClassName: class.as_ptr(),
            });
            CreateWindowExW(
                0,
                class.as_ptr(),
                ptr::null(),
                0,
                0,
                0,
                100,
                100,
                0,
                0,
                instance,
                ptr::null(),
            )
        };
        assert_ne!(hwnd, 0);
        let (answered, answers) = sync_channel(1).expect("an event");
        // Sends like a driver's swapchain call does from the render thread.
        let sender = thread::spawn(move || {
            let mut result = 0;
            // SAFETY: a no-op message to another thread's window, which has 10 s to answer.
            let sent = unsafe {
                SendMessageTimeoutW(hwnd, WM_NULL, 0, 0, SMTO_BLOCK, 10_000, &mut result)
            };
            answered.send(sent != 0).unwrap();
        });
        assert_eq!(
            answers.recv(),
            Ok(true),
            "the message wasn't answered while this thread waited"
        );
        sender.join().unwrap();
        // SAFETY: the window is this thread's.
        unsafe { DestroyWindow(hwnd) };
    }
}
