// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
use qgsp::image::Image;
use qgsp::protocol::{Frame, Opcode, read_frame, write_frame};
use qgsp::resource::{INLINE_COORD, ResourceManager};
use qgsp::transport::{configure, handle_request};

use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::Instant;

#[derive(Clone)]
pub struct Graphic {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub alpha: f32,
    pub image: Arc<Image>,
}

impl Graphic {
    pub fn inline(&self) -> bool {
        self.x == INLINE_COORD && self.y == INLINE_COORD
    }
}

#[derive(Default)]
pub struct Wake(AtomicBool, Option<std::os::unix::net::UnixStream>);

impl Wake {
    #[cfg(feature = "lite")]
    pub fn with_pipe(writer: std::os::unix::net::UnixStream) -> Self {
        Self(AtomicBool::new(false), Some(writer))
    }

    pub fn notify(&self) {
        if !self.0.swap(true, Ordering::AcqRel) {
            if let Some(stream) = &self.1 {
                let mut stream = stream;
                let _ = std::io::Write::write(&mut stream, &[1]);
            } else {
                miniquad::window::schedule_update();
            }
        }
    }

    pub fn reset(&self) {
        self.0.store(false, Ordering::Release);
    }
}

pub type Snapshot = Arc<Vec<Graphic>>;
type Shared = Arc<Mutex<Snapshot>>;
type Job = (Frame, mpsc::SyncSender<Frame>);

pub struct Engine {
    state: Shared,
}

impl Engine {
    pub fn start(listener: UnixListener, wake: Arc<Wake>) -> Self {
        let state = Arc::new(Mutex::new(Arc::new(Vec::new())));

        let (tx, rx) = mpsc::sync_channel::<Job>(16);

        let shared = Arc::clone(&state);

        thread::spawn(move || {
            resource_loop(rx, shared, wake);
        });

        thread::spawn(move || {
            for connection in listener.incoming() {
                match connection {
                    Ok(mut stream) => {
                        if let Err(e) = serve(&mut stream, &tx) {
                            eprintln!("QGSP IPC: {e}");
                        }
                    }

                    Err(e) => {
                        eprintln!("QGSP socket: {e}");
                        break;
                    }
                }
            }
        });

        Self { state }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state.lock().unwrap().clone()
    }
}

fn publish(manager: &ResourceManager, state: &Shared, wake: &Wake) {
    let graphics = manager
        .iter()
        .map(|r| Graphic {
            id: r.id,
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
            alpha: r.alpha,
            image: Arc::clone(r.image()),
        })
        .collect();

    let old = std::mem::replace(&mut *state.lock().unwrap(), Arc::new(graphics));

    drop(old);
    wake.notify();
}

fn resource_loop(rx: mpsc::Receiver<Job>, state: Shared, wake: Arc<Wake>) {
    let mut manager = ResourceManager::new_native();

    loop {
        // Both animation and expiry deadlines get serviced even under a
        // continuous stream of client requests. No timer when no GIF plays.
        if manager.tick(Instant::now()) {
            publish(&manager, &state, &wake);
        }
        let job = match manager.next_deadline() {
            Some(deadline) => {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(job) => job,

                    Err(mpsc::RecvTimeoutError::Timeout) => continue,

                    Err(_) => break,
                }
            }

            None => match rx.recv() {
                Ok(job) => job,
                Err(_) => break,
            },
        };

        let (request, reply) = job;
        let operation = request.opcode;
        let before = manager.len();

        let mut response = handle_request(&mut manager, request);

        if response.opcode == Opcode::Capabilities {
            if response.payload.last() == Some(&b'\n') {
                response.payload.pop();
            }

            response
                .payload
                .extend_from_slice(if super::uses_x11() {
                    b",NATIVE_X11,INLINE,EVENT_DRIVEN,STORE_GIF,ANIMATION\n"
                } else {
                    b",NATIVE_GPU,INLINE,EVENT_DRIVEN,STORE_GIF,ANIMATION\n"
                });
        }

        let changed = manager.len() != before
            || (response.opcode == Opcode::Ack
                && matches!(
                    operation,
                    Opcode::CreatePng
                        | Opcode::CreateJpeg
                        | Opcode::CreateGif
                        | Opcode::Move
                        | Opcode::Remove
                        | Opcode::Clear
                ));

        if changed {
            publish(&manager, &state, &wake);
        }

        let _ = reply.send(response);
    }
}

fn serve(stream: &mut UnixStream, tx: &mpsc::SyncSender<Job>) -> io::Result<()> {
    configure(stream)?;

    let Some(request) = read_frame(stream)? else {
        return Ok(());
    };

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);

    tx.send((request, reply_tx))
        .map_err(|_| io::Error::other("QGSP engine disconnected"))?;

    let response = reply_rx
        .recv()
        .map_err(|_| io::Error::other("QGSP response unavailable"))?;

    write_frame(stream, &response)
}
