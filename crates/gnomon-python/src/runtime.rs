//! The bridge between the binding's tokio runtime and asyncio, and the wait
//! for it at exit.
//!
//! An async call's result reaches its event loop from a thread of the tokio
//! runtime: `pyo3_async_runtimes` attaches that thread to the interpreter
//! and calls `loop.call_soon_threadsafe`, which writes to the loop's
//! self-pipe with the GIL released. The loop can wake, finish the awaiting
//! code and let the script end while the tokio thread waits for the GIL to
//! come back. If the interpreter is finalizing by then, the thread is torn
//! down holding Python objects, and the process dies with SIGSEGV.
//!
//! [`Bridge`] is the tokio runtime with a count of the work it was given for
//! asyncio: each task and each blocking delivery counts until it ends. The
//! first async call registers an `atexit` function, which runs before
//! finalization, releases the GIL and waits until the count is zero, so no
//! thread of the runtime is inside Python once the interpreter shuts down.
//! It is registered by the first call and not by the module's init, because
//! a `#[pymodule_init]` function makes the generated stub incomplete.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pyo3::prelude::*;
use pyo3::types::PyCFunction;
use pyo3_async_runtimes::TaskLocals;
use pyo3_async_runtimes::generic::{self, ContextExt, Runtime};
use pyo3_async_runtimes::tokio::get_runtime;

/// How long the exit waits for work still running. A call still running
/// then, which the script started and never awaited, is left to the
/// interpreter's shutdown.
const EXIT_WAIT: Duration = Duration::from_secs(10);

/// The number of tasks and deliveries [`Bridge`] has running.
static RUNNING: Mutex<usize> = Mutex::new(0);
/// Notified when [`RUNNING`] falls to zero.
static IDLE: Condvar = Condvar::new();
/// Whether the wait at exit is registered.
static REGISTERED: AtomicBool = AtomicBool::new(false);

fn running() -> MutexGuard<'static, usize> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// One task or delivery, counted in [`RUNNING`] from its creation until it
/// is dropped, which happens when it ends, panics or is aborted.
struct Counted;

impl Counted {
    fn new() -> Counted {
        *running() += 1;
        Counted
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let mut n = running();
        *n -= 1;
        if *n == 0 {
            IDLE.notify_all();
        }
    }
}

/// The binding's tokio runtime, as `pyo3_async_runtimes` drives it, with
/// each task and blocking delivery counted.
pub struct Bridge;

impl Runtime for Bridge {
    type JoinError = tokio::task::JoinError;
    type JoinHandle = tokio::task::JoinHandle<()>;

    fn spawn<F>(fut: F) -> Self::JoinHandle
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let counted = Counted::new();
        get_runtime().spawn(async move {
            fut.await;
            drop(counted);
        })
    }

    fn spawn_blocking<F>(f: F) -> Self::JoinHandle
    where
        F: FnOnce() + Send + 'static,
    {
        let counted = Counted::new();
        get_runtime().spawn_blocking(move || {
            f();
            drop(counted);
        })
    }
}

tokio::task_local! {
    /// The event loop and context of the call a task works for.
    static LOCALS: TaskLocals;
}

impl ContextExt for Bridge {
    fn scope<F, R>(locals: TaskLocals, fut: F) -> Pin<Box<dyn Future<Output = R> + Send>>
    where
        F: Future<Output = R> + Send + 'static,
    {
        Box::pin(LOCALS.scope(locals, fut))
    }

    fn get_task_locals() -> Option<TaskLocals> {
        LOCALS.try_with(TaskLocals::clone).ok()
    }
}

/// The event loop and context of the current call: its task's, inside the
/// runtime, else the running loop's.
pub fn current_locals(py: Python<'_>) -> PyResult<TaskLocals> {
    generic::get_current_locals::<Bridge>(py)
}

/// The awaitable of `fut`, on the running event loop.
pub fn future_into_py<F, T>(py: Python<'_>, fut: F) -> PyResult<Bound<'_, PyAny>>
where
    F: Future<Output = PyResult<T>> + Send + 'static,
    T: for<'py> IntoPyObject<'py> + Send + 'static,
{
    wait_at_exit(py)?;
    generic::future_into_py::<Bridge, F, T>(py, fut)
}

/// Runs `fut` to its end on an event loop made for it and closed after it.
pub fn run<F, T>(py: Python<'_>, fut: F) -> PyResult<T>
where
    F: Future<Output = PyResult<T>> + Send + 'static,
    T: Send + Sync + 'static,
{
    wait_at_exit(py)?;
    generic::run::<Bridge, F, T>(py, fut)
}

/// Waits, with the GIL released, until no task or delivery is running, or
/// [`EXIT_WAIT`] passes.
fn wait_until_idle(py: Python<'_>) {
    py.detach(|| {
        let deadline = Instant::now() + EXIT_WAIT;
        let mut n = running();
        while *n > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            n = IDLE
                .wait_timeout(n, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    });
}

/// Registers the wait with `atexit`, which runs it before the interpreter
/// finalizes, unless it is registered already.
fn wait_at_exit(py: Python<'_>) -> PyResult<()> {
    // Two threads may both get past this check while the import releases
    // the GIL. The wait then runs twice at exit, which does no harm.
    if REGISTERED.load(Ordering::Acquire) {
        return Ok(());
    }
    let wait = PyCFunction::new_closure(py, None, None, |args, _kwargs| {
        wait_until_idle(args.py());
    })?;
    py.import("atexit")?.call_method1("register", (wait,))?;
    REGISTERED.store(true, Ordering::Release);
    Ok(())
}
