use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use ashpd::PortalError;
use ashpd::backend::file_chooser::FileChooserImpl;
use ashpd::desktop::HandleToken;
use ashpd::desktop::file_chooser::OpenFileOptions;
use futures_util::task::{FutureObj, Spawn};

use super::*;
use crate::programs::{MAX_REQUEST_THREADS, RequestThreads};

#[test]
fn dispatch_rejects_requests_above_active_cap_and_recovers_slot() {
    let (tx, rx) = async_channel::unbounded();
    let chooser = Arc::new(SpiralChooser::new(tx));
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    let mut pending: Vec<Pin<Box<dyn Future<Output = Result<SelectedFiles>> + '_>>> =
        Vec::with_capacity(MAX_ACTIVE_REQUESTS);
    for idx in 0..MAX_ACTIVE_REQUESTS {
        let mut fut = Box::pin(chooser.open_file(
            HandleToken::default(),
            None,
            None,
            "Pending",
            OpenFileOptions::default(),
        ));
        let poll = fut.as_mut().poll(&mut cx);
        assert!(
            matches!(poll, Poll::Pending),
            "request {idx} within cap must enter pending state"
        );
        pending.push(fut);
    }

    let mut overflow = Box::pin(chooser.open_file(
        HandleToken::default(),
        None,
        None,
        "Overflow",
        OpenFileOptions::default(),
    ));
    let overflow_poll = overflow.as_mut().poll(&mut cx);
    assert!(
        matches!(overflow_poll, Poll::Ready(Err(PortalError::Failed(_)))),
        "request above MAX_ACTIVE_REQUESTS must fail immediately"
    );

    // Cancel one pending request so its RAII guard releases a slot.
    drop(pending.pop());
    let _ = rx.try_recv();

    let mut recovered = Box::pin(chooser.open_file(
        HandleToken::default(),
        None,
        None,
        "Recovered",
        OpenFileOptions::default(),
    ));
    assert!(
        matches!(recovered.as_mut().poll(&mut cx), Poll::Pending),
        "dropping a pending request must free a slot for subsequent requests"
    );
}

struct GateGuard {
    gate: Arc<(Mutex<usize>, Condvar)>,
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.gate;
        let mut open = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *open = usize::MAX;
        cvar.notify_all();
    }
}

#[test]
fn request_threads_caps_concurrent_spawns_and_releases_slot_on_completion() {
    let threads = RequestThreads::new();
    let gate = Arc::new((Mutex::new(0_usize), Condvar::new()));
    let _guard = GateGuard {
        gate: Arc::clone(&gate),
    };
    let finished = Arc::new(AtomicUsize::new(0));

    for idx in 0..MAX_REQUEST_THREADS {
        let gate_ref = Arc::clone(&gate);
        let done_ref = Arc::clone(&finished);
        let spawned = threads.spawn_obj(FutureObj::new(Box::pin(async move {
            let (lock, cvar) = &*gate_ref;
            let mut allowance = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while *allowance == 0 {
                allowance = cvar
                    .wait(allowance)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if *allowance != usize::MAX {
                *allowance -= 1;
            }
            drop(allowance);
            done_ref.fetch_add(1, Ordering::Release);
        })));
        assert!(
            spawned.is_ok(),
            "spawn {idx} within MAX_REQUEST_THREADS must succeed"
        );
    }

    let overflow = threads.spawn_obj(FutureObj::new(Box::pin(async {})));
    assert!(
        overflow.is_err(),
        "spawn above MAX_REQUEST_THREADS must fail"
    );

    // Release one worker thread and wait until its slot is returned.
    {
        let (lock, cvar) = &*gate;
        let mut allowance = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *allowance = 1;
        cvar.notify_one();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while finished.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(finished.load(Ordering::Acquire) >= 1, "one worker exited");

    let mut recovered = false;
    let recover_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < recover_deadline {
        if threads
            .spawn_obj(FutureObj::new(Box::pin(async {})))
            .is_ok()
        {
            recovered = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        recovered,
        "releasing a completed thread must allow a subsequent spawn"
    );
}
