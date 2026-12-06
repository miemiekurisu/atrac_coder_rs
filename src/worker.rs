//! Worker thread with an explicit stack for the whole command line front end.
//!
//! The atrac3plus front end mirrors a six level inheritance chain
//! (`front_gain_r79` -> `front_gain_r80` -> `gain_scheduler_r80` ->
//! `front_mdct_r80` -> `front_spectral_r81` -> `front_seed_r82`) and every
//! level keeps its own analysis buffers.  The buffers that the reference keeps
//! as one shared mutable object live behind a `Box` here, yet an unoptimised
//! build still needs a lot of stack to drive a single frame.  Measured with
//! `tests/plus_stack_footprint.rs` (build the front end, then three frames):
//!
//! * debug: overflows at 786_432 bytes, fits in 917_504 bytes;
//! * release: fits in 131_072 bytes.
//!
//! A Windows thread gets 1 MiB of stack, so the debug margin on the main
//! thread is under 200 KiB and one extra inlined stage would crash the tool
//! under `cargo run` while the shipped release build kept working.  Running the
//! command line front end on a dedicated thread keeps the stack budget
//! independent of the build profile.

use std::panic;
use std::thread;

/// Bytes of stack reserved for the worker thread.
pub const STACK_BYTES: usize = 8 << 20;

/// Run `task` on a worker thread that owns [`STACK_BYTES`] of stack.
///
/// A panic inside `task` is resumed on the calling thread, so the panic hook,
/// the message and the exit status stay exactly what an inline call produces.
pub fn with_stack<T, F>(task: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let worker = thread::Builder::new()
        .name("atrac3".to_string())
        .stack_size(STACK_BYTES)
        .spawn(task);
    match worker {
        Ok(worker) => match worker.join() {
            Ok(value) => value,
            Err(payload) => panic::resume_unwind(payload),
        },
        Err(error) => panic!("cannot spawn the worker thread: {error}"),
    }
}
